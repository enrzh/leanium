"""results.md and the side-by-side HTML sheet."""
import html
import math
import os
import time

from .measure import summ

SCALING_LIMIT = 2.3


def _fmt(s, nd=1, unit=""):
    if not s:
        return "n/a"
    return "%.*f%s [%.*f-%.*f]" % (nd, s["median"], unit, nd, s["min"], nd, s["max"])


def _med(d, path):
    for k in path:
        if d is None:
            return None
        d = d.get(k) if isinstance(d, dict) else None
    return d["median"] if isinstance(d, dict) and "median" in d else d


def _min(d, path):
    """Minimum over the runs (the standard estimator for timings under noise)."""
    for k in path:
        if d is None:
            return None
        d = d.get(k) if isinstance(d, dict) else None
    return d["min"] if isinstance(d, dict) and "min" in d else d


def evaluate(results):
    """Compute the M1 verdicts from aggregated results."""
    out = {}
    pages = results["pages"]
    mem_limits = {"example": 40, "hackernews": 40, "wikipedia": 120}
    ratios = {"example": 1.0, "hackernews": 1.0, "wikipedia": 1.5, "wikipedia-js": 1.5}
    for name, lim in mem_limits.items():
        p = pages.get(name)
        v = _med(p, ("leanium", "summary", "footprint_mb")) if p else None
        out["mem_" + name] = {"limit_mb": lim, "value": v,
                              "verdict": "n/a" if v is None else ("PASS" if v < lim else "FAIL")}
    for name, ratio in ratios.items():
        p = pages.get(name)
        if not p:
            out["load_" + name] = {"verdict": "n/a"}
            continue
        l_wall = _med(p, ("leanium", "summary", "wall_ms"))
        l_set = _med(p, ("leanium", "summary", "pixels_ms"))
        # B compares pictures taken at the same point: right after `load`
        l_pix = _med(p, ("leanium_load", "summary", "pixels_ms")) or l_set
        c_one = _med(p, ("chrome", "summary", "oneshot_wall_ms"))
        c_cdp = _med(p, ("chrome", "summary", "nav_to_pixels_ms"))

        def ver(a, b):
            if a is None or b is None:
                return None, "n/a"
            r = a / b
            return r, ("PASS" if r <= ratio else "FAIL")
        ra, va = ver(l_wall, c_one)
        rb, vb = ver(l_pix, c_cdp)
        rs, _ = ver(l_set, c_cdp)
        out["load_" + name] = {"allowed_ratio": ratio, "A_ratio": ra, "A_verdict": va,
                               "B_ratio": rb, "B_verdict": vb, "B_settled_ratio": rs, "verdict": va}
    for gen, g in results.get("scaling", {}).items():
        out["scaling_" + gen] = g
    return out


def scaling_tables(results):
    """Per generator: list of (size, median engine_ms, ratio to previous size)."""
    gens = {}
    for name, p in results["pages"].items():
        if p.get("kind") != "scaling":
            continue
        gens.setdefault(p["generator"], []).append((p["size"], name))
    out = {}
    for gen, lst in gens.items():
        lst.sort()
        rows, worst = [], 0.0
        prev = None
        for size, name in lst:
            p = results["pages"][name]
            eng = _min(p, ("leanium", "summary", "engine_ms"))   # minimum of N runs, not the median
            wall = _med(p, ("leanium", "summary", "wall_ms"))
            r = None
            if prev is not None and prev[1] and eng is not None and prev[1] > 0:
                # normalised to "per doubling" so uneven size steps stay comparable
                r = (eng / prev[1]) ** (math.log(2) / math.log(float(size) / prev[0]))
                worst = max(worst, r)
            nodes = None
            runs = p["leanium"]["runs"]
            if runs and runs[0].get("counts"):
                nodes = runs[0]["counts"].get("nodes")
            rows.append({"size": size, "nodes": nodes, "engine_ms": eng, "wall_ms": wall, "ratio": r,
                         "chrome_nav_to_load_ms": _med(p, ("chrome", "summary", "nav_to_load_ms"))})
            prev = (size, eng)
        verdict = "n/a" if not worst else ("PASS" if worst < SCALING_LIMIT else "FAIL")
        notes = []
        for a_, b_ in zip(rows, rows[1:]):
            if a_["nodes"] and b_["nodes"]:
                f = b_["nodes"] / float(a_["nodes"])
                if not 1.8 <= f <= 2.2:
                    notes.append("node count grew %.2fx between %d and %d, not 2x" % (f, a_["size"], b_["size"]))
                    verdict = "INVALID"
            if b_["ratio"] is not None and b_["ratio"] < 1.0:
                notes.append("time fell from size %d to %d (noise)" % (a_["size"], b_["size"]))
        busy = [n for n, q in results["pages"].items() if q.get("generator") == gen and
                q.get("loadavg_end") and q["loadavg_end"][0] > 0.5 * (results["meta"].get("cpus") or 1)]
        if busy:
            notes.append("machine was busy while measuring %d of %d sizes" % (len(busy), len(rows)))
        if notes and verdict in ("PASS", "FAIL"):
            verdict += " (unreliable)"
        out[gen] = {"rows": rows, "worst_ratio": worst if worst else None, "verdict": verdict, "notes": notes}
    return out


def _variants(results):
    """(name, page, leanium key, chrome key, label suffix) rows: the primary pair
    plus Leanium --no-js and Chrome JS-off rows when those were measured."""
    for name, p in results["pages"].items():
        yield name, p, "leanium", "chrome", ""
        if "chrome_nojs" in p:
            yield name, p, "leanium", "chrome_nojs", " (Chrome JS off)"
        if "leanium_load" in p:
            yield name, p, "leanium_load", "chrome", " (Leanium at load, B)"
        if "leanium_nojs" in p:
            yield name, p, "leanium_nojs", "chrome_nojs" if "chrome_nojs" in p else "chrome", " (Leanium --no-js)"


def write_md(results, path):
    m = results["meta"]
    L = []
    a = L.append
    a("# Leanium benchmark results\n")
    a("Generated %s. Mode: **%s**, runs: %d (+1 discarded warm-up per page and browser), Chrome JS: %s, Chrome: `%s`.\n" % (
        m["date"], m["mode"], m["runs"], m["chrome_js"], m.get("chrome_version", "?")))
    cap = m.get("leanium_caps") or {}
    a("> **Engine state (detected from the binary at run time):** %s\n" % cap.get("statement", "capabilities not probed"))
    if not cap.get("js"):
        a("> Chrome executes the page's scripts (Chrome JS: `%s`; `off` or `both` removes the advantage), Leanium runs none, "
          "so JS-driven pages differ by construction. Screenshot flags are a coarse smoke test; the M1 rendering "
          "criterion is always a human review.\n" % m.get("chrome_js"))
    else:
        a("> Leanium script mode: `%s`, Chrome JS: `%s`. Screenshot flags are a coarse smoke test; the M1 rendering "
          "criterion is always a human review.\n" % (m.get("leanium_js_mode"), m.get("chrome_js")))
    if m.get("wait_idle"):
        a("> `--wait-idle %.2f`: each measured page waited for the 1-minute load average to drop below the threshold.\n" % m["wait_idle"])
    ev = results["m1"]
    a("## M1 exit criteria\n")
    a("| Criterion | Value | Limit | Verdict |")
    a("|---|---|---|---|")
    a("| Renders recognisably like Chrome | see screenshot flags below | human review | **HUMAN REVIEW** (never auto-pass) |")
    for name in ("example", "hackernews", "wikipedia"):
        e = ev.get("mem_" + name)
        if e:
            v = "n/a" if e["value"] is None else "%.1f MB" % e["value"]
            a("| Peak footprint, %s | %s | < %d MB | **%s** |" % (name, v, e["limit_mb"], e["verdict"]))
    for name in ("example", "hackernews", "wikipedia", "wikipedia-js"):
        e = ev.get("load_" + name)
        if e and e.get("allowed_ratio"):
            fa = "n/a" if e["A_ratio"] is None else "%.2fx" % e["A_ratio"]
            fb = "n/a" if e["B_ratio"] is None else "%.2fx" % e["B_ratio"]
            if e.get("B_settled_ratio") is not None and m.get("pairing_b_at_load"):
                fb += " (settled: %.2fx)" % e["B_settled_ratio"]
            a("| Load-to-pixels, %s (A: Leanium wall / Chrome one-shot wall) | %s | <= %.1fx | **%s** |" % (
                name, fa, e["allowed_ratio"], e["A_verdict"]))
            a("| &nbsp;&nbsp;same, stricter pairing B (Leanium wall-minus-encode, picture at load / Chrome CDP navigate-to-screenshot) | %s | <= %.1fx | %s (informational) |" % (
                fb, e["allowed_ratio"], e["B_verdict"]))
    for gen, g in results["scaling"].items():
        w = "n/a" if g["worst_ratio"] is None else "%.2f" % g["worst_ratio"]
        a("| Linear scaling, %s (worst time ratio per doubling of parse+style+layout) | %s | < %.1f | **%s** |" % (
            gen, w, SCALING_LIMIT, g["verdict"]))
    a("\nM1 verdict uses pairing **A**: both sides are a fresh process from start to PNG on disk. "
      "Pairing B is stricter for Leanium (Chrome's browser start-up is excluded, Leanium's is included). Definitions are in README.md.\n")

    a("## Memory (macOS physical footprint, MB, median [min-max])\n")
    a("| Page | Leanium peak footprint | Leanium max RSS (time -l / --stats) | Chrome total (peak sample) | Chrome total (settled) | Chrome processes | Chrome renderer(s) sum | Chrome largest renderer |")
    a("|---|---|---|---|---|---|---|---|")
    for name, p, lk, ck, sfx in _variants(results):
        L_, C_ = p[lk]["summary"], p[ck]["summary"]
        name = name + sfx
        a("| %s | %s | %s / %s | %s | %s | %s | %s | %s |" % (
            name, _fmt(L_.get("footprint_mb")), _fmt(L_.get("rss_time_mb")), _fmt(L_.get("stats_peak_rss_mb")),
            _fmt(C_.get("mem_total_mb")), _fmt(C_.get("mem_settled_mb")),
            _fmt(C_.get("n_procs"), 0), _fmt(C_.get("renderer_mb")), _fmt(C_.get("largest_renderer_mb"))))
    a("\n## Time (ms, median [min-max])\n")
    a("| Page | Leanium wall (A) | Leanium minus encode | Leanium parse+style+layout | Chrome one-shot wall (A) | Chrome CDP navigate->load | Chrome CDP navigate->screenshot (B) | Chrome launch->DevTools ready |")
    a("|---|---|---|---|---|---|---|---|")
    for name, p, lk, ck, sfx in _variants(results):
        L_, C_ = p[lk]["summary"], p[ck]["summary"]
        name = name + sfx
        a("| %s | %s | %s | %s | %s | %s | %s | %s |" % (
            name, _fmt(L_.get("wall_ms")), _fmt(L_.get("pixels_ms")), _fmt(L_.get("engine_ms"), 2),
            _fmt(C_.get("oneshot_wall_ms")), _fmt(C_.get("nav_to_load_ms")), _fmt(C_.get("nav_to_pixels_ms")),
            _fmt(C_.get("launch_ready_ms"))))
    if results.get("leanium_startup"):
        a("\nLeanium start-up floor (`data:` URL page, wall ms): %s.\n" % _fmt(results["leanium_startup"]))
    a("\n## Scaling (Leanium parse+style+layout ms from --stats, **minimum of %d runs** per size; ratio = per-doubling ratio of minima)\n" % m["runs"])
    for gen, g in results["scaling"].items():
        a("**%s**\n" % gen)
        for n_ in g.get("notes", []):
            a("- note: " + n_)
        a("")
        a("| Size | nodes | engine ms (min) | ratio vs previous size | Leanium wall ms | Chrome navigate->load ms |")
        a("|---|---|---|---|---|---|")
        for r in g["rows"]:
            a("| %d | %s | %s | %s | %s | %s |" % (
                r["size"], r["nodes"], "n/a" if r["engine_ms"] is None else "%.2f" % r["engine_ms"],
                "" if r["ratio"] is None else "%.2f" % r["ratio"],
                "n/a" if r["wall_ms"] is None else "%.1f" % r["wall_ms"],
                "n/a" if r["chrome_nav_to_load_ms"] is None else "%.1f" % r["chrome_nav_to_load_ms"]))
        a("")
    a("## Screenshots (coarse smoke test, not proof of correct rendering)\n")
    a("| Page | flag | grid diff | ink diff | ink Leanium | ink Chrome |")
    a("|---|---|---|---|---|---|")
    for name, p in results["pages"].items():
        c = p.get("compare")
        if c and "flag" in c:
            a("| %s | %s | %.3f | %.3f | %.4f | %.4f |" % (name, c["flag"], c["grid_diff"], c["ink_diff"], c["ink_a"], c["ink_b"]))
        else:
            a("| %s | %s | | | | |" % (name, (c or {}).get("error", "n/a")))
    a("\n## Run integrity\n")
    for w in results.get("warnings", []):
        a("- " + w)
    if not results.get("warnings"):
        a("- no warnings")
    with open(path, "w") as f:
        f.write("\n".join(L) + "\n")


def write_sheet(results, outdir, path):
    rows = []
    for name, p in results["pages"].items():
        c = p.get("compare") or {}
        flag = c.get("flag", c.get("error", "n/a"))
        rows.append("<tr><td colspan=2><b>%s</b> &mdash; %s (grid %s, ink %s)</td></tr>"
                    "<tr><td><div>Leanium</div><img src='shots/%s.leanium.png'></td>"
                    "<td><div>Chrome</div><img src='shots/%s.chrome.png'></td></tr>" % (
                        html.escape(name), html.escape(str(flag)), c.get("grid_diff", ""), c.get("ink_diff", ""),
                        html.escape(name), html.escape(name)))
    doc = ("<!doctype html><meta charset=utf-8><title>Leanium vs Chrome</title>"
           "<style>body{font:14px sans-serif;margin:12px}img{width:620px;border:1px solid #888}"
           "td{vertical-align:top;padding:4px}</style><h1>Leanium vs Chrome screenshots</h1>"
           "<p>Flags are a coarse smoke test; judge by eye. Generated %s.</p><table>%s</table>" % (
               time.strftime("%Y-%m-%d %H:%M"), "".join(rows)))
    with open(path, "w") as f:
        f.write(doc)
