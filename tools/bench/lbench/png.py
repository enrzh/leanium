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


def _unfilter(raw, width, height, bpp, stride):
    rows = []
    prev = bytearray(stride)
    pos = 0
    for _ in range(height):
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


def decode(path):
    """Decode to (width, height, rows) where rows are bytearrays of RGB triples."""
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
    rows = _unfilter(raw, w, h, bpp, stride)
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
