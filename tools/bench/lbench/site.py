"""Snapshotting pages, serving them from 127.0.0.1, and generating scaling pages."""
import gzip
import hashlib
import json
import mimetypes
import os
import random
import re
import shutil
import subprocess
import sys
import threading
import time
import zlib
from html import unescape
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urljoin, urlparse, urlsplit
from urllib.error import HTTPError
from urllib.request import Request, urlopen

UA = "Mozilla/5.0 (compatible; LeaniumBench/0.1)"
MAX_RESOURCE = 8 << 20
MAX_RESOURCES = 600
MISSING = "/r/__missing__"
MEDIA_EXT = (".webm", ".mp4", ".mov", ".ogv", ".ogg", ".mp3", ".m4a", ".wav", ".m3u8")

URL_RE = re.compile(r"""url\(\s*(['"]?)(.*?)\1\s*\)""", re.I | re.S)
IMPORT_RE = re.compile(r"""@import\s+(['"])(.*?)\1""", re.I)
TAG_RE = re.compile(r"<(link|img|script|source|video|audio|input|image|embed|track)\b([^>]*)>", re.I | re.S)
ATTR_RE = re.compile(r"""(\s)(src|href|srcset|poster|xlink:href|data-src)\s*=\s*("([^"]*)"|'([^']*)')""", re.I)
STYLE_RE = re.compile(r"(<style\b[^>]*>)(.*?)(</style>)", re.I | re.S)
STYLE_ATTR_RE = re.compile(r"""(\sstyle\s*=\s*)("([^"]*)"|'([^']*)')""", re.I)
INTEGRITY_RE = re.compile(r"""\s+(integrity|crossorigin)\s*=\s*("[^"]*"|'[^']*'|[^\s>]+)""", re.I)
BASE_RE = re.compile(r"<base\b[^>]*>", re.I)
BASE_HREF_RE = re.compile(r"""<base\b[^>]*\bhref\s*=\s*["']([^"']+)["']""", re.I)
REL_OK = re.compile(r"stylesheet|icon|preload|modulepreload", re.I)


def fetch(url, timeout=30, tries=5, accept="*/*"):
    req = Request(url, headers={"User-Agent": UA, "Accept": accept,
                                "Accept-Encoding": "gzip, deflate"})
    delay = 2.0
    for attempt in range(tries):
        try:
            with urlopen(req, timeout=timeout) as r:
                body = r.read(MAX_RESOURCE + 1)
                enc = (r.headers.get("Content-Encoding") or "").lower()
                ctype = r.headers.get("Content-Type") or ""
                final = r.geturl()
            break
        except HTTPError as e:
            if e.code not in (429, 503) or attempt == tries - 1:
                raise
            time.sleep(delay)  # polite back-off when rate limited
            delay *= 2
    time.sleep(0.15)
    if enc == "gzip":
        body = gzip.decompress(body)
    elif enc == "deflate":
        try:
            body = zlib.decompress(body)
        except zlib.error:
            body = zlib.decompress(body, -15)
    return body, ctype, final


class Snapshotter:
    def __init__(self, outdir, log=print):
        self.out = outdir
        self.log = log
        self.map = {}        # absolute url -> local path ("/r/...")
        self.files = {}      # local path -> (ctype, bytes)
        self.failed = []

    def local_for(self, url, depth=0):
        url = url.split("#")[0]
        if url in self.map:
            return self.map[url]
        if len(self.map) >= MAX_RESOURCES:
            return MISSING
        parsed = urlparse(url)
        if parsed.scheme not in ("http", "https"):
            return None
        if parsed.path.lower().endswith(MEDIA_EXT):
            self.map[url] = MISSING  # video/audio are not part of the benchmark
            return MISSING
        self.map[url] = MISSING  # guards against import cycles
        try:
            body, ctype, final = fetch(url)
        except Exception as e:
            self.failed.append((url, str(e)[:80]))
            return MISSING
        if len(body) > MAX_RESOURCE:
            self.failed.append((url, "too large"))
            return MISSING
        base = os.path.basename(parsed.path) or "res"
        base = re.sub(r"[^A-Za-z0-9._-]", "_", base)
        stem, ext = os.path.splitext(base)
        base = stem[:30] + ext[:10]
        ext = os.path.splitext(base)[1]
        if not ext:
            ext = mimetypes.guess_extension(ctype.split(";")[0].strip()) or ""
            base += ext
        local = "/r/%s_%s" % (hashlib.sha1(url.encode()).hexdigest()[:8], base)
        ct = ctype.split(";")[0].strip().lower()
        if ct == "text/css" or base.endswith(".css") or (not ct and base.endswith(".css")):
            ct = "text/css"
            text = body.decode("utf-8", "replace")
            body = self.rewrite_css(text, final, depth + 1).encode("utf-8")
            ctype = "text/css; charset=utf-8"
        self.map[url] = local
        self.files[local] = (ctype or mimetypes.guess_type(base)[0] or "application/octet-stream", body)
        return local

    def rewrite_css(self, css, base_url, depth=0):
        if depth > 5:
            return css

        def sub_url(m):
            raw = m.group(2).strip()
            if raw.startswith("data:") or raw.startswith("#") or not raw:
                return m.group(0)
            loc = self.local_for(urljoin(base_url, raw), depth)
            return "url(%s)" % (loc or MISSING)

        def sub_imp(m):
            loc = self.local_for(urljoin(base_url, m.group(2)), depth)
            return '@import "%s"' % (loc or MISSING)
        css = IMPORT_RE.sub(sub_imp, css)
        return URL_RE.sub(sub_url, css)

    def rewrite_value(self, val, base_url, srcset=False):
        def one(u):
            u = unescape(u.strip())  # attribute values are HTML-escaped (&amp; in query strings)
            if not u or u.startswith(("data:", "#", "javascript:", "about:", "mailto:")):
                return u
            return self.local_for(urljoin(base_url, u)) or u
        if srcset:
            parts = []
            for cand in val.split(","):
                cand = cand.strip()
                if not cand:
                    continue
                bits = cand.split(None, 1)
                parts.append(" ".join([one(bits[0])] + bits[1:]))
            return ", ".join(parts)
        return one(val)

    def rewrite_html(self, html, page_url):
        m = BASE_HREF_RE.search(html)
        base = urljoin(page_url, m.group(1)) if m else page_url
        html = BASE_RE.sub("", html)

        def tag(m):
            name, attrs = m.group(1).lower(), m.group(2)
            if name == "link":
                rel = re.search(r"""\brel\s*=\s*["']?([^"'>]+)""", attrs, re.I)
                if not rel or not REL_OK.search(rel.group(1)):
                    return m.group(0)

            def attr(am):
                aname = am.group(2).lower()
                q = am.group(3)[0]
                val = am.group(4) if am.group(4) is not None else am.group(5)
                if aname == "href" and name not in ("link", "image"):
                    return am.group(0)
                new = self.rewrite_value(val, base, srcset=(aname == "srcset"))
                return "%s%s=%s%s%s" % (am.group(1), am.group(2), q, new, q)
            attrs = ATTR_RE.sub(attr, attrs)
            attrs = INTEGRITY_RE.sub("", attrs)
            return "<%s%s>" % (m.group(1), attrs)
        html = TAG_RE.sub(tag, html)
        html = STYLE_RE.sub(lambda m: m.group(1) + self.rewrite_css(m.group(2), base) + m.group(3), html)

        def style_attr(m):
            q = m.group(2)[0]
            val = m.group(3) if m.group(3) is not None else m.group(4)
            return "%s%s%s%s" % (m.group(1), q, self.rewrite_css(val, base), q)
        html = STYLE_ATTR_RE.sub(style_attr, html)
        return html


def snapshot(url, outdir, log=print):
    os.makedirs(outdir, exist_ok=True)
    # some sites (crates.io) answer 404 to a document request without a text/html Accept
    body, ctype, final = fetch(url, accept="text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8")
    m = re.search(r"charset=([\w-]+)", ctype, re.I)
    enc = m.group(1) if m else "utf-8"
    try:
        text = body.decode(enc, "replace")
    except LookupError:
        text = body.decode("utf-8", "replace")
    sn = Snapshotter(outdir, log)
    html = sn.rewrite_html(text, final)
    manifest = {"url": url, "final_url": final, "resources": {}}
    index = html.encode("utf-8")
    with open(os.path.join(outdir, "index.html"), "wb") as f:
        f.write(index)
    manifest["resources"]["/"] = {"type": "text/html; charset=utf-8", "file": "index.html"}
    rdir = os.path.join(outdir, "r")
    os.makedirs(rdir, exist_ok=True)
    for local, (ct, data) in sn.files.items():
        fn = local[len("/r/"):]
        with open(os.path.join(rdir, fn), "wb") as f:
            f.write(data)
        manifest["resources"][local] = {"type": ct, "file": "r/" + fn}
    manifest["failed"] = sn.failed
    manifest["total_bytes"] = len(index) + sum(len(d) for _, d in sn.files.values())
    with open(os.path.join(outdir, "manifest.json"), "w") as f:
        json.dump(manifest, f, indent=1)
    log("snapshot %s: %d resources, %d bytes, %d failed" % (
        url, len(sn.files), manifest["total_bytes"], len(sn.failed)))
    return manifest


def record(srcdir, outdir, leanium, log=print):
    """Copy a snapshot and add what its scripts load while they run.

    References in scripts to the page's own origin are made local. Then Leanium
    opens the copy, and what it asks for beyond the snapshot is fetched from the
    origin once and stored under its path and query."""
    with open(os.path.join(srcdir, "manifest.json")) as f:
        man = json.load(f)
    origin = "{0.scheme}://{0.netloc}".format(urlsplit(man["final_url"]))
    host = re.escape(urlsplit(origin).netloc)
    shutil.copytree(srcdir, outdir)
    for info in man["resources"].values():
        if "javascript" in info["type"]:
            fn = os.path.join(outdir, info["file"])
            with open(fn, "rb") as f:
                old = f.read()
            # quoted absolute URLs with a path
            new = re.sub(rb"""(["'])(?:https?:)?//""" + host.encode() + rb"/", rb"\1/", old)
            if new != old:
                with open(fn, "wb") as f:
                    f.write(new)
    table, _ = load_table(outdir)
    lock = threading.Lock()

    class Recording(dict):
        def get(self, path, default=None):
            with lock:
                if path in self or path == "/favicon.ico" or "?" not in path and path.startswith("/r/"):
                    return dict.get(self, path, default)
                try:
                    body, ctype, _ = fetch(origin + path)
                except Exception as e:
                    log("not recorded: %s (%s)" % (path[:100], e))
                    return default
                name = "r/dyn%d" % len(self)
                with open(os.path.join(outdir, name), "wb") as f:
                    f.write(body)
                man["resources"][path] = {"type": ctype, "file": name}
                self[path] = (ctype, body)
                return self[path]

    srv = ThreadingHTTPServer(("127.0.0.1", 0), make_handler(Recording(table), {"requests": 0, "bytes": 0, "notfound": []}))
    srv.daemon_threads = True
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    before = len(man["resources"])
    try:
        for _ in range(3):  # what arrives late the first time may ask for more
            subprocess.run([leanium, "--headless", "--local-only", "--js-budget-ms", "30000",
                            "http://127.0.0.1:%d/" % srv.server_address[1]], capture_output=True, timeout=120)
    finally:
        srv.shutdown()
    man["recorded"] = len(man["resources"]) - before
    with open(os.path.join(outdir, "manifest.json"), "w") as f:
        json.dump(man, f, indent=1)
    log("recorded %d more resources from %s" % (man["recorded"], origin))
    return man


# ----------------------------------------------------------------- serving

def make_handler(table, stats):
    lock = threading.Lock()

    class H(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def send_header(self, name, value):
            self.head_bytes += len(name) + len(value) + 4
            super().send_header(name, value)

        def log_message(self, *a):
            pass

        def do_GET(self):
            path = self.path.split("?")[0].split("#")[0]
            if path == "/__stats":
                body = json.dumps(stats).encode()
                self._send(200, "application/json", body, counted=False)
                return
            stats["requests"] += 1
            if path == "/index.html":
                path = "/"
            # what record() adds is stored with its query
            item = table.get(self.path.split("#")[0]) or table.get(path)
            if item is None:
                stats["notfound"].append(path)
                self._send(404, "text/plain", b"not found")
                return
            self._send(200, item[0], item[1])

        def do_HEAD(self):
            self.do_GET()

        def _send(self, code, ctype, body, counted=True):
            self.head_bytes = 17
            self.send_response(code)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            if counted:  # as `network.wire_bytes` of --stats counts; before the client has it
                with lock:
                    stats["bytes"] += self.head_bytes + (0 if self.command == "HEAD" else len(body))
            self.end_headers()
            if self.command != "HEAD":
                self.wfile.write(body)
    return H


def load_table(directory):
    with open(os.path.join(directory, "manifest.json")) as f:
        man = json.load(f)
    table = {}
    for path, info in man["resources"].items():
        with open(os.path.join(directory, info["file"]), "rb") as f:
            table[path] = (info["type"], f.read())
    return table, man


def serve(directory, port=0, announce=True):
    table, _ = load_table(directory)
    stats = {"requests": 0, "bytes": 0, "notfound": []}
    srv = ThreadingHTTPServer(("127.0.0.1", port), make_handler(table, stats))
    srv.daemon_threads = True
    if announce:
        print("PORT %d" % srv.server_address[1], flush=True)
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass


class ServerProcess:
    """Run `bench.py serve` as a child so its CPU use stays out of the harness."""

    def __init__(self, directory):
        self.directory = directory
        self.proc = None
        self.port = None

    def __enter__(self):
        script = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "bench.py")
        self.proc = subprocess.Popen([sys.executable, script, "serve", self.directory],
                                     stdout=subprocess.PIPE, text=True, start_new_session=True)
        line = self.proc.stdout.readline()
        if not line.startswith("PORT "):
            raise RuntimeError("server did not start")
        self.port = int(line.split()[1])
        return self

    @property
    def base(self):
        return "http://127.0.0.1:%d/" % self.port

    def stats(self):
        with urlopen("http://127.0.0.1:%d/__stats" % self.port, timeout=5) as r:
            return json.load(r)

    def elsewhere(self, before, stats):
        """Bytes a Leanium run received that this server did not send: they came from
        another host. `before` is `stats()` from before the run, `stats` its --stats."""
        got = ((stats or {}).get("network") or {}).get("wire_bytes", 0)
        return max(0, got - (self.stats()["bytes"] - before["bytes"]))

    def __exit__(self, *exc):
        if self.proc:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
        return False


# --------------------------------------------------------------- generators

WORDS = ("lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor "
         "incididunt ut labore et dolore magna aliqua enim ad minim veniam quis nostrud "
         "exercitation ullamco laboris nisi aliquip ex ea commodo consequat browser engine "
         "memory speed layout paint style cascade selector document node render").split()

CSS = """body{font:16px/1.4 sans-serif;margin:8px;color:#222;background:#fff}
p{margin:0 0 .5em}a{color:#06c}em{color:#933}b{color:#050}
table{border-collapse:collapse}td,th{border:1px solid #ccc;padding:2px 6px}tr:nth-child(2n){background:#f4f4f4}
.wall{display:flex;flex-wrap:wrap;gap:6px}.grid{display:grid;grid-template-columns:repeat(6,1fr);gap:6px}
.card{border:1px solid #888;border-radius:4px;padding:6px;background:#eef}.wall .card{width:180px}
.card h3{margin:0 0 4px;font-size:14px}.card p{margin:0;font-size:12px}
"""


def _words(rnd, n):
    return " ".join(rnd.choice(WORDS) for _ in range(n))


def gen_html(kind, n):
    rnd = random.Random(7)
    out = ["<!doctype html><html><head><meta charset=utf-8><title>gen %s %d</title><style>%s</style></head><body>" % (kind, n, CSS)]
    if kind == "paragraphs":
        for i in range(n):
            w = _words(rnd, 9)
            if i % 7 == 0:
                w += " <em>%s</em>" % _words(rnd, 2)
            if i % 11 == 0:
                w += ' <a href="#p%d">%s</a>' % (i, _words(rnd, 1))
            out.append("<p>%s</p>" % w)
    elif kind == "table":
        out.append("<table><thead><tr>%s</tr></thead><tbody>" % "".join("<th>col%d</th>" % c for c in range(6)))
        for i in range(n):
            out.append("<tr>%s</tr>" % "".join("<td>%s</td>" % (str(i) if c == 0 else _words(rnd, 2)) for c in range(6)))
        out.append("</tbody></table>")
    elif kind == "cards":
        half = n // 2
        for cls in ("wall", "grid"):
            out.append('<div class="%s">' % cls)
            for i in range(half):
                out.append('<div class="card"><h3>%s</h3><p>%s</p></div>' % (_words(rnd, 2), _words(rnd, 6)))
            out.append("</div>")
    else:
        raise ValueError("unknown generator %s" % kind)
    out.append("</body></html>")
    return "".join(out)


def generate(kind, n, outdir):
    os.makedirs(outdir, exist_ok=True)
    data = gen_html(kind, n).encode("utf-8")
    with open(os.path.join(outdir, "index.html"), "wb") as f:
        f.write(data)
    man = {"url": "generated:%s:%d" % (kind, n), "resources": {"/": {"type": "text/html; charset=utf-8", "file": "index.html"}},
           "failed": [], "total_bytes": len(data), "generated": True}
    with open(os.path.join(outdir, "manifest.json"), "w") as f:
        json.dump(man, f)
    return man
