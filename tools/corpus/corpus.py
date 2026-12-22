#!/usr/bin/env python3
"""Leanium rendering corpus: which real pages render wrongly, and why.

Snapshots ~45 public pages (reusing tools/bench), renders each with Leanium and
Chrome at 1280x720 and full page, scores the pair, records warnings, crashes,
timings and memory, and writes report.md / report.html / report.json.
See README.md.  Python 3 standard library only.
"""
import argparse
import collections
import concurrent.futures as cf
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
BENCH = os.path.join(os.path.dirname(HERE), "bench")
sys.path.insert(0, BENCH)
sys.path.insert(0, HERE)

from lbench import caps, idle, png, site  # noqa: E402
from lbench import chrome as C  # noqa: E402

MB = 1024.0 * 1024.0
W, H = 1280, 720

# classification thresholds (see README "How pages are classified")
STRUCT_BROKEN = 0.72     # structure score below this: layout-broken
HEIGHT_BROKEN = 0.70     # min(h)/max(h) below this: layout-broken
GRID_STYLE = 0.05        # coarse colour grid difference above this: style-differs
INK_STYLE = 0.035        # per-region ink difference above this: style-differs
BLANK_INK = 0.0005       # ink share below this: blank
JS_STRUCT = 0.80         # Chrome JS-off vs JS-on structure below this: page needs JS

CRASH_ORDER = {"panic": 0, "signal": 1, "hang": 2, "no-output": 3, "error-exit": 4}
CLASS_ORDER = ["crash", "blank", "layout-broken", "style-differs", "close", "ref-failed", "snapshot-failed"]


def log(msg):
    print(msg, file=sys.stderr, flush=True)


# ------------------------------------------------------------------ running

def _kill(p):
    try:
        os.killpg(p.pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        pass


TIME_LINE = re.compile(r"^\s+[\d.]+\s+\S")  # /usr/bin/time -l statistics rows


def run_leanium(leanium, url, png_path, extra=(), timeout=60, full=False, mem=False):
    """One engine invocation; never raises. Returns a record with exit status,
    crash kind, stats JSON, warnings/errors from stderr, wall ms, peak footprint."""
    try:
        os.unlink(png_path)
    except OSError:
        pass
    cmd = [leanium, "--headless", "--screenshot", png_path, "--width", str(W), "--height", str(H), "--stats"]
    if full:
        cmd.append("--full-page")
    cmd += list(extra) + [url]
    if mem:
        cmd = ["/usr/bin/time", "-l"] + cmd
    t0 = time.perf_counter()
    p = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                         text=True, errors="replace", start_new_session=True)
    hang = False
    try:
        out, err = p.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        hang = True
        _kill(p)
        out, err = p.communicate()
    wall = (time.perf_counter() - t0) * 1000.0
    rc = p.returncode
    r = {"rc": rc, "hang": hang, "wall_ms": wall, "png": os.path.exists(png_path)}
    fp = re.search(r"(\d+)\s+peak memory footprint", err)
    if fp:
        r["footprint_mb"] = int(fp.group(1)) / MB
    lines = [l for l in err.splitlines() if l.strip() and not TIME_LINE.match(l)
             and not re.match(r"^\s*[\d.]+ real\b", l)]
    r["warnings"] = [l.strip() for l in lines if re.search(r"\bwarning\b", l, re.I)]
    r["errors"] = [l.strip() for l in lines if re.search(r"\berror\b|panicked|overflowed", l, re.I)]
    r["stderr_tail"] = "\n".join(lines[-12:])[-1500:]
    try:
        r["stats"] = json.loads(out.strip().splitlines()[-1])
    except Exception:
        r["stats"] = None
    kind = None
    panic = re.search(r"panicked at|has overflowed its stack|RUST_BACKTRACE", err)
    if hang:
        kind = "hang"
    elif panic or rc == 101:
        kind = "panic"
    elif rc is not None and (rc < 0 or rc > 128):
        kind = "signal"
    elif rc != 0:
        kind = "error-exit"
    elif not r["png"]:
        kind = "no-output"
    r["crash_kind"] = kind
    return r


def run_chrome(chrome, url, prefix, js, settle, load_timeout):
    out = {"js": js}
    vp, full = prefix + ".vp.png", prefix + ".full.png"
    try:
        with C.ChromeSession(chrome, hermetic=True, js=js) as s:
            out.update(s.corpus_shoot(url, vp, full, W, H, settle, load_timeout=load_timeout))
        m = out.pop("memory")
        out["footprint_mb"] = m["total"] / MB
        out["n_procs"] = m["n_procs"]
        out["memory_ok"] = m["ok"]
        out["ok"] = bool(os.path.exists(vp)) and not out.get("nav_error")
        if out.get("nav_error"):
            out["error"] = "navigation: %s" % out["nav_error"]
    except Exception as e:
        out.update(ok=False, error=str(e)[:300])
    out["vp"], out["full"] = vp, full
    return out


class Timeout(Exception):
    pass


def snapshot_page(page, snapdir, refresh, deadline_s=300):
    d = os.path.join(snapdir, page["name"])
    man = os.path.join(d, "manifest.json")
    if refresh and os.path.isdir(d):
        shutil.rmtree(d)
    if not os.path.exists(man):
        def on_alarm(*_):
            raise Timeout("snapshot exceeded %ds" % deadline_s)
        old = signal.signal(signal.SIGALRM, on_alarm)
        signal.alarm(deadline_s)
        try:
            site.snapshot(page["url"], d, lambda m: None)
        finally:
            signal.alarm(0)
            signal.signal(signal.SIGALRM, old)
    with open(man) as f:
        m = json.load(f)
    return d, {"ok": True, "resources": len(m.get("resources", {})) - 1, "failed": len(m.get("failed", [])),
               "bytes": m.get("total_bytes")}


# ------------------------------------------------------------------ scoring

def _clip(x):
    return max(0.0, min(1.0, x))


def top_warning(warnings):
    """Most frequent warning after masking URLs and numbers: (text, count)."""
    if not warnings:
        return None, 0
    norm = collections.Counter()
    sample = {}
    for w in warnings:
        n = re.sub(r"^leanium:\s*(warning:)?\s*", "", w, flags=re.I)
        n = re.sub(r"https?://\S+|file://\S+|data:\S+", "<url>", n)
        n = re.sub(r"\d+", "N", n)
        norm[n] += 1
        sample.setdefault(n, re.sub(r"^leanium:\s*(warning:)?\s*", "", w, flags=re.I))
    n, c = norm.most_common(1)[0]
    return n[:140], c


def _worst_crash(*runs):
    kinds = [r.get("crash_kind") for r in runs if r and r.get("crash_kind")]
    return min(kinds, key=lambda k: CRASH_ORDER[k]) if kinds else None


def score_pair(lrec, crec, full_cap):
    """Compare one Leanium mode against one Chrome reference. Returns a dict."""
    vp, full = lrec.get("viewport") or {}, lrec.get("full") or {}
    s = {"mode_ok": True}
    kind = _worst_crash(vp, full)
    if kind:
        s.update(cls="crash", crash_kind=kind, similarity=0.0)
        return s
    if not crec or not crec.get("ok"):
        s.update(cls="ref-failed", similarity=None, note=(crec or {}).get("error", "no Chrome render"))
        return s
    notes = []
    try:
        cmp_ = png.compare(vp["png_path"], crec["vp"], (W, H))
    except Exception as e:
        cmp_ = None
        notes.append("viewport compare failed: %s" % e)
    try:
        st = png.structure(full["png_path"], crec["full"], full_cap)
    except Exception as e:
        st = None
        notes.append("structure failed: %s" % e)
    if st is None and cmp_ is None:
        s.update(cls="ref-failed", similarity=None, note="; ".join(notes))
        return s
    lh = ((vp.get("stats") or {}).get("content_height"))
    ch = crec.get("doc_height") or 0
    hs = None
    if lh and ch:
        hs = min(lh, ch) / float(max(lh, ch))
        s["height_ratio"] = round(lh / float(ch), 3)
    s["content_height"] = {"leanium": lh, "chrome": ch}
    if cmp_:
        s["grid_diff"], s["ink_diff"] = cmp_["grid_diff"], cmp_["ink_diff"]
    if st:
        s.update(structure=st["structure"], struct_y=st["struct_y"], struct_x=st["struct_x"],
                 ink_ratio=st["ink_ratio"])
    structure = st["structure"] if st else (cmp_ and 1 - cmp_["ink_diff"] * 4) or 0.0
    color = 1 - _clip((cmp_["grid_diff"] if cmp_ else 0.25) / 0.25)
    hscore = hs if hs is not None else 1.0
    sim = 0.4 * structure + 0.3 * color + 0.3 * hscore
    s["similarity"] = round(sim, 3)
    ink_l = st["ink_a"] if st else (cmp_ or {}).get("ink_a", 1)
    ink_c = st["ink_b"] if st else (cmp_ or {}).get("ink_b", 1)
    if ink_l < BLANK_INK and ink_c >= BLANK_INK:
        cls = "blank"
    elif ink_l < BLANK_INK and ink_c < BLANK_INK:
        cls, notes = "close", notes + ["both blank"]
    elif structure < STRUCT_BROKEN or (hs is not None and hs < HEIGHT_BROKEN):
        cls = "layout-broken"
        if hs is not None and hs < HEIGHT_BROKEN:
            notes.append("height %s vs %s px" % (int(lh), ch))
    elif cmp_ and (cmp_["grid_diff"] > GRID_STYLE or cmp_["ink_diff"] > INK_STYLE):
        cls = "style-differs"
    else:
        cls = "close"
    s["cls"] = cls
    if notes:
        s["note"] = "; ".join(notes)
    return s


def score_page(rec, outdir, full_cap):
    """Score every Leanium mode of one raw page record, write the montage."""
    name = rec["name"]
    sc = {}
    if rec.get("snapshot", {}).get("error"):
        return {"primary": {"cls": "snapshot-failed", "similarity": None, "note": rec["snapshot"]["error"]}, "modes": {}}
    chrome = rec.get("chrome", {})
    pair = {"nojs": "off", "js": "on"}
    for mode, lrec in rec["leanium"].items():
        sc[mode] = score_pair(lrec, chrome.get(pair[mode]), full_cap)
    primary = sc.get("nojs") or next(iter(sc.values()))
    pmode = "nojs" if "nojs" in sc else next(iter(sc))
    # the same Leanium render against Chrome with scripts on (what a user would see)
    vs_on = score_pair(rec["leanium"][pmode], chrome.get("on"), full_cap) if "on" in chrome and pmode == "nojs" else None
    # does the page need JavaScript? Chrome JS-off vs JS-on
    jsd = None
    off, on = chrome.get("off"), chrome.get("on")
    if off and on and off.get("ok") and on.get("ok"):
        try:
            st = png.structure(off["full"], on["full"], full_cap)
            hr = min(off["doc_height"], on["doc_height"]) / float(max(off["doc_height"], on["doc_height"], 1))
            jsd = {"structure": st["structure"], "height_ratio": round(hr, 3),
                   "needs_js": st["structure"] < JS_STRUCT or hr < 0.8}
        except Exception as e:
            jsd = {"error": str(e)}
    # thumbnails: Leanium | Chrome (JS off) [| Chrome (JS on) if the page needs JS]
    thumb, thumb_error = None, None
    try:
        lfull = rec["leanium"][pmode].get("full", {}).get("png_path")
        refs = [chrome[k]["full"] for k in ("off", "on") if k in chrome and chrome[k].get("ok")]
        if refs and lfull and os.path.exists(lfull):
            panels = [lfull, refs[0]] + ([refs[1]] if jsd and jsd.get("needs_js") and len(refs) > 1 else [])
            os.makedirs(os.path.join(outdir, "thumbs"), exist_ok=True)
            tp = os.path.join(outdir, "thumbs", name + ".png")
            png.montage(panels, tp)
            thumb = os.path.relpath(tp, outdir)
    except Exception as e:
        thumb_error = str(e)
    return {"primary_mode": pmode, "primary": primary, "modes": sc, "js_dependence": jsd, "thumb": thumb,
            "vs_js_on": vs_on,
            "thumb_error": thumb_error}


def _score_job(args):
    path, outdir, full_cap = args
    with open(path) as f:
        rec = json.load(f)
    return rec["name"], score_page(rec, outdir, full_cap)


# ---------------------------------------------------------------------- run

def load_pages(path, only=None, category=None):
    with open(path) as f:
        pages = json.load(f)["pages"]
    if only:
        want = set(only.split(","))
        pages = [p for p in pages if p["name"] in want]
    if category:
        cats = set(category.split(","))
        pages = [p for p in pages if p["category"] in cats]
    return pages


def render_page(page, a, leanium, chrome, lmodes, chrome_keys, outdir, snapdir):
    name = page["name"]
    rec = {"name": name, "category": page["category"], "url": page["url"], "note": page.get("note"),
           "leanium": {}, "chrome": {}}
    shots = os.path.join(outdir, "shots")
    try:
        d, info = snapshot_page(page, snapdir, a.refresh)
        rec["snapshot"] = info
    except BaseException as e:
        if isinstance(e, KeyboardInterrupt):
            raise
        rec["snapshot"] = {"ok": False, "error": "%s: %s" % (type(e).__name__, str(e)[:200])}
        return rec
    rec["idle"] = idle.wait_idle(a.wait_idle, a.wait_idle_timeout, log=log)
    with site.ServerProcess(d) as srv:
        url = srv.base
        leaks = rec["leaks"] = []

        def checked(mode, *args, **kw):
            before = srv.stats()
            r = run_leanium(leanium, url, *args, **kw)
            got = srv.elsewhere(before, r["stats"])
            if got:
                leaks.append("%s: Leanium (%s) received %d bytes from outside the local snapshot server" % (name, mode, got))
            return r
        try:
            for mode, extra in lmodes:
                lp = os.path.join(shots, "%s.leanium-%s" % (name, mode))
                vp = checked(mode, lp + ".vp.png", extra, a.timeout, full=False, mem=True)
                vp["png_path"] = lp + ".vp.png"
                # timing is noisy on a shared machine: minimum of --ms-runs viewport runs
                walls = [vp["wall_ms"]]
                for _ in range(max(0, a.ms_runs - 1)):
                    walls.append(checked(mode, lp + ".vp.png", extra, a.timeout)["wall_ms"])
                vp["wall_ms_min"] = min(walls)
                vp["wall_ms_all"] = walls
                vp["loadavg"] = os.getloadavg()[0]
                fp = checked(mode, lp + ".full.png", extra, a.timeout, full=True)
                fp["png_path"] = lp + ".full.png"
                rec["leanium"][mode] = {"viewport": vp, "full": fp, "extra": list(extra)}
            if chrome:
                for key in chrome_keys:
                    rec["chrome"][key] = run_chrome(chrome, url, os.path.join(shots, "%s.chrome-%s" % (name, key)),
                                                    key == "on", a.settle, a.load_timeout)
                    if rec["chrome"][key].get("elsewhere"):
                        leaks.append("%s: Chrome (%s) reached the internet: %s" % (name, key, rec["chrome"][key]["elsewhere"][:3]))
            rec["server"] = srv.stats()
        finally:
            pass
    return rec


def cmd_run(a):
    leanium = a.leanium or os.environ.get(C.ENV_LEANIUM)
    if not leanium or not os.access(leanium, os.X_OK):
        raise SystemExit("leanium binary not found: pass --leanium PATH or set %s" % C.ENV_LEANIUM)
    chrome = None if a.no_chrome else C.resolve_chrome(a.chrome)
    out = os.path.abspath(a.out)
    for sub in ("shots", "raw", "thumbs"):
        os.makedirs(os.path.join(out, sub), exist_ok=True)
    snapdir = os.path.abspath(a.snapshots or os.path.join(HERE, "snapshots"))
    pages = load_pages(a.pages or os.path.join(HERE, "pages.json"), a.only, a.category)
    cap = caps.probe(leanium)
    if cap["no_js_flag"]:
        lmodes = [("nojs", ("--no-js",))] + ([("js", ())] if a.leanium_js in ("auto", "both") else [])
    else:
        lmodes = [("nojs", ())]   # no scripts run: this IS the no-JS mode
    # as Chrome's --host-resolver-rules: scripts in a snapshot must not reach the internet
    if "--local-only" in cap["flags"]:
        lmodes = [(m, extra + ("--local-only",)) for m, extra in lmodes]
    else:
        log("WARNING: this leanium has no --local-only: scripts in snapshots may use the real network")
    chrome_keys = ["off"] + (["on"] if a.chrome_js in ("both", "on") else [])
    meta = {"date": time.strftime("%Y-%m-%d %H:%M:%S"), "viewport": [W, H], "full_cap_rows": a.full_cap,
            "leanium_caps": cap, "leanium_modes": [m for m, _ in lmodes], "chrome_keys": chrome_keys,
            "chrome_version": C.chrome_version(chrome) if chrome else None, "timeout_s": a.timeout,
            "cpus": os.cpu_count(), "loadavg_start": os.getloadavg(), "pages": len(pages)}
    log("engine: %s" % cap["statement"])
    leaks = []
    for i, page in enumerate(pages):
        log("== [%d/%d] %s" % (i + 1, len(pages), page["name"]))
        rec = render_page(page, a, leanium, chrome, lmodes, chrome_keys, out, snapdir)
        with open(os.path.join(out, "raw", page["name"] + ".json"), "w") as f:
            json.dump(rec, f, indent=1, default=str)
        leaks += rec.get("leaks", [])
    left = C.leftover_processes()
    if left:
        log("WARNING: leftover Chrome processes: %s" % [p for p, _ in left])
    meta["leftover_chrome"] = len(left)
    meta["leaks"] = leaks
    with open(os.path.join(out, "meta.json"), "w") as f:
        json.dump(meta, f, indent=1, default=str)
    build_reports(out, a.full_cap, a.workers, [p["name"] for p in pages])
    for leak in leaks:
        log("LEAK: " + leak)
    return 1 if leaks else 0


def build_reports(out, full_cap, workers, names=None):
    import cpreport
    with open(os.path.join(out, "meta.json")) as f:
        meta = json.load(f)
    files = sorted(f for f in os.listdir(os.path.join(out, "raw")) if f.endswith(".json"))
    if names is not None:
        files = [f for f in files if f[:-5] in set(names)]
    jobs = [(os.path.join(out, "raw", f), out, full_cap) for f in files]
    scores = {}
    log("scoring %d pages (%d workers)" % (len(jobs), workers))
    with cf.ProcessPoolExecutor(max_workers=workers) as ex:
        for name, sc in ex.map(_score_job, jobs):
            scores[name] = sc
    pages = []
    for f in files:
        with open(os.path.join(out, "raw", f)) as fh:
            rec = json.load(fh)
        rec["score"] = scores[rec["name"]]
        tw, n = top_warning(sum(((m.get("viewport") or {}).get("warnings") or [] for m in rec["leanium"].values()), []))
        rec["top_warning"] = {"text": tw, "count": n}
        pages.append(rec)
    results = {"meta": meta, "pages": pages}
    cpreport.write_all(results, out)
    with open(os.path.join(out, "report.json"), "w") as f:
        json.dump(results, f, indent=1, default=str)
    log("wrote %s" % os.path.join(out, "report.md"))
    return 0


def main(argv=None):
    ap = argparse.ArgumentParser(prog="corpus.py", description=__doc__)
    sub = ap.add_subparsers(dest="cmd", required=True)
    r = sub.add_parser("run", help="snapshot, render, score, report")
    r.add_argument("--out", default=os.path.join(HERE, "out"))
    r.add_argument("--pages", help="pages.json (default: tools/corpus/pages.json)")
    r.add_argument("--only", help="comma separated page names")
    r.add_argument("--category", help="comma separated categories")
    r.add_argument("--snapshots", help="snapshot directory (default: tools/corpus/snapshots)")
    r.add_argument("--refresh", action="store_true", help="fetch the snapshots again")
    r.add_argument("--leanium", help="leanium binary (or env LEANIUM_BENCH_LEANIUM)")
    r.add_argument("--chrome", help="Chrome binary (or env LEANIUM_BENCH_CHROME)")
    r.add_argument("--no-chrome", action="store_true", help="engine only (no similarity, no reference)")
    r.add_argument("--chrome-js", choices=("off", "on", "both"), default="both",
                   help="reference renders: JS off (fair for an engine without scripts), on, or both (default; "
                        "both also tells which pages need JS)")
    r.add_argument("--leanium-js", choices=("auto", "nojs", "both"), default="auto",
                   help="if `leanium --help` lists --no-js: auto/both run it with and without scripts")
    r.add_argument("--timeout", type=float, default=60.0, help="seconds per Leanium invocation (hang limit)")
    r.add_argument("--load-timeout", type=float, default=45.0, help="seconds Chrome waits for the load event")
    r.add_argument("--settle", type=float, default=0.4)
    r.add_argument("--ms-runs", type=int, default=3, help="viewport runs per page; the report shows the minimum time")
    r.add_argument("--full-cap", type=int, default=png.PROFILE_ROWS, help="top rows of full-page shots analysed")
    r.add_argument("--wait-idle", type=float, default=0.0, metavar="LOAD")
    r.add_argument("--wait-idle-timeout", type=float, default=300.0)
    r.add_argument("--workers", type=int, default=3, help="processes for scoring (after rendering)")
    rp = sub.add_parser("report", help="re-score and rewrite the reports of an existing out directory")
    rp.add_argument("dir")
    rp.add_argument("--full-cap", type=int, default=png.PROFILE_ROWS)
    rp.add_argument("--workers", type=int, default=3)
    ls = sub.add_parser("list", help="print the corpus")
    ls.add_argument("--pages")
    a = ap.parse_args(argv)
    if a.cmd == "list":
        for p in load_pages(a.pages or os.path.join(HERE, "pages.json")):
            print("%-16s %-16s %s" % (p["name"], p["category"], p["url"]))
        return 0
    if a.cmd == "report":
        return build_reports(os.path.abspath(a.dir), a.full_cap, a.workers)
    return cmd_run(a)


if __name__ == "__main__":
    sys.exit(main())
