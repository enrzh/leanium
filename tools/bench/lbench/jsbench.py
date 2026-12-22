"""`bench.py js`: pure-JS micro-suite and DOM suite (Chrome only until Leanium has JS)."""
import json
import os
import statistics
import subprocess
import time

from . import chrome as C

HERE = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SUITES = ("micro", "dom")


def summ(vals):
    vals = [v for v in vals if v is not None]
    if not vals:
        return None
    return {"median": statistics.median(vals), "min": min(vals), "max": max(vals), "n": len(vals)}


def leanium_supports_js(leanium):
    """Leanium has no JS yet. Detect it conservatively from --help and --stats keys."""
    try:
        h = subprocess.run([leanium, "--help"], capture_output=True, text=True, timeout=20)
        text = h.stdout + h.stderr
        if "--js" in text or "--eval" in text or "--dump-title" in text:
            return True
        p = subprocess.run([leanium, "--headless", "--screenshot", os.devnull + ".png", "--stats", "data:text/html,<p>x"],
                           capture_output=True, text=True, timeout=30)
        return '"js"' in p.stdout
    except Exception:
        return False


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
    leanium = C.resolve_leanium(args.leanium)
    out = {"date": time.strftime("%Y-%m-%d %H:%M:%S"), "runs": args.runs,
           "leanium_supported": leanium_supports_js(leanium), "suites": {}}
    for suite in SUITES:
        runs = run_suite_chrome(chrome, suite, args.runs)
        names = list(runs[0]["tests"]) if runs and runs[0] else []
        tests = {n: summ([r["tests"][n]["ms"] for r in runs if r]) for n in names}
        out["suites"][suite] = {"chrome_ms": tests,
                                "leanium": "supported" if out["leanium_supported"] else "not supported (no JavaScript yet)"}
    os.makedirs(args.out, exist_ok=True)
    with open(os.path.join(args.out, "js_results.json"), "w") as f:
        json.dump(out, f, indent=1)
    lines = ["# JS suites\n", "Leanium: %s\n" % ("supported" if out["leanium_supported"] else "**not supported** (no JavaScript yet); ratios not computed.")]
    for suite, d in out["suites"].items():
        lines += ["## %s (Chrome, ms, median [min-max])\n" % suite, "| test | Chrome | Leanium |", "|---|---|---|"]
        for n, s in d["chrome_ms"].items():
            lines.append("| %s | %.1f [%.1f-%.1f] | not supported |" % (n, s["median"], s["min"], s["max"]))
        lines.append("")
    with open(os.path.join(args.out, "js_results.md"), "w") as f:
        f.write("\n".join(lines))
    print("\n".join(lines))
