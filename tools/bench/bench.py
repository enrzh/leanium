#!/usr/bin/env python3
"""Leanium benchmark harness. See README.md. Standard library only."""
import argparse
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)


def main(argv=None):
    ap = argparse.ArgumentParser(prog="bench.py", description=__doc__)
    sub = ap.add_subparsers(dest="cmd", required=True)

    r = sub.add_parser("run", help="measure Leanium and Chrome, write results.json/results.md")
    r.add_argument("--pages", help="pages.json (default: tools/bench/pages.json)")
    r.add_argument("--runs", type=int, default=5)
    r.add_argument("--out", default=os.path.join(HERE, "out"))
    r.add_argument("--leanium", help="leanium binary (or env LEANIUM_BENCH_LEANIUM)")
    r.add_argument("--chrome", help="Chrome binary (or env LEANIUM_BENCH_CHROME)")
    r.add_argument("--snapshots", help="snapshot directory (default: tools/bench/snapshots)")
    r.add_argument("--live", action="store_true", help="use the live URLs instead of local snapshots")
    r.add_argument("--chrome-js", choices=("on", "off", "both"), default="on",
                   help="Chrome with scripts on/off; 'both' adds a JS-off row next to every JS-on row")
    r.add_argument("--leanium-js", choices=("auto", "default", "nojs", "both"), default="auto",
                   help="Leanium script mode; auto = both modes if `leanium --help` lists --no-js, else default")
    r.add_argument("--wait-idle", type=float, default=0.0, metavar="LOAD",
                   help="before each measured page/run wait until the 1-minute load average is below LOAD")
    r.add_argument("--wait-idle-timeout", type=float, default=300.0, help="seconds to wait at most (then measure anyway and warn)")
    r.add_argument("--settle", type=float, default=1.5, help="seconds Chrome idles before the last footprint sample")
    r.add_argument("--only", help="comma separated page names or generator names")
    r.add_argument("--skip-chrome", action="store_true")
    r.add_argument("--skip-chrome-scaling", action="store_true", help="do not run Chrome on generated scaling pages")

    s = sub.add_parser("snapshot", help="save a page and its sub-resources for offline serving")
    s.add_argument("url")
    s.add_argument("dir")

    rc = sub.add_parser("record", help="copy a snapshot and add what its scripts load at run time (needs network)")
    rc.add_argument("snapshot")
    rc.add_argument("dir")
    rc.add_argument("--leanium", help="leanium binary (or env LEANIUM_BENCH_LEANIUM)")

    v = sub.add_parser("serve", help="serve a snapshot directory on 127.0.0.1")
    v.add_argument("dir")
    v.add_argument("--port", type=int, default=0)

    g = sub.add_parser("gen", help="write a generated page (paragraphs|table|cards)")
    g.add_argument("kind")
    g.add_argument("n", type=int)
    g.add_argument("dir")

    c = sub.add_parser("compare", help="coarse similarity of two 1280x720 PNGs")
    c.add_argument("leanium_png")
    c.add_argument("chrome_png")

    sh = sub.add_parser("sheet", help="write sheet.html (side by side) from a results directory")
    sh.add_argument("dir")

    j = sub.add_parser("js", help="JS micro-suite and DOM suite (Leanium: not supported yet)")
    j.add_argument("--runs", type=int, default=5)
    j.add_argument("--out", default=os.path.join(HERE, "out"))
    j.add_argument("--leanium")
    j.add_argument("--chrome")

    a = ap.parse_args(argv)
    from lbench import site
    if a.cmd == "run":
        from lbench import run
        res = run.run(a)
        print(open(os.path.join(a.out, "results.md")).read())
        for leak in res["leaks"]:
            print("LEAK: " + leak, file=sys.stderr)
        return 1 if res["leaks"] else 0
    if a.cmd == "snapshot":
        site.snapshot(a.url, a.dir, print)
    elif a.cmd == "record":
        from lbench import run
        site.record(a.snapshot, a.dir, run.resolve_leanium(a.leanium), print)
    elif a.cmd == "serve":
        site.serve(a.dir, a.port)
    elif a.cmd == "gen":
        site.generate(a.kind, a.n, a.dir)
    elif a.cmd == "compare":
        from lbench import png
        print(json.dumps(png.compare(a.leanium_png, a.chrome_png, (1280, 720)), indent=1))
    elif a.cmd == "sheet":
        from lbench import report
        with open(os.path.join(a.dir, "results.json")) as f:
            res = json.load(f)
        report.write_sheet(res, a.dir, os.path.join(a.dir, "sheet.html"))
        print(os.path.join(a.dir, "sheet.html"))
    elif a.cmd == "js":
        from lbench import jsbench
        jsbench.run_js(a)
    return 0


if __name__ == "__main__":
    sys.exit(main())
