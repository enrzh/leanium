"""The `run` command: orchestrates snapshots, servers, both browsers and the report."""
import json
import os
import platform
import subprocess
import sys
import time

from . import caps, idle
from . import chrome as C
from . import png, report, site
from .measure import MB, W, H, chrome_run, leanium_run, leanium_timed, summ

HERE = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def log(msg):
    print(msg, file=sys.stderr, flush=True)


def load_pages(path):
    with open(path) as f:
        spec = json.load(f)
    pages = []
    for p in spec["pages"]:
        if p.get("kind") == "scaling":
            for n in p["sizes"]:
                pages.append({"name": "%s-%d" % (p["name"], n), "kind": "scaling",
                              "generator": p["generator"], "size": n})
        else:
            pages.append(dict(p))
    return pages


def resolve_leanium(arg):
    path = arg or os.environ.get(C.ENV_LEANIUM)
    if not path:
        for cand in (os.path.join(os.environ.get("CARGO_TARGET_DIR", ""), "release", "leanium"),
                     os.path.join(os.path.dirname(os.path.dirname(HERE)), "target", "release", "leanium")):
            if os.access(cand, os.X_OK) and cand != "release/leanium":
                path = cand
                break
    if not path or not os.access(path, os.X_OK):
        raise SystemExit("leanium binary not found: pass --leanium PATH or set %s" % C.ENV_LEANIUM)
    return path


def ensure_snapshot(page, snapdir, live, leanium):
    d = os.path.join(snapdir, page["name"])
    if page.get("generator"):
        if not os.path.exists(os.path.join(d, "manifest.json")):
            log("generating %s" % page["name"])
            site.generate(page["generator"], page["size"], d)
        return d
    if live:
        return None
    if not os.path.exists(os.path.join(d, "manifest.json")):
        base = os.path.join(snapdir, page["record"]) if page.get("record") else d
        if not os.path.exists(os.path.join(base, "manifest.json")):
            log("snapshotting %s (needs network once)" % page["url"])
            site.snapshot(page["url"], base, log)
        if page.get("record"):
            log("recording what the scripts of %s load (needs network once)" % page["url"])
            site.record(base, d, leanium, log)
    return d


def aggregate_leanium(runs):
    ok = [r for r in runs if r.get("ok")]
    keys = ["wall_ms", "pixels_ms", "encode_ms", "engine_ms", "stats_total_ms", "footprint_mb",
            "rss_time_mb", "stats_peak_rss_mb", "rss_crosscheck_diff"]
    return {k: summ([r.get(k) for r in ok]) for k in keys}


def aggregate_chrome(runs):
    ok = [r for r in runs if r.get("ok")]
    out = {}
    for k in ("launch_ready_ms", "nav_to_load_ms", "nav_to_pixels_ms"):
        out[k] = summ([r.get(k) for r in ok])
    out["oneshot_wall_ms"] = summ([r.get("oneshot_wall_ms") for r in runs])
    for k, src in (("nt_response_end_ms", "responseEnd"), ("nt_dcl_ms", "dcl"), ("nt_load_ms", "load"), ("fcp_ms", "fcp")):
        out[k] = summ([(r.get("nav_timing") or {}).get(src) for r in ok])
    def mem(r, f):
        return r["memory"][f]
    good = [r for r in ok if r.get("memory", {}).get("ok")]
    out["mem_total_mb"] = summ([mem(r, "total") / MB for r in good])
    out["mem_settled_mb"] = summ([r["settled"]["total"] / MB for r in good])
    out["mem_peaksum_mb"] = summ([mem(r, "peak_sum") / MB for r in good])
    out["n_procs"] = summ([mem(r, "n_procs") for r in good])
    out["renderer_mb"] = summ([mem(r, "renderer_total") / MB for r in good])
    out["n_renderers"] = summ([mem(r, "n_renderers") for r in good])
    out["largest_renderer_mb"] = summ([mem(r, "largest_renderer") / MB for r in good])
    return out


def run(args):
    leanium = resolve_leanium(args.leanium)
    chrome = None if args.skip_chrome else C.resolve_chrome(args.chrome)
    out = os.path.abspath(args.out)
    shots = os.path.join(out, "shots")
    os.makedirs(shots, exist_ok=True)
    snapdir = os.path.abspath(args.snapshots or os.path.join(HERE, "snapshots"))
    pages = load_pages(args.pages or os.path.join(HERE, "pages.json"))
    if args.only:
        want = set(args.only.split(","))
        pages = [p for p in pages if p["name"] in want or p.get("generator") in want]
    results = {"meta": {"date": time.strftime("%Y-%m-%d %H:%M:%S"), "mode": "live" if args.live else "snapshot",
                        "runs": args.runs, "chrome_js": args.chrome_js, "settle_s": args.settle,
                        "machine": platform.machine(), "cpus": os.cpu_count(), "loadavg_start": os.getloadavg(), "macos": platform.mac_ver()[0],
                        "leanium_binary": os.path.basename(leanium),
                        "chrome_version": C.chrome_version(chrome) if chrome else None},
               "pages": {}, "warnings": []}
    warn = results["warnings"]
    leaks = []
    js = args.chrome_js in ("on", "both")
    cap = caps.probe(leanium)
    results["meta"]["leanium_caps"] = cap
    mode = args.leanium_js
    if mode == "auto":
        mode = "both" if cap["no_js_flag"] else "default"
    if mode in ("nojs", "both") and not cap["no_js_flag"]:
        raise SystemExit("--leanium-js %s needs a leanium with --no-js (see `leanium --help`)" % mode)
    results["meta"]["leanium_js_mode"] = mode
    results["meta"]["chrome_js"] = args.chrome_js
    results["meta"]["wait_idle"] = args.wait_idle
    base_modes = {"default": [("leanium", ())], "nojs": [("leanium", ("--no-js",))],
              "both": [("leanium", ()), ("leanium_nojs", ("--no-js",))]}[mode]
    # Pairing B: Chrome's screenshot is taken right after `load`, so Leanium's is too.
    at_load = "--screenshot-at" in cap["flags"] and mode != "nojs"
    results["meta"]["pairing_b_at_load"] = at_load
    # Chrome runs with every other host blocked; without the same, scripts of a
    # snapshot fetch from the internet and that is what gets measured.
    local_only = "--local-only" in cap["flags"]
    if not args.live and not local_only:
        warn.append("this leanium has no --local-only: scripts in snapshots may have used the real network (Chrome's cannot)")
    cmodes = [("chrome", js)] + ([("chrome_nojs", False)] if args.chrome_js == "both" else [])
    # start-up floor for Leanium
    startup = []
    for _ in range(args.runs + 1):
        r = leanium_timed(leanium, "data:text/html,<p>x</p>", os.path.join(shots, ".startup.png"))
        if r.get("ok"):
            startup.append(r["wall_ms"])
    results["leanium_startup"] = summ(startup[1:])
    if args.live:
        pages = [p for p in pages if not p.get("record")]  # live, that is the same page again
    for page in pages:
        name = page["name"]
        log("== %s" % name)
        lmodes = list(base_modes)
        if at_load and page.get("kind") != "scaling":  # those have no scripts
            lmodes.append(("leanium_load", ("--screenshot-at", "load")))
        if local_only and not args.live:
            lmodes = [(k, extra + ("--local-only",)) for k, extra in lmodes]
        d = ensure_snapshot(page, snapdir, args.live, leanium)
        srv = site.ServerProcess(d) if d else None
        entry = {"kind": page.get("kind", "real"), "generator": page.get("generator"), "size": page.get("size")}
        for key, _ in lmodes:
            entry[key] = {"runs": []}
        for key, _ in cmodes:
            entry[key] = {"runs": []}
        try:
            if srv:
                srv.__enter__()
                url = srv.base
            else:
                url = page["url"]
            hermetic = srv is not None
            lshot = os.path.join(shots, name + ".leanium.png")
            cshot = os.path.join(shots, name + ".chrome.png")
            do_chrome = chrome and not (args.skip_chrome_scaling and page.get("kind") == "scaling")
            # warm-up (discarded but recorded), then alternate Leanium/Chrome, never concurrently
            entry["idle"] = idle.wait_idle(args.wait_idle, args.wait_idle_timeout, log=log)
            if entry["idle"]["timed_out"]:
                warn.append("%s: --wait-idle %.2f timed out after %.0fs (load %.2f)" % (
                    name, args.wait_idle, entry["idle"]["waited_s"], entry["idle"]["load"]))
            for key, extra in lmodes:
                entry[key]["warmup"] = leanium_run(leanium, url, lshot if key == "leanium" else "%s.%s.png" % (lshot, key[8:]), extra, srv)
            if do_chrome:
                for key, cjs in cmodes:
                    entry[key]["warmup"] = chrome_run(chrome, url, cshot if key == "chrome" else cshot + ".nojs.png",
                                                      cjs, hermetic, args.settle, watch=hermetic)
            for i in range(args.runs):
                if args.wait_idle:
                    # --wait-idle-timeout is a budget per page, shared by all its runs
                    w = idle.wait_idle(args.wait_idle, max(0.0, args.wait_idle_timeout - entry["idle"]["waited_s"]))
                    entry["idle"]["waited_s"] += w["waited_s"]
                    entry["idle"]["timed_out"] = entry["idle"]["timed_out"] or w["timed_out"]
                for key, extra in lmodes:
                    entry[key]["runs"].append(leanium_run(leanium, url, lshot if key == "leanium" else "%s.%s.png" % (lshot, key[8:]), extra, srv))
                    if do_chrome and key == "leanium":
                        for ck, cjs in cmodes:
                            entry[ck]["runs"].append(chrome_run(chrome, url, cshot if ck == "chrome" else cshot + ".nojs.png",
                                                                cjs, hermetic, args.settle))
            if srv:
                entry["server_stats"] = srv.stats()
                nf = entry["server_stats"]["notfound"]
                if nf:
                    warn.append("%s: %d request(s) answered 404 by the local server, e.g. %s" % (name, len(nf), sorted(set(nf))[:3]))
        finally:
            if srv:
                srv.__exit__()
        for key, _ in lmodes:
            entry[key]["summary"] = aggregate_leanium(entry[key]["runs"])
        for key, _ in cmodes:
            entry[key]["summary"] = aggregate_chrome(entry[key]["runs"])
        for key, _ in lmodes:
          for r in entry[key]["runs"]:
            if not r.get("ok"):
                warn.append("%s: Leanium run failed (%s): %s" % (name, key, r.get("error")))
            elif r.get("rss_crosscheck_diff", 0) > 0.10:
                warn.append("%s: Leanium max RSS differs %.0f%% between `time -l` and --stats" % (name, r["rss_crosscheck_diff"] * 100))
            elif not r.get("png_ok"):
                warn.append("%s: Leanium wrote no PNG" % name)
        for key, cjs in cmodes:
         for r in entry[key]["runs"]:
            if not r.get("ok"):
                warn.append("%s: Chrome CDP run failed (%s): %s" % (name, key, r.get("error")))
                continue
            if not r["memory"]["ok"]:
                warn.append("%s: Chrome footprint incomplete: %s" % (name, r["memory"]["error"]))
            mm = r["memory"]["mismatch"]
            if mm["tree_only"] or mm["token_only"]:
                warn.append("%s: Chrome process discovery disagrees (ppid tree vs profile token): %s" % (name, mm))
            if r.get("viewport_warning"):
                warn.append("%s: Chrome %s" % (name, r["viewport_warning"]))
            if r.get("oneshot_wall_ms") is None and cjs:  # JS-off one-shot is skipped by design
                warn.append("%s: Chrome one-shot --screenshot produced no PNG" % name)
        for key, _ in lmodes:
            got = sum(r.get("elsewhere_bytes", 0) for r in [entry[key]["warmup"]] + entry[key]["runs"])
            if got:
                leaks.append("%s: Leanium (%s) received %d bytes from outside the local snapshot server" % (name, key, got))
        for key, _ in cmodes:
            urls = entry[key].get("warmup", {}).get("elsewhere")
            if urls:
                leaks.append("%s: Chrome (%s) reached the internet: %s" % (name, key, urls[:3]))
        # screenshot comparison (sizes must be exactly 1280x720)
        try:
            if os.path.exists(cshot) and os.path.exists(lshot):
                entry["compare"] = png.compare(lshot, cshot, (W, H))
            else:
                entry["compare"] = {"error": "skipped (no Chrome run)" if not os.path.exists(cshot) else "missing screenshot"}
        except Exception as e:
            entry["compare"] = {"error": str(e)}
            warn.append("%s: screenshot comparison failed: %s" % (name, e))
        entry["loadavg_end"] = os.getloadavg()
        if entry["loadavg_end"][0] > 0.5 * (os.cpu_count() or 1):
            warn.append("%s: machine busy (1-min load %.1f on %d CPUs); timings are noisy" % (
                name, entry["loadavg_end"][0], os.cpu_count() or 1))
        results["pages"][name] = entry
        with open(os.path.join(out, "results.json"), "w") as f:
            json.dump(results, f, indent=1, default=str)
    results["scaling"] = report.scaling_tables(results)
    results["m1"] = report.evaluate(results)
    warn += leaks
    results["leaks"] = leaks
    left = C.leftover_processes()
    if left:
        warn.append("leftover Chrome processes after run: %s" % [p for p, _ in left])
    with open(os.path.join(out, "results.json"), "w") as f:
        json.dump(results, f, indent=1, default=str)
    report.write_md(results, os.path.join(out, "results.md"))
    report.write_sheet(results, out, os.path.join(out, "sheet.html"))
    log("wrote %s" % os.path.join(out, "results.md"))
    return results
