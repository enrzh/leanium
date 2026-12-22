"""Measuring Leanium and Chrome on one URL."""
import json
import os
import re
import statistics
import subprocess
import time

from . import chrome as C
from . import png

MB = 1024.0 * 1024.0
W, H = 1280, 720


def summ(vals):
    vals = [v for v in vals if v is not None]
    if not vals:
        return None
    return {"median": statistics.median(vals), "min": min(vals), "max": max(vals), "n": len(vals)}


def leanium_cmd(leanium, url, out_png, extra=()):
    return [leanium, "--headless", "--screenshot", out_png, "--width", str(W), "--height", str(H),
            "--stats"] + list(extra) + [url]


def leanium_timed(leanium, url, out_png, timeout=180, extra=()):
    """Wall clock around the whole process (spawn to exit, PNG written)."""
    t0 = time.perf_counter()
    try:
        p = subprocess.run(leanium_cmd(leanium, url, out_png, extra), capture_output=True, text=True, timeout=timeout)
    except subprocess.TimeoutExpired:
        return {"ok": False, "error": "timeout"}
    wall = (time.perf_counter() - t0) * 1000.0
    res = {"ok": p.returncode == 0, "wall_ms": wall, "returncode": p.returncode}
    if p.returncode != 0:
        res["error"] = (p.stderr or "")[-300:]
        return res
    try:
        st = json.loads(p.stdout.strip().splitlines()[-1])
    except Exception as e:
        res.update(ok=False, error="bad --stats JSON: %s" % e)
        return res
    t = st.get("time_ms", {})
    enc = t.get("encode", 0.0)
    res.update(encode_ms=enc, pixels_ms=wall - enc, stats_total_ms=t.get("total"),
               engine_ms=sum(t.get(k, 0.0) for k in ("parse", "style", "layout")),
               stage_ms=t, counts=st.get("counts", {}), stats_rss_mb=st.get("memory_bytes", {}).get("rss", 0) / MB,
               stats_peak_rss_mb=st.get("memory_bytes", {}).get("peak_rss", 0) / MB,
               png_ok=os.path.exists(out_png), http_status=st.get("http_status"),
               bytes_downloaded=st.get("bytes_downloaded"),
               network=st.get("network"))
    return res


def leanium_memory(leanium, url, out_png, timeout=180, extra=()):
    """`/usr/bin/time -l` reports lifetime peak physical footprint and max RSS."""
    p = subprocess.run(["/usr/bin/time", "-l"] + leanium_cmd(leanium, url, out_png, extra),
                       capture_output=True, text=True, timeout=timeout)
    fp = re.search(r"(\d+)\s+peak memory footprint", p.stderr)
    rss = re.search(r"(\d+)\s+maximum resident set size", p.stderr)
    if p.returncode != 0 or not fp or not rss:
        return {"ok": False, "error": "time -l failed: rc=%s %s" % (p.returncode, p.stderr[-200:])}
    return {"ok": True, "footprint_mb": int(fp.group(1)) / MB, "rss_time_mb": int(rss.group(1)) / MB}


def leanium_run(leanium, url, out_png, extra=(), server=None):
    before = server.stats() if server else None
    r = leanium_timed(leanium, url, out_png, extra=extra)
    if not r.get("ok"):
        return r
    if server:
        r["elsewhere_bytes"] = server.elsewhere(before, r)
    m = leanium_memory(leanium, url, os.path.join(os.path.dirname(out_png), ".mem.png"), extra=extra)
    r["memory_ok"] = m.get("ok", False)
    if m.get("ok"):
        r["footprint_mb"] = m["footprint_mb"]
        r["rss_time_mb"] = m["rss_time_mb"]
        # Cross-check: same metric (RSS) from two independent sources.
        a, b = r["stats_peak_rss_mb"], r["rss_time_mb"]
        r["rss_crosscheck_diff"] = abs(a - b) / max(a, b, 1e-9)
    else:
        r["memory_error"] = m.get("error")
    return r


def chrome_run(chrome, url, shot_png, js=True, hermetic=True, settle=1.5, oneshot=True, oneshot_png=None, watch=False):
    """One CDP session (cold launch, navigate, shoot, measure memory) plus one
    separate `--screenshot` one-shot process."""
    out = {}
    try:
        with C.ChromeSession(chrome, hermetic=hermetic, js=js) as s:
            r = s.navigate_and_shoot(url, shot_png, W, H, settle, watch)
            out.update(r)
            out["ok"] = True
            nt = r.get("nav_timing") or {}
            if (nt.get("w"), nt.get("h")) != (W, H):
                out["viewport_warning"] = "viewport %sx%s" % (nt.get("w"), nt.get("h"))
    except Exception as e:
        out.update(ok=False, error=str(e)[:300])
    if oneshot and js:  # headless --screenshot writes no PNG when scripts are disabled
        p = oneshot_png or shot_png + ".oneshot.png"
        ms = C.oneshot_screenshot(chrome, url, p, hermetic=hermetic, js=js)
        out["oneshot_wall_ms"] = ms if (ms is not None and os.path.exists(p)) else None
        try:
            os.unlink(p)
        except OSError:
            pass
    return out
