#!/usr/bin/env python3
"""Makes the pages for `tools/lt bench` and `tools/lt corpus`. See README.md. Standard library only."""
import argparse
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)


def main(argv=None):
    ap = argparse.ArgumentParser(prog="bench.py", description=__doc__)
    sub = ap.add_subparsers(dest="cmd", required=True)

    s = sub.add_parser("snapshot", help="save a page and its sub-resources for offline serving")
    s.add_argument("url")
    s.add_argument("dir")

    rc = sub.add_parser("record", help="copy a snapshot and add what its scripts load at run time (needs network)")
    rc.add_argument("snapshot")
    rc.add_argument("dir")
    rc.add_argument("--leanium", help="leanium binary (or env LEANIUM_BENCH_LEANIUM)")

    g = sub.add_parser("gen", help="write a generated page (paragraphs|table|cards)")
    g.add_argument("kind")
    g.add_argument("n", type=int)
    g.add_argument("dir")

    j = sub.add_parser("js", help="JS micro-suite and DOM suite in Chrome (Leanium runs scripts, but not from this command yet)")
    j.add_argument("--runs", type=int, default=5)
    j.add_argument("--out", default=os.path.join(HERE, "out"))
    j.add_argument("--chrome")

    a = ap.parse_args(argv)
    if a.cmd == "js":
        from lbench import jsbench
        jsbench.run_js(a)
        return 0
    from lbench import site
    if a.cmd == "snapshot":
        site.snapshot(a.url, a.dir, print)
    elif a.cmd == "record":
        from lbench import chrome
        site.record(a.snapshot, a.dir, chrome.resolve_leanium(a.leanium), print)
    elif a.cmd == "gen":
        site.generate(a.kind, a.n, a.dir)
    return 0


if __name__ == "__main__":
    sys.exit(main())
