"""Detect what the Leanium binary can do, from `--help` and `--stats` only."""
import json
import re
import subprocess

_cache = {}


def probe(leanium):
    """Return {"flags": [...], "js": bool, "no_js_flag": bool, "stages": [...], "statement": str}.

    JavaScript counts as supported when `--help` lists a `--no-js` flag (or any
    script/js flag) or `--stats` reports a script/js stage or counter.
    """
    if leanium in _cache:
        return _cache[leanium]
    try:
        h = subprocess.run([leanium, "--help"], capture_output=True, text=True, timeout=20)
        text = (h.stdout or "") + (h.stderr or "")
    except Exception as e:
        text = ""
    flags = sorted(set(re.findall(r"--[a-z][a-z0-9-]*", text)))
    stats = {}
    try:
        p = subprocess.run([leanium, "--headless", "--screenshot", "/dev/null", "--stats",
                            "data:text/html,<p>x</p>"], capture_output=True, text=True, timeout=30)
        stats = json.loads(p.stdout.strip().splitlines()[-1])
    except Exception:
        pass
    stages = sorted((stats.get("time_ms") or {}).keys())
    jskeys = [k for k in list(stages) + list((stats.get("counts") or {}).keys())
              if re.search(r"script|(^|_)js($|_)|v8|eval", k, re.I)]
    no_js_flag = "--no-js" in flags
    js = no_js_flag or any(re.search(r"script|(^|-)js($|-)", f) for f in flags) or bool(jskeys)
    st = ("JavaScript: %s (`--help` %s; `--stats` %s)." % (
        "supported" if js else "not supported",
        "lists --no-js" if no_js_flag else "has no --no-js/script flag",
        ("reports script counters: %s" % ", ".join(jskeys)) if jskeys else "has no script stage"))
    if stages:
        st += " Pipeline stages reported by --stats: %s." % ", ".join(stages)
    res = {"flags": flags, "js": js, "no_js_flag": no_js_flag, "stages": stages, "statement": st}
    _cache[leanium] = res
    return res
