"""`bench.py js`: pure-JS micro-suite and DOM suite in Chrome. Leanium is not started here: see README.md."""
import json
import os
import statistics
import time

from . import chrome as C

HERE = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SUITES = ("micro", "dom")


def summ(vals):
    vals = [v for v in vals if v is not None]
    if not vals:
        return None
    return {"median": statistics.median(vals), "min": min(vals), "max": max(vals), "n": len(vals)}


def run_suite_chrome(chrome, suite, runs, hermetic=True):
    url = "file://" + os.path.join(HERE, "js", suite + ".html")
    results = []
    with C.ChromeSession(chrome, hermetic=hermetic) as s:
        c = s.cdp
        for _ in range(runs + 1):  # first run is a discarded warm-up
            c.events.clear()
            c.call("Page.navigate", {"url": url})
            c.wait_event("Page.loadEventFired", 120)
            deadline = time.time() + 120
            res = None
            while time.time() < deadline:
                r = c.call("Runtime.evaluate", {"returnByValue": True, "expression": "window.__benchResult||null"})
                res = r.get("result", {}).get("value")
                if res:
                    break
                time.sleep(0.1)
            results.append(res)
    return results[1:]


def run_js(args):
    chrome = C.resolve_chrome(args.chrome)
    out = {"date": time.strftime("%Y-%m-%d %H:%M:%S"), "runs": args.runs, "suites": {}}
    for suite in SUITES:
        runs = run_suite_chrome(chrome, suite, args.runs)
        names = list(runs[0]["tests"]) if runs and runs[0] else []
        tests = {n: summ([r["tests"][n]["ms"] for r in runs if r]) for n in names}
        out["suites"][suite] = {"chrome_ms": tests}
    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.out, "js_results.json"), "w") as f:
        json.dump(out, f, indent=1)
    lines = ["# JS suites in Chrome\n"]
    for suite, d in out["suites"].items():
        lines += ["## %s (ms, median [min-max])\n" % suite, "| test | Chrome |", "|---|---|"]
        for n, s in d["chrome_ms"].items():
            lines.append("| %s | %.1f [%.1f-%.1f] |" % (n, s["median"], s["min"], s["max"]))
        lines.append("")
    with open(os.path.join(args.out, "js_results.md"), "w") as f:
        f.write("\n".join(lines))
    print("\n".join(lines))
