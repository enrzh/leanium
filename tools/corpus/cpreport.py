"""report.md and report.html for the corpus tool."""
import html
import os

CLASS_ORDER = ["crash", "blank", "layout-broken", "style-differs", "close", "close-needs-js", "ref-failed", "snapshot-failed"]
CRASH_ORDER = {"panic": 0, "signal": 1, "hang": 2, "no-output": 3, "error-exit": 4}
COLORS = {"close-needs-js": "#7cb342", "crash": "#b00020", "blank": "#d84315", "layout-broken": "#ef6c00", "style-differs": "#f9a825",
          "close": "#2e7d32", "ref-failed": "#757575", "snapshot-failed": "#757575"}


def _prim(p):
    return p["score"]["primary"]


def bucket(p):
    """Class used in counts and sorting. A page whose static render matches Chrome with
    scripts off is only `close` if it is also a static page: pages that need JS (Chrome
    JS-off differs from JS-on) or are client-rendered apps match an empty/partial reference,
    so they get their own bucket and are not counted as good rendering."""
    pr = _prim(p)
    cls = pr.get("cls", "ref-failed")
    jsd = p["score"].get("js_dependence") or {}
    if cls == "close" and (jsd.get("needs_js") or p["category"] == "client-rendered"):
        return "close-needs-js"
    return cls


def sort_key(p):
    pr = _prim(p)
    cls = bucket(p)
    k = CLASS_ORDER.index(cls) if cls in CLASS_ORDER else 99
    sim = pr.get("similarity")
    if cls == "crash":
        return (k, CRASH_ORDER.get(pr.get("crash_kind"), 9), p["name"])
    return (k, sim if sim is not None else 2.0, p["name"])


def _lean(p):
    mode = p["score"].get("primary_mode")
    return (p["leanium"].get(mode) or {}) if mode else {}


def _chrome_mb(p):
    for k in ("on", "off"):
        c = p["chrome"].get(k)
        if c and c.get("footprint_mb") is not None:
            return c["footprint_mb"]
    return None


def row(p):
    pr = _prim(p)
    lv = _lean(p).get("viewport") or {}
    jsd = p["score"].get("js_dependence") or {}
    notes = []
    if pr.get("note"):
        notes.append(pr["note"])
    if jsd.get("needs_js"):
        notes.append("needs JS (Chrome JS-off differs from JS-on)")
    if p.get("note"):
        notes.append(p["note"])
    tw = p["top_warning"]
    return {
        "name": p["name"], "category": p["category"], "cls": bucket(p),
        "sim_on": (p["score"].get("vs_js_on") or {}).get("similarity"),
        "crash_kind": pr.get("crash_kind"),
        "sim": pr.get("similarity"), "structure": pr.get("structure"), "hr": pr.get("height_ratio"),
        "grid": pr.get("grid_diff"),
        "lmb": lv.get("footprint_mb"), "cmb": _chrome_mb(p), "lms": lv.get("wall_ms_min", lv.get("wall_ms")),
        "warn": ("%s (x%d)" % (tw["text"], tw["count"])) if tw["text"] else "",
        "notes": "; ".join(notes), "thumb": p["score"].get("thumb"), "url": p["url"],
        "needs_js": bool(jsd.get("needs_js")),
    }


def _f(v, nd=2, suffix=""):
    return "" if v is None else "%.*f%s" % (nd, v, suffix)


def crash_details(pages):
    out = []
    for p in pages:
        for mode, l in p["leanium"].items():
            for which in ("viewport", "full"):
                r = l.get(which) or {}
                if r.get("crash_kind"):
                    out.append({"name": p["name"], "mode": mode, "run": which, "kind": r["crash_kind"], "rc": r.get("rc"),
                                "tail": r.get("stderr_tail", ""), "url": p["url"], "extra": l.get("extra", [])})
    out.sort(key=lambda d: (CRASH_ORDER.get(d["kind"], 9), d["name"]))
    return out


def write_all(results, outdir):
    pages = sorted(results["pages"], key=sort_key)
    meta = results["meta"]
    rows = [row(p) for p in pages]
    counts = {}
    for r in rows:
        counts[r["cls"]] = counts.get(r["cls"], 0) + 1
    crashes = crash_details(pages)
    L = []
    a = L.append
    a("# Leanium rendering corpus report\n")
    a("Generated %s. %d pages. Viewport %dx%d, full page analysed to the top %d rows. Chrome: `%s`. Hang limit %ss.\n" % (
        meta["date"], len(rows), meta["viewport"][0], meta["viewport"][1], meta["full_cap_rows"],
        meta.get("chrome_version"), meta["timeout_s"]))
    a("> Engine state (detected): %s Leanium modes run: %s. Chrome references: %s (the primary comparison is "
      "Leanium without scripts against Chrome with JS off).\n" % (
          meta["leanium_caps"]["statement"], ", ".join(meta["leanium_modes"]), ", ".join(meta["chrome_keys"])))
    a("Classes: " + ", ".join("%s %d" % (c, counts[c]) for c in CLASS_ORDER if c in counts) + ".\n")
    a("Similarity is a heuristic for sorting, not a verdict (see README: limits of the metrics).\n")
    a("## Engine crashes and hangs (most important)\n")
    if not crashes:
        a("None: every invocation exited 0 and wrote a PNG.\n")
    else:
        a("| Page | Kind | Run | Exit | Last stderr lines |")
        a("|---|---|---|---|---|")
        for c in crashes:
            tail = c["tail"].replace("|", "\\|").replace("\n", "<br>")[-400:]
            a("| %s | **%s** | %s%s | %s | %s |" % (c["name"], c["kind"], c["run"],
                                                  (" " + " ".join(c["extra"])) if c["extra"] else "", c["rc"], tail))
        a("\nReproduce: `leanium --headless --screenshot out.png --width 1280 --height 720 [--full-page] <snapshot url>` "
          "(serve the snapshot with `bench.py serve tools/corpus/snapshots/<page>`).\n")
    a("## Pages, worst first\n")
    a("| Page | Category | Class | Similarity | vs Chrome JS-on | Structure | Height L/C | Leanium peak MB | Chrome total MB | Leanium ms (min) | Top warning | Notes |")
    a("|---|---|---|---|---|---|---|---|---|---|---|---|")
    for r in rows:
        cls = r["cls"] + (" (%s)" % r["crash_kind"] if r["crash_kind"] else "")
        a("| %s | %s | **%s** | %s | %s | %s | %s | %s | %s | %s | %s | %s |" % (
            r["name"], r["category"], cls, _f(r["sim"]), _f(r["sim_on"]), _f(r["structure"]), _f(r["hr"]), _f(r["lmb"], 1), _f(r["cmb"], 0),
            _f(r["lms"], 0), r["warn"].replace("|", "\\|"), r["notes"].replace("|", "\\|")))
    a("\nSimilarity is against Chrome with JS off; `vs Chrome JS-on` scores the same Leanium render against Chrome with "
      "scripts on. `close-needs-js` = matches the JS-off reference but the page needs scripts (or is a client-rendered app), "
      "so it does not count as good rendering.\n")
    a("Leanium ms: minimum of the viewport runs (fresh process each, includes fetch from the local snapshot server and PNG "
      "encode); the machine is shared and load varies, so treat as order of magnitude. Leanium peak MB: lifetime peak physical footprint from `/usr/bin/time -l`. Chrome total MB: "
      "de-duplicated footprint of all Chrome processes sampled once after load (JS-on session when present).\n")
    a("## Snapshot and reference problems\n")
    bad = [p for p in pages if _prim(p).get("cls") in ("snapshot-failed", "ref-failed")]
    if not bad:
        a("None.\n")
    for p in bad:
        a("- %s: %s %s" % (p["name"], _prim(p).get("cls"), _prim(p).get("note", "")))
    with open(os.path.join(outdir, "report.md"), "w") as f:
        f.write("\n".join(L) + "\n")
    write_html(rows, crashes, meta, counts, outdir)


def write_html(rows, crashes, meta, counts, outdir):
    h = html.escape
    parts = ["<!doctype html><meta charset=utf-8><title>Leanium corpus</title>"
             "<style>body{font:14px -apple-system,sans-serif;margin:14px;color:#222}"
             "table{border-collapse:collapse}td,th{border:1px solid #ccc;padding:4px 6px;vertical-align:top;text-align:left}"
             ".b{color:#fff;padding:1px 6px;border-radius:3px;font-weight:600}"
             "img.t{max-width:900px;border:1px solid #888;display:block}pre{white-space:pre-wrap;margin:0;font-size:12px}"
             ".m{font-size:12px;color:#555}</style>",
             "<h1>Leanium rendering corpus</h1><p>%s &middot; %s &middot; left: Leanium, right: Chrome (JS off)%s. "
             "Top 1200 px of the full page at half scale. Sorted worst first.</p>" % (
                 h(meta["date"]), h(", ".join("%s %d" % (c, counts[c]) for c in CLASS_ORDER if c in counts)),
                 ", third panel: Chrome JS on (page needs JS)")]
    if crashes:
        parts.append("<h2>Engine crashes and hangs</h2><table><tr><th>page<th>kind<th>run<th>exit<th>stderr</tr>")
        for c in crashes:
            parts.append("<tr><td>%s<td><b>%s</b><td>%s<td>%s<td><pre>%s</pre></tr>" % (
                h(c["name"]), h(c["kind"]), h(c["run"]), h(str(c["rc"])), h(c["tail"][-500:])))
        parts.append("</table>")
    parts.append("<h2>Pages</h2><table><tr><th>page<th>result<th>side by side</tr>")
    for r in rows:
        cls = r["cls"]
        img = ("<a href='shots/%s.leanium-nojs.full.png'><img class=t src='%s'></a>" % (h(r["name"]), h(r["thumb"]))
               if r["thumb"] else "<span class=m>no image</span>")
        parts.append(
            "<tr><td><b>%s</b><br><span class=m>%s</span><br><a href='%s'>source</a></td>"
            "<td><span class=b style='background:%s'>%s%s</span><br>similarity %s<br>structure %s<br>height L/C %s<br>"
            "grid diff %s<br>Leanium %s MB, %s ms<br>Chrome %s MB<br><span class=m>%s</span><br><span class=m>%s</span></td>"
            "<td>%s</td></tr>" % (
                h(r["name"]), h(r["category"]), h(r["url"]), COLORS.get(cls, "#555"), h(str(cls)),
                h(" (%s)" % r["crash_kind"]) if r["crash_kind"] else "", _f(r["sim"]), _f(r["structure"]), _f(r["hr"]),
                _f(r["grid"], 3), _f(r["lmb"], 1), _f(r["lms"], 0), _f(r["cmb"], 0), h(r["warn"]), h(r["notes"]), img))
    parts.append("</table>")
    with open(os.path.join(outdir, "report.html"), "w") as f:
        f.write("".join(parts))
