"""Launching Chrome, finding its processes, and measuring macOS physical footprint."""
import atexit
import json
import os
import re
import shutil
import signal
import subprocess
import tempfile
import time
import urllib.request

from .ws import Cdp

ENV_CHROME = "LEANIUM_BENCH_CHROME"
ENV_LEANIUM = "LEANIUM_BENCH_LEANIUM"

BASE_FLAGS = [
    "--headless=new", "--no-first-run", "--no-default-browser-check",
    "--password-store=basic", "--use-mock-keychain",
    "--disable-background-networking", "--disable-component-update",
    "--disable-sync", "--disable-breakpad", "--disable-crash-reporter",
    "--force-device-scale-factor=1", "--window-size=1280,720",
]
HERMETIC = "--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1 , EXCLUDE localhost"

_live = set()  # (pgid, profile dir) of sessions that must be cleaned up


def resolve_chrome(arg):
    path = arg or os.environ.get(ENV_CHROME)
    if not path:
        raise SystemExit("Chrome path not set: pass --chrome PATH or set %s" % ENV_CHROME)
    if not os.access(path, os.X_OK):
        raise SystemExit("Chrome not executable: %s" % path)
    return path


def chrome_version(path):
    try:
        out = subprocess.run([path, "--version"], capture_output=True, text=True, timeout=20).stdout
        return out.strip()
    except Exception as e:  # pragma: no cover
        return "unknown (%s)" % e


def ps_table():
    out = subprocess.run(["ps", "-axww", "-o", "pid=,ppid=,command="],
                         capture_output=True, text=True).stdout
    rows = []
    for line in out.splitlines():
        m = re.match(r"\s*(\d+)\s+(\d+)\s+(.*)$", line)
        if m:
            rows.append((int(m.group(1)), int(m.group(2)), m.group(3)))
    return rows


def find_processes(main_pid, token):
    """Return (pids, info). Union of the ppid tree below main_pid and every
    process whose command line contains token; info records any disagreement."""
    rows = ps_table()
    kids = {}
    for pid, ppid, _ in rows:
        kids.setdefault(ppid, []).append(pid)
    tree, stack = {main_pid}, [main_pid]
    while stack:
        for c in kids.get(stack.pop(), []):
            if c not in tree:
                tree.add(c)
                stack.append(c)
    by_token = {pid for pid, _, cmd in rows if token in cmd}
    cmds = {pid: cmd for pid, _, cmd in rows}
    pids = tree | by_token
    return sorted(pids), {"tree_only": sorted(tree - by_token), "token_only": sorted(by_token - tree),
                          "cmds": {p: cmds.get(p, "") for p in pids}}


def footprint(pids):
    """Physical footprint (bytes) of the given pids, de-duplicated by `footprint`.

    Returns dict(total, peak_sum, procs=[(pid,name,bytes,peak)], ok, error).
    ok is False when footprint did not report every requested pid."""
    if not pids:
        return {"total": 0, "peak_sum": 0, "procs": [], "ok": False, "error": "no pids"}
    fd, jpath = tempfile.mkstemp(prefix="lbench-fp-", suffix=".json")
    os.close(fd)
    try:
        args = ["footprint", "-f", "bytes", "-j", jpath]
        for p in pids:
            args += ["-p", str(p)]
        r = subprocess.run(args, capture_output=True, text=True, timeout=120)
        try:
            with open(jpath) as f:
                d = json.load(f)
        except Exception as e:
            return {"total": 0, "peak_sum": 0, "procs": [], "ok": False,
                    "error": "footprint failed: %s %s" % (e, r.stderr[:200])}
    finally:
        try:
            os.unlink(jpath)
        except OSError:
            pass
    procs = []
    for p in d.get("processes", []):
        aux = p.get("auxiliary", {})
        procs.append((p.get("pid"), p.get("name", ""), p.get("footprint", 0),
                      aux.get("phys_footprint_peak", p.get("footprint", 0))))
    got = {p[0] for p in procs}
    missing = [p for p in pids if p not in got]
    # A process may exit between ps and footprint; tolerate none, flag any.
    return {"total": d.get("total footprint", 0), "peak_sum": sum(p[3] for p in procs),
            "procs": procs, "ok": not missing and not d.get("errors"),
            "error": ("missing pids %s" % missing) if missing else (str(d.get("errors")) if d.get("errors") else "")}


def kill_group(pgid, proc=None):
    for sig in (signal.SIGTERM, signal.SIGKILL):
        try:
            os.killpg(pgid, sig)
        except (ProcessLookupError, PermissionError):
            return
        t = time.time()
        while time.time() - t < 3:
            try:
                os.killpg(pgid, 0)
            except (ProcessLookupError, PermissionError):  # EPERM: only zombies left
                if proc is not None:
                    try:
                        proc.wait(timeout=1)
                    except Exception:
                        pass
                return
            time.sleep(0.05)


def _cleanup_all():
    for pgid, prof in list(_live):
        kill_group(pgid)
        shutil.rmtree(prof, ignore_errors=True)
        _live.discard((pgid, prof))


atexit.register(_cleanup_all)


def leftover_processes():
    return [(p, c) for p, _, c in ps_table() if "lbench-prof-" in c]


class ChromeSession:
    """One Chrome instance with a throw-away profile and a DevTools connection."""

    def __init__(self, chrome, hermetic=True, js=True, extra=()):
        self.chrome, self.hermetic, self.js, self.extra = chrome, hermetic, js, list(extra)
        self.prof = None
        self.proc = None
        self.cdp = None
        self.token = None
        self.launch_ready_ms = None

    def __enter__(self):
        self.prof = tempfile.mkdtemp(prefix="lbench-prof-")
        self.token = os.path.basename(self.prof)
        args = [self.chrome] + BASE_FLAGS + ["--user-data-dir=" + self.prof,
                                             "--remote-debugging-port=0"]
        if self.hermetic:
            args.append(HERMETIC)
        args += self.extra + ["about:blank"]
        t0 = time.perf_counter()
        self.proc = subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                     stderr=subprocess.DEVNULL, start_new_session=True)
        self.pgid = self.proc.pid
        _live.add((self.pgid, self.prof))
        port_file = os.path.join(self.prof, "DevToolsActivePort")
        deadline = time.time() + 60
        port = None
        while time.time() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError("Chrome exited early (code %s)" % self.proc.returncode)
            try:
                with open(port_file) as f:
                    txt = f.read().split("\n")
                if len(txt) >= 2 and txt[0].isdigit():
                    port = int(txt[0])
                    break
            except OSError:
                pass
            time.sleep(0.005)
        if port is None:
            raise RuntimeError("DevToolsActivePort did not appear")
        target = None
        while time.time() < deadline:
            try:
                with urllib.request.urlopen("http://127.0.0.1:%d/json/list" % port, timeout=5) as r:
                    lst = json.load(r)
                pages = [t for t in lst if t.get("type") == "page"]
                if pages:
                    target = pages[0]
                    break
            except Exception:
                pass
            time.sleep(0.005)
        if target is None:
            raise RuntimeError("no page target")
        self.cdp = Cdp(target["webSocketDebuggerUrl"])
        self.cdp.call("Page.enable")
        self.launch_ready_ms = (time.perf_counter() - t0) * 1000.0
        return self

    def __exit__(self, *exc):
        try:
            if self.cdp:
                self.cdp.close()
        finally:
            if self.proc is not None:
                kill_group(self.pgid, self.proc)
            if self.prof:
                shutil.rmtree(self.prof, ignore_errors=True)
                _live.discard((self.pgid, self.prof))
        return False

    def processes(self):
        return find_processes(self.proc.pid, self.token)

    def measure_memory(self):
        """Footprint of the whole browser and of its renderer process(es)."""
        pids, info = self.processes()
        whole = footprint(pids)
        rend = [p for p in pids if "--type=renderer" in info["cmds"].get(p, "")]
        rfp = footprint(rend) if rend else {"total": 0, "ok": False, "procs": [], "error": "no renderer"}
        largest = max([p[2] for p in rfp["procs"]] or [0])
        return {"total": whole["total"], "peak_sum": whole["peak_sum"], "n_procs": len(pids),
                "ok": whole["ok"], "error": whole["error"],
                "renderer_total": rfp["total"], "n_renderers": len(rend), "renderer_ok": rfp["ok"],
                "largest_renderer": largest,
                "mismatch": {"tree_only": len(info["tree_only"]), "token_only": len(info["token_only"])}}

    def strangers(self):
        """Answers that did not come from this machine (needs Network.enable)."""
        out = []
        for _, m in self.cdp.events:
            if m.get("method") == "Network.responseReceived":
                r = m["params"]["response"]
                if r.get("remoteIPAddress", "") not in ("", "127.0.0.1", "[::1]", "::1"):
                    out.append(r["url"][:200])
        return out

    def navigate_and_shoot(self, url, shot_path, width=1280, height=720, settle=1.5, watch=False):
        c = self.cdp
        if watch:
            c.call("Network.enable")
        c.call("Emulation.setDeviceMetricsOverride", {"width": width, "height": height,
                                                       "deviceScaleFactor": 1, "mobile": False})
        # Pin light appearance: the machine may be in dark mode and pages may honour it.
        c.call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "light"}]})
        if not self.js:
            c.call("Emulation.setScriptExecutionDisabled", {"value": True})
        c.events.clear()
        t0 = time.perf_counter()
        c.call("Page.navigate", {"url": url})
        t_load, _ = c.wait_event("Page.loadEventFired")
        shot = c.call("Page.captureScreenshot", {"format": "png", "fromSurface": True})
        t_shot = time.perf_counter()
        import base64
        with open(shot_path, "wb") as f:
            f.write(base64.b64decode(shot["data"]))
        res = {"launch_ready_ms": self.launch_ready_ms,
               "nav_to_load_ms": (t_load - t0) * 1000.0,
               "nav_to_pixels_ms": (t_shot - t0) * 1000.0}
        nt = c.call("Runtime.evaluate", {"returnByValue": True, "expression": """(()=>{
            const n=performance.getEntriesByType('navigation')[0]||{};
            const f=performance.getEntriesByName('first-contentful-paint')[0];
            return {responseEnd:n.responseEnd,dcl:n.domContentLoadedEventEnd,load:n.loadEventEnd,
                    fcp:f?f.startTime:null,w:innerWidth,h:innerHeight,dpr:devicePixelRatio}})()"""})
        res["nav_timing"] = nt.get("result", {}).get("value")
        mems = [self.measure_memory()]
        time.sleep(settle / 2.0)
        mems.append(self.measure_memory())
        time.sleep(settle / 2.0)
        mems.append(self.measure_memory())
        res["memory_samples"] = mems
        if watch:
            res["elsewhere"] = self.strangers()
        # A sample is only trusted if footprint reported every pid found; prefer those.
        good = [m for m in mems if m["ok"]] or mems
        res["memory"] = max(good, key=lambda m: m["total"])
        res["settled"] = good[-1]
        return res

    def corpus_shoot(self, url, vp_path, full_path, width=1280, height=720, settle=0.5,
                     full_cap=6000, load_timeout=45.0):
        """Corpus helper: navigate, read the document height, write a viewport and a
        full-page PNG (full page capped at full_cap px), then sample memory once.
        A load timeout is recorded, not fatal: whatever is on screen is captured."""
        import base64
        c = self.cdp
        c.call("Network.enable")
        c.call("Emulation.setDeviceMetricsOverride", {"width": width, "height": height,
                                                       "deviceScaleFactor": 1, "mobile": False})
        c.call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "light"}]})
        if not self.js:
            c.call("Emulation.setScriptExecutionDisabled", {"value": True})
        c.events.clear()
        t0 = time.perf_counter()
        nav = c.call("Page.navigate", {"url": url})
        res = {"nav_error": nav.get("errorText")}
        try:
            c.wait_event("Page.loadEventFired", timeout=load_timeout)
            res["load_timeout"] = False
        except Exception:
            res["load_timeout"] = True
        res["load_ms"] = (time.perf_counter() - t0) * 1000.0
        time.sleep(settle)
        h = c.call("Runtime.evaluate", {"returnByValue": True, "expression":
                   "Math.max(document.documentElement?document.documentElement.scrollHeight:0,"
                   "document.body?document.body.scrollHeight:0)"})
        doc_h = int(h.get("result", {}).get("value") or 0)
        res["doc_height"] = doc_h
        shot = c.call("Page.captureScreenshot", {"format": "png", "fromSurface": True})
        with open(vp_path, "wb") as f:
            f.write(base64.b64decode(shot["data"]))
        if doc_h > height:
            shot = c.call("Page.captureScreenshot", {
                "format": "png", "fromSurface": True, "captureBeyondViewport": True,
                "clip": {"x": 0, "y": 0, "width": width, "height": min(doc_h, full_cap), "scale": 1}})
            with open(full_path, "wb") as f:
                f.write(base64.b64decode(shot["data"]))
        else:
            with open(full_path, "wb") as f:
                f.write(base64.b64decode(shot["data"]))
        res["memory"] = self.measure_memory()
        res["elsewhere"] = self.strangers()
        return res


def oneshot_screenshot(chrome, url, out_png, hermetic=True, js=True, timeout=90):
    """`chrome --headless=new --screenshot`: wall clock from process start to exit."""
    prof = tempfile.mkdtemp(prefix="lbench-prof-")
    args = [chrome] + BASE_FLAGS + ["--user-data-dir=" + prof, "--screenshot=" + out_png]
    if hermetic:
        args.append(HERMETIC)
    if not js:
        args.append("--blink-settings=scriptEnabled=false")
    args.append(url)
    t0 = time.perf_counter()
    p = subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                         stderr=subprocess.DEVNULL, start_new_session=True)
    _live.add((p.pid, prof))
    try:
        try:
            p.wait(timeout=timeout)
            ms = (time.perf_counter() - t0) * 1000.0
        except subprocess.TimeoutExpired:
            ms = None
    finally:
        kill_group(p.pid, p)
        shutil.rmtree(prof, ignore_errors=True)
        _live.discard((p.pid, prof))
    return ms
