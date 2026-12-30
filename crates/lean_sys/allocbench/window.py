#!/usr/bin/env python3
"""Allocator settings compared in the real browser.

    window.py [--runs N] [--snapshots DIR] SETTINGS PAGE... -- PATH/TO/leanium-driver

SETTINGS is a comma-separated list of names from CONFIGS, PAGE the name of a
snapshot (see tools/bench). Opens an empty tab, then the page in a second one,
closes it, and does that twice more. Prints medians: footprint with the page,
its peak, what is left after closing it once and three times (over the empty
tab), time to load, CPU time of the whole run. Pages come from 127.0.0.1.
"""
import argparse
import json
import os
import statistics
import subprocess
import sys
import tempfile
import threading
from http.server import ThreadingHTTPServer

sys.dont_write_bytecode = True
ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../..")
sys.path.insert(0, os.path.join(ROOT, "tools/bench"))
from lbench import site  # noqa: E402

LEAN = "MallocSpaceEfficient"
CONFIGS = {
    "system": {LEAN: "0"},
    "lean": {LEAN: "1"},
    "no-large-cache": {LEAN: "0", "MallocLargeCache": "0"},
    "lean+no-large-cache": {LEAN: "1", "MallocLargeCache": "0"},
    "lean+one-front": {LEAN: "1", "MallocXzoneAllocationFronts": "1"},
    # For a binary whose global allocator is lean_sys::MiMalloc.
    "purge-at-once": {LEAN: "1", "MIMALLOC_PURGE_DELAY": "0"},
}


def run(binary, env, url):
    visit = f"new-tab {url}\nwait-loaded\nwait-idle\n"
    script = (
        "open data:text/html,<p>blank\nwait-idle\nwait 500\nmark base\n"
        f"{visit}wait 300\nmark loaded\nclose-tab\nwait 4500\nmark closed\n"
        f"{visit}close-tab\n{visit}close-tab\nwait 4500\nmark closed3\nstats -\nquit\n"
    )
    with tempfile.NamedTemporaryFile("w", suffix=".txt") as f:
        f.write(script)
        f.flush()
        out = subprocess.run([binary, "--offscreen", "--incognito", "--script", f.name],
                             capture_output=True, text=True, env={**os.environ, **env}, check=True).stdout
    stats = json.loads(out[out.index("{"):])
    mark = lambda name: stats["marks"][name]["footprint_mb"]
    return {
        "loaded": mark("loaded"),
        "peak": stats["marks"]["loaded"]["peak_footprint_mb"],
        "closed": mark("closed") - mark("base"),
        "closed3": mark("closed3") - mark("base"),
        "load_ms": stats["wait_loaded_ms"]["median"],
        "cpu_ms": stats["cpu_ms"],
    }


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--runs", type=int, default=5)
    p.add_argument("--snapshots", default="/Volumes/Predator/Caches/leanium-refs/snapshots")
    p.add_argument("settings")
    p.add_argument("pages", nargs="+")
    argv = sys.argv[1:]
    if "--" not in argv:
        p.error("the path to leanium-driver comes after --")
    cut = argv.index("--")
    args, binary = p.parse_args(argv[:cut]), argv[cut + 1]
    settings = args.settings.split(",")
    for page in args.pages:
        table, _ = site.load_table(os.path.join(args.snapshots, page))
        server = ThreadingHTTPServer(("127.0.0.1", 0), site.make_handler(table))
        threading.Thread(target=server.serve_forever, daemon=True).start()
        url = f"http://127.0.0.1:{server.server_port}/"
        # In turn, so that all see the same state of the machine.
        rounds = [{s: run(binary, CONFIGS[s], url) for s in settings} for _ in range(args.runs)]
        for s in settings:
            medians = {k: statistics.median(r[s][k] for r in rounds) for k in rounds[0][s]}
            print(f"{page:14} {s:20}", "  ".join(f"{k} {v:6.1f}" for k, v in medians.items()), flush=True)
        server.shutdown()


if __name__ == "__main__":
    main()
