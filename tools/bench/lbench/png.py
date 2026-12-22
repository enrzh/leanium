"""Minimal PNG decoder and a coarse screenshot similarity score.

Supports non-interlaced PNGs, bit depth 8 and 16 (colour types 0, 2, 4, 6) and
palette images of depth 1-8. Everything is converted to RGB bytes (alpha is
composited on white). This is only meant for the harness's own screenshots.
"""
import struct
import zlib
from collections import Counter

SIG = b"\x89PNG\r\n\x1a\n"


class PngError(Exception):
    pass


def read_size(path):
    """Return (width, height) from the IHDR chunk without decoding pixels."""
    with open(path, "rb") as f:
        head = f.read(33)
    if head[:8] != SIG or head[12:16] != b"IHDR":
        raise PngError("not a PNG: %s" % path)
    return struct.unpack(">II", head[16:24])


def _paeth(a, b, c):
    p = a + b - c
    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    return b if pb <= pc else c


def _unfilter(raw, width, height, bpp, stride, max_rows=None):
    rows = []
    prev = bytearray(stride)
    pos = 0
    for _ in range(height if max_rows is None else min(height, max_rows)):
        ft = raw[pos]
        line = bytearray(raw[pos + 1:pos + 1 + stride])
        pos += 1 + stride
        if len(line) != stride:
            raise PngError("truncated image data")
        if ft == 0:
            pass
        elif ft == 1:
            for i in range(bpp, stride):
                line[i] = (line[i] + line[i - bpp]) & 255
        elif ft == 2:
            for i in range(stride):
                line[i] = (line[i] + prev[i]) & 255
        elif ft == 3:
            for i in range(stride):
                left = line[i - bpp] if i >= bpp else 0
                line[i] = (line[i] + ((left + prev[i]) >> 1)) & 255
        elif ft == 4:
            for i in range(stride):
                a = line[i - bpp] if i >= bpp else 0
                c = prev[i - bpp] if i >= bpp else 0
                line[i] = (line[i] + _paeth(a, prev[i], c)) & 255
        else:
            raise PngError("bad filter type %d" % ft)
        rows.append(line)
        prev = line
    return rows


def decode(path, max_rows=None):
    """Decode to (width, height, rows) where rows are bytearrays of RGB triples.

    height is the real image height; with max_rows only the top rows are
    unfiltered and returned (cheap, since unfiltering runs top to bottom)."""
    with open(path, "rb") as f:
        data = f.read()
    if data[:8] != SIG:
        raise PngError("not a PNG: %s" % path)
    pos = 8
    idat = []
    plte = None
    trns = None
    ihdr = None
    while pos + 8 <= len(data):
        ln, typ = struct.unpack(">I4s", data[pos:pos + 8])
        body = data[pos + 8:pos + 8 + ln]
        pos += 12 + ln
        if typ == b"IHDR":
            ihdr = struct.unpack(">IIBBBBB", body)
        elif typ == b"PLTE":
            plte = body
        elif typ == b"tRNS":
            trns = body
        elif typ == b"IDAT":
            idat.append(body)
        elif typ == b"IEND":
            break
    if ihdr is None:
        raise PngError("missing IHDR")
    w, h, depth, ctype, _, _, interlace = ihdr
    if interlace:
        raise PngError("interlaced PNG not supported")
    channels = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}.get(ctype)
    if channels is None:
        raise PngError("bad colour type %d" % ctype)
    bits = depth * channels
    bpp = max(1, bits // 8)
    stride = (w * bits + 7) // 8
    raw = zlib.decompress(b"".join(idat))
    rows = _unfilter(raw, w, h, bpp, stride, max_rows)
    out = []
    for line in rows:
        out.append(_to_rgb(line, w, depth, ctype, plte, trns))
    return w, h, out


def _to_rgb(line, w, depth, ctype, plte, trns):
    if depth == 16:
        line = line[0::2]  # keep high bytes
        depth = 8
    if ctype == 2 and depth == 8:
        return bytearray(line)
    if ctype == 6 and depth == 8:
        out = bytearray(w * 3)
        # composite on white
        for i in range(w):
            a = line[4 * i + 3]
            if a == 255:
                out[3 * i:3 * i + 3] = line[4 * i:4 * i + 3]
            else:
                for k in range(3):
                    out[3 * i + k] = (line[4 * i + k] * a + 255 * (255 - a)) // 255
        return out
    if ctype in (0, 4):
        out = bytearray(w * 3)
        step = 2 if ctype == 4 else 1
        for i in range(w):
            if depth == 8:
                g = line[i * step]
            else:
                per = 8 // depth
                byte = line[i // per]
                shift = 8 - depth * (i % per + 1)
                g = (byte >> shift) & ((1 << depth) - 1)
                g = g * 255 // ((1 << depth) - 1)
            if ctype == 4:
                a = line[i * 2 + 1]
                g = (g * a + 255 * (255 - a)) // 255
            out[3 * i:3 * i + 3] = bytes((g, g, g))
        return out
    if ctype == 3:
        if plte is None:
            raise PngError("palette missing")
        out = bytearray(w * 3)
        per = 8 // depth
        mask = (1 << depth) - 1
        for i in range(w):
            if depth == 8:
                idx = line[i]
            else:
                idx = (line[i // per] >> (8 - depth * (i % per + 1))) & mask
            r, g, b = plte[3 * idx:3 * idx + 3]
            if trns is not None and idx < len(trns) and trns[idx] != 255:
                a = trns[idx]
                r, g, b = [(c * a + 255 * (255 - a)) // 255 for c in (r, g, b)]
            out[3 * i:3 * i + 3] = bytes((r, g, b))
        return out
    raise PngError("unsupported PNG format depth=%d type=%d" % (depth, ctype))


# ---------------------------------------------------------------- scoring

GRID_W, GRID_H = 64, 36      # colour grid
INK_W, INK_H = 16, 9         # ink coverage regions
INK_THRESHOLD = 48           # luminance distance from the background mode


def _features(path, expect_size=None):
    w, h, rows = decode(path)
    if expect_size and (w, h) != tuple(expect_size):
        raise PngError("%s is %dx%d, expected %dx%d" % (path, w, h, expect_size[0], expect_size[1]))
    # colour grid: average colour per cell
    grid = []
    for gy in range(GRID_H):
        y0, y1 = gy * h // GRID_H, max(gy * h // GRID_H + 1, (gy + 1) * h // GRID_H)
        for gx in range(GRID_W):
            x0, x1 = gx * w // GRID_W, max(gx * w // GRID_W + 1, (gx + 1) * w // GRID_W)
            acc = [0, 0, 0]
            n = 0
            for y in range(y0, y1, 2):
                row = rows[y]
                seg = row[3 * x0:3 * x1]
                for k in range(3):
                    acc[k] += sum(seg[k::3])
                n += x1 - x0
            grid.append(tuple(a / (n * 255.0) for a in acc))
    # background = most common sampled colour
    cnt = Counter()
    for y in range(0, h, 3):
        row = rows[y]
        for x in range(0, w, 3):
            cnt[bytes(row[3 * x:3 * x + 3])] += 1
    bg = cnt.most_common(1)[0]
    bgc = bg[0]
    bg_frac = bg[1] / float(sum(cnt.values()))
    bl = (bgc[0] * 299 + bgc[1] * 587 + bgc[2] * 114) // 1000
    ink = [0.0] * (INK_W * INK_H)
    tot = [0] * (INK_W * INK_H)
    for y in range(0, h, 2):
        ry = y * INK_H // h
        row = rows[y]
        for x in range(0, w, 2):
            i = 3 * x
            lum = (row[i] * 299 + row[i + 1] * 587 + row[i + 2] * 114) // 1000
            r = ry * INK_W + x * INK_W // w
            tot[r] += 1
            if abs(lum - bl) > INK_THRESHOLD:
                ink[r] += 1
    ink = [a / t if t else 0.0 for a, t in zip(ink, tot)]
    return {"grid": grid, "ink": ink, "bg_fraction": bg_frac,
            "ink_total": sum(ink) / len(ink)}


def compare(path_a, path_b, expect_size=None):
    """Compare screenshot A (engine under test) against B (reference).

    Returns a dict with grid_diff (0..1, mean abs colour difference of the
    64x36 downscale), ink_diff (mean abs difference of per-region ink
    coverage), the ink totals and a coarse flag: blank / mostly different /
    partly similar / similar.  This is a smoke test, not proof of correctness.
    """
    fa = _features(path_a, expect_size)
    fb = _features(path_b, expect_size)
    gd = sum(abs(a - b) for ca, cb in zip(fa["grid"], fb["grid"]) for a, b in zip(ca, cb))
    gd /= (len(fa["grid"]) * 3.0)
    idiff = sum(abs(a - b) for a, b in zip(fa["ink"], fb["ink"])) / len(fa["ink"])
    flag = classify(gd, idiff, fa, fb)
    return {"grid_diff": round(gd, 4), "ink_diff": round(idiff, 4),
            "ink_a": round(fa["ink_total"], 4), "ink_b": round(fb["ink_total"], 4),
            "flag": flag}


def classify(gd, idiff, fa, fb):
    def blank(f):
        return f["bg_fraction"] > 0.9995 or f["ink_total"] < 0.0005
    if blank(fa) and not blank(fb):
        return "blank"
    if gd > 0.15 or idiff > 0.08:
        return "mostly different"
    if gd < 0.05 and idiff < 0.03:
        return "similar"
    return "partly similar"


# ------------------------------------------------- structure (triage metric)

PROFILE_ROWS = 3000   # top rows of a full-page shot that are analysed
BIN_Y, BIN_X = 8, 16  # projection bin size in pixels
SMOOTH = 1            # box blur radius in bins (fonts differ; blocks should still match)
DIST = 60             # L1 RGB distance from the background mode that counts as "ink"


def _mode_bg(rows, w, nrows):
    cnt = Counter()
    for y in range(0, nrows, 3):
        row = rows[y]
        for x in range(0, w, 3):
            cnt[bytes(row[3 * x:3 * x + 3])] += 1
    return cnt.most_common(1)[0][0]


def _blur(v, r):
    n = len(v)
    out = []
    for i in range(n):
        lo, hi = max(0, i - r), min(n, i + r + 1)
        out.append(sum(v[lo:hi]) / float(hi - lo))
    return out


def projections(path, max_rows=PROFILE_ROWS):
    """Ink projection profiles of the top max_rows rows.

    Returns dict(width, height, rows, row_profile, col_profile, ink): ink is
    "pixel differs from the most common colour by more than DIST (L1 RGB)";
    row_profile[i] is the ink share of image rows [i*BIN_Y, (i+1)*BIN_Y),
    col_profile[j] the ink share of columns [j*BIN_X, ...) within the analysed rows.
    """
    w, h, rows = decode(path, max_rows)
    n = len(rows)
    if n == 0:
        return {"width": w, "height": h, "rows": 0, "row_profile": [], "col_profile": [], "ink": 0.0}
    bgc = _mode_bg(rows, w, n)
    br, bg_, bb = bgc
    ncols = (w + BIN_X - 1) // BIN_X
    colcnt = [0] * w          # sampled columns (every 2nd pixel)
    rowprof = []
    acc = 0.0
    nacc = 0
    total_ink = 0
    total = 0
    sy = 2
    for y in range(0, n, sy):
        row = rows[y]
        flags = [1 if (abs(r - br) + abs(g - bg_) + abs(b - bb)) > DIST else 0
                 for r, g, b in zip(row[0::6], row[1::6], row[2::6])]
        s_ = sum(flags)
        total_ink += s_
        total += len(flags)
        colcnt = [c + f for c, f in zip(colcnt, flags)] if len(colcnt) == len(flags) else flags[:]
        acc += s_ / float(len(flags))
        nacc += 1
        if (y + sy) % BIN_Y == 0 or y + sy >= n:
            rowprof.append(acc / nacc)
            acc, nacc = 0.0, 0
    nsamp = len(range(0, n, sy))
    colprof = []
    per = BIN_X // 2
    for j in range(0, len(colcnt), per):
        seg = colcnt[j:j + per]
        colprof.append(sum(seg) / float(len(seg) * nsamp))
    return {"width": w, "height": h, "rows": n, "row_profile": rowprof, "col_profile": colprof,
            "ink": total_ink / float(max(1, total))}


def profile_distance(a, b):
    """1 - L1/(sum a + sum b) of two blurred profiles (shorter one is zero padded).
    1.0 = same distribution of ink, 0.0 = nothing in common; two empty profiles = 1.0."""
    n = max(len(a), len(b))
    a = _blur(list(a) + [0.0] * (n - len(a)), SMOOTH)
    b = _blur(list(b) + [0.0] * (n - len(b)), SMOOTH)
    den = sum(a) + sum(b)
    if den < 1e-9:
        return 1.0
    return 1.0 - sum(abs(x - y) for x, y in zip(a, b)) / den


def structure(pa, pb, max_rows=PROFILE_ROWS):
    """Structural comparison of two screenshots (A = engine under test, B = reference).

    Sizes may differ in height; the top max_rows rows are compared and a missing
    part counts as empty.  Returns dict with struct_y, struct_x, structure (their
    mean), ink_a/ink_b, ink_ratio and the image heights."""
    fa = projections(pa, max_rows)
    fb = projections(pb, max_rows)
    sy = profile_distance(fa["row_profile"], fb["row_profile"])
    # column profiles only mean something over the same row range
    sx = profile_distance(fa["col_profile"], fb["col_profile"])
    ia, ib = fa["ink"], fb["ink"]
    return {"struct_y": round(sy, 4), "struct_x": round(sx, 4), "structure": round((sy + sx) / 2.0, 4),
            "ink_a": round(ia, 4), "ink_b": round(ib, 4),
            "ink_ratio": round(ia / ib, 3) if ib > 1e-6 else None,
            "height_a": fa["height"], "height_b": fb["height"], "rows": max(fa["rows"], fb["rows"])}


# ------------------------------------------------------- side-by-side thumbs

def encode_rgb(path, w, rows):
    """Write 8-bit RGB rows (bytes-like, 3*w each) as a PNG (filter 0)."""
    def chunk(typ, body):
        c = struct.pack(">I", len(body)) + typ + body
        return c + struct.pack(">I", zlib.crc32(typ + body) & 0xffffffff)
    raw = b"".join(b"\x00" + bytes(r) for r in rows)
    with open(path, "wb") as f:
        f.write(SIG + chunk(b"IHDR", struct.pack(">IIBBBBB", w, len(rows), 8, 2, 0, 0, 0))
                + chunk(b"IDAT", zlib.compress(raw, 6)) + chunk(b"IEND", b""))


def _half(rows, w):
    """Box-filter a decoded image down by 2 in both directions."""
    out = []
    for y in range(0, len(rows) - 1, 2):
        r0, r1 = rows[y], rows[y + 1]
        chans = []
        for c in range(3):
            a, b = r0[c::3], r1[c::3]
            chans.append([(p + q + r + s) >> 2 for p, q, r, s in zip(a[0::2], a[1::2], b[0::2], b[1::2])])
        row = bytearray(len(chans[0]) * 3)
        for c in range(3):
            row[c::3] = bytes(chans[c])
        out.append(row)
    return w // 2, out


def montage(paths, out_path, max_src_rows=1200, gap=8):
    """Side-by-side half-scale thumbnail of the top max_src_rows rows of each PNG
    (missing/unreadable images become grey panels). Returns the output size."""
    panels = []
    for p in paths:
        try:
            w, h, rows = decode(p, max_src_rows)
            hw, hrows = _half(rows, w)
            panels.append((hw, hrows))
        except Exception:
            panels.append((640, []))
    height = max([len(r) for _, r in panels] + [1])
    total_w = sum(w for w, _ in panels) + gap * (len(panels) - 1)
    out = []
    for y in range(height):
        row = bytearray()
        for i, (w, r) in enumerate(panels):
            if i:
                row += bytes((200, 60, 60)) * gap
            row += r[y] if y < len(r) else bytes((235, 235, 235)) * w
        out.append(row)
    encode_rgb(out_path, total_w, out)
    return total_w, height
