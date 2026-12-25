#!/usr/bin/env python3
"""Generate the VeyraSub application icon set (no third-party dependencies).

Outputs, written next to this script:
  app.svg                              vector master (512 x 512 viewBox)
  app-{16,24,32,48,64,128,256,512}.png transparent RGBA bitmaps
  app.ico                              multi-size icon: 16..128 as 32-bit DIB
                                       with AND mask, 256 as PNG (Vista+)

The rasteriser below draws the very same geometry and gradients that app.svg
describes, using signed-distance-coverage anti-aliasing plus sub-pixel
supersampling for the tiny sizes.  It uses only the Python standard library so
it can be re-run with the bundled runtime:

    runtime\\python.exe assets\\icons\\generate.py

Palette is derived from src/gui/theme.rs (AMBER #FFC15A, AMBER_GRAD_TOP
#FFD27D, AMBER_GRAD_BOTTOM #FFB84D, AMBER_TEXT #FFE3B0, BG_TOP #080B12,
BG_BOTTOM #0D121C).  Keep this file, app.svg and the generated bitmaps in sync.
"""

import math
import os
import struct
import zlib

ROOT = os.path.dirname(os.path.abspath(__file__))
CANVAS = 512.0

# --- design tokens: (offset, #RRGGBB, alpha) --------------------------------

BG_STOPS = [
    (0.00, "#1C2C47", 1.0),
    (0.50, "#101B2E", 1.0),
    (1.00, "#080D17", 1.0),
]
GLOW_STOPS = [
    (0.00, "#FFC15A", 0.16),
    (0.55, "#FFB84D", 0.06),
    (1.00, "#FFB84D", 0.0),
]
EDGE_STOPS = [
    (0.00, "#FFFFFF", 0.20),
    (0.45, "#B7C8E6", 0.07),
    (1.00, "#FFFFFF", 0.035),
]
V_STOPS = [
    (0.00, "#FFE0A6", 1.0),
    (0.42, "#FFC15A", 1.0),
    (1.00, "#F0B04A", 1.0),
]
LINE1_STOPS = [
    (0.00, "#FFE0A6", 1.0),
    (0.50, "#FFC15A", 1.0),
    (1.00, "#F1AE45", 1.0),
]
LINE2_COLOR = "#D4A862"

# --- geometry (canvas units, 512 x 512) -------------------------------------

# (cx, cy, half_width, half_height, corner_radius)
BASE = (256.0, 256.0, 240.0, 240.0, 112.0)  # rect 16,16 480x480 r112
GLOW_CENTER = (256.0, 200.0)
GLOW_RADIUS = 200.0
# Border: rect 19,19 474x474 rx109 stroke 2.6 -> outer / inner bands
EDGE_OUTER = (256.0, 256.0, 238.3, 238.3, 110.3)
EDGE_INNER = (256.0, 256.0, 235.7, 235.7, 107.7)
EDGE_Y0, EDGE_Y1 = 17.7, 494.3
BG_Y0, BG_Y1 = 16.0, 496.0

# Bold V: top-left outer, top-left inner, inner apex, top-right inner,
# top-right outer, bottom-right, bottom-left.
V_POINTS = [
    (112.0, 64.0),
    (212.0, 64.0),
    (256.0, 248.0),
    (300.0, 64.0),
    (400.0, 64.0),
    (310.0, 312.0),
    (202.0, 312.0),
]
V_Y0, V_Y1 = 64.0, 312.0
V_PATH = "M112 64 H212 L256 248 L300 64 H400 L310 312 H202 Z"

# Subtitle bars: (x, y, width, height, radius) -> (cx, cy, hw, hh, r).
# They sit on 32-unit boundaries so 16/32/64/128/256 px renderings land on
# whole pixels: row 11 = first line, row 12 = gap, row 13 = second line at 16px.
LINE1_RECT = (160.0, 352.0, 192.0, 32.0, 16.0)
LINE2_RECT = (192.0, 416.0, 128.0, 32.0, 16.0)


def _center_rect(spec):
    x, y, w, h, r = spec
    return (x + w / 2.0, y + h / 2.0, w / 2.0, h / 2.0, r)


LINE1 = _center_rect(LINE1_RECT)
LINE2 = _center_rect(LINE2_RECT)
LINE1_X0, LINE1_X1, LINE1_Y = 160.0, 352.0, 368.0

ICO_SIZES = (16, 24, 32, 48, 64, 128, 256)
PNG_SIZES = (16, 24, 32, 48, 64, 128, 256, 512)
SUPERSAMPLE = {16: 8, 24: 8, 32: 8, 48: 4, 64: 4, 128: 2, 256: 2, 512: 1}


def _hex(h, alpha=1.0):
    h = h.lstrip("#")
    return (
        int(h[0:2], 16) / 255.0,
        int(h[2:4], 16) / 255.0,
        int(h[4:6], 16) / 255.0,
        float(alpha),
    )


def _numeric(stops):
    return [(pos, _hex(h, a)) for pos, h, a in stops]


BG = _numeric(BG_STOPS)
GLOW = _numeric(GLOW_STOPS)
EDGE = _numeric(EDGE_STOPS)
VGRAD = _numeric(V_STOPS)
LINE1GRAD = _numeric(LINE1_STOPS)
LINE2RGBA = _hex(LINE2_COLOR)


# --- signed distance fields --------------------------------------------------

def sdf_rrect(x, y, rect):
    """Signed distance to an axis-aligned rounded rectangle (negative inside)."""
    cx, cy, hw, hh, r = rect
    qx = abs(x - cx) - (hw - r)
    qy = abs(y - cy) - (hh - r)
    ox = qx if qx > 0.0 else 0.0
    oy = qy if qy > 0.0 else 0.0
    outside = math.hypot(ox, oy)
    m = qx if qx > qy else qy
    if m < 0.0:
        return m + outside - r
    return outside - r


def _segments(points):
    segs = []
    n = len(points)
    for i in range(n):
        x1, y1 = points[i]
        x2, y2 = points[(i + 1) % n]
        ex, ey = x2 - x1, y2 - y1
        segs.append((x1, y1, ex, ey, ex * ex + ey * ey))
    return segs


V_SEGS = _segments(V_POINTS)


def sdf_v(x, y):
    """Signed distance to the V polygon (even-odd inside test, concave-safe)."""
    d2 = 1e30
    inside = False
    for x1, y1, ex, ey, ee in V_SEGS:
        wx = x - x1
        wy = y - y1
        t = (wx * ex + wy * ey) / ee
        if t < 0.0:
            t = 0.0
        elif t > 1.0:
            t = 1.0
        dx = wx - ex * t
        dy = wy - ey * t
        dd = dx * dx + dy * dy
        if dd < d2:
            d2 = dd
        y2 = y1 + ey
        if (y1 > y) != (y2 > y):
            xint = x1 + (y - y1) * ex / ey
            if x < xint:
                inside = not inside
    d = math.sqrt(d2)
    return -d if inside else d


def grad(stops, t):
    """Piecewise-linear gradient in straight (non-premultiplied) channels."""
    if t <= stops[0][0]:
        return stops[0][1]
    last = stops[-1]
    if t >= last[0]:
        return last[1]
    for i in range(len(stops) - 1):
        t0, c0 = stops[i]
        t1, c1 = stops[i + 1]
        if t <= t1:
            u = (t - t0) / (t1 - t0)
            return (
                c0[0] + (c1[0] - c0[0]) * u,
                c0[1] + (c1[1] - c0[1]) * u,
                c0[2] + (c1[2] - c0[2]) * u,
                c0[3] + (c1[3] - c0[3]) * u,
            )
    return last[1]


def _coverage(sdf, scale):
    c = 0.5 - sdf * scale
    if c <= 0.0:
        return 0.0
    if c >= 1.0:
        return 1.0
    return c


# --- rasteriser ---------------------------------------------------------------

def render(size, nsub):
    scale = size / CANVAS
    inv = CANVAS / size
    step = inv / nsub
    out = bytearray(size * size * 4)
    inv_n = 1.0 / (nsub * nsub)
    bg_t0, bg_t1 = BG_Y0, BG_Y1 - BG_Y0
    ed_t0, ed_t1 = EDGE_Y0, EDGE_Y1 - EDGE_Y0

    for py in range(size):
        y_base = py * inv + 0.5 * step
        row_off = py * size * 4
        for px in range(size):
            x_base = px * inv + 0.5 * step
            sr = sg = sb = sa = 0.0
            for sy in range(nsub):
                y = y_base + sy * step
                for sx in range(nsub):
                    x = x_base + sx * step

                    # 1) ink-blue tile with a soft warm glow clipped inside.
                    cov = _coverage(sdf_rrect(x, y, BASE), scale)
                    if cov <= 0.0:
                        continue
                    bgc = grad(BG, (y - bg_t0) / bg_t1)
                    cr, cg, cb = bgc[0], bgc[1], bgc[2]
                    gt = math.hypot(x - GLOW_CENTER[0], y - GLOW_CENTER[1]) / GLOW_RADIUS
                    if gt < 1.0:
                        gc = grad(GLOW, gt)
                        ga = gc[3]
                        cr = gc[0] * ga + cr * (1.0 - ga)
                        cg = gc[1] * ga + cg * (1.0 - ga)
                        cb = gc[2] * ga + cb * (1.0 - ga)
                    r = cr * cov
                    g = cg * cov
                    b = cb * cov
                    a = cov

                    # 2) hairline edge highlight.
                    cov_o = _coverage(sdf_rrect(x, y, EDGE_OUTER), scale)
                    if cov_o > 0.0:
                        cov_i = _coverage(sdf_rrect(x, y, EDGE_INNER), scale)
                        bcov = cov_o * (1.0 - cov_i)
                        if bcov > 0.0:
                            ec = grad(EDGE, (y - ed_t0) / ed_t1)
                            la = ec[3] * bcov
                            r = ec[0] * la + r * (1.0 - la)
                            g = ec[1] * la + g * (1.0 - la)
                            b = ec[2] * la + b * (1.0 - la)
                            a = la + a * (1.0 - la)

                    # 3) warm gold V.
                    vcov = _coverage(sdf_v(x, y), scale)
                    if vcov > 0.0:
                        vc = grad(VGRAD, (y - V_Y0) / (V_Y1 - V_Y0))
                        la = vcov
                        r = vc[0] * la + r * (1.0 - la)
                        g = vc[1] * la + g * (1.0 - la)
                        b = vc[2] * la + b * (1.0 - la)
                        a = la + a * (1.0 - la)

                    # 4) main subtitle bar.
                    lcov = _coverage(sdf_rrect(x, y, LINE1), scale)
                    if lcov > 0.0:
                        lc = grad(LINE1GRAD, (x - LINE1_X0) / (LINE1_X1 - LINE1_X0))
                        la = lcov
                        r = lc[0] * la + r * (1.0 - la)
                        g = lc[1] * la + g * (1.0 - la)
                        b = lc[2] * la + b * (1.0 - la)
                        a = la + a * (1.0 - la)

                    # 5) secondary (shorter, muted brass) subtitle bar.
                    scov = _coverage(sdf_rrect(x, y, LINE2), scale)
                    if scov > 0.0:
                        la = scov
                        r = LINE2RGBA[0] * la + r * (1.0 - la)
                        g = LINE2RGBA[1] * la + g * (1.0 - la)
                        b = LINE2RGBA[2] * la + b * (1.0 - la)
                        a = la + a * (1.0 - la)

                    sr += r
                    sg += g
                    sb += b
                    sa += a

            a = sa * inv_n
            i = row_off + px * 4
            if a > 1e-6:
                ia = 1.0 / sa
                out[i] = _byte(sr * ia)
                out[i + 1] = _byte(sg * ia)
                out[i + 2] = _byte(sb * ia)
                out[i + 3] = _byte(a)
    return bytes(out)


def _byte(v):
    if v <= 0.0:
        return 0
    if v >= 1.0:
        return 255
    return int(v * 255.0 + 0.5)


# --- encoders ------------------------------------------------------------------

def _png_chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)


def encode_png(size, rgba):
    raw = bytearray()
    stride = size * 4
    for y in range(size):
        raw.append(0)  # filter type 0 (None)
        raw.extend(rgba[y * stride:(y + 1) * stride])
    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + _png_chunk(b"IHDR", ihdr)
        + _png_chunk(b"IDAT", zlib.compress(bytes(raw), 9))
        + _png_chunk(b"IEND", b"")
    )


def encode_dib(size, rgba):
    """32-bit bottom-up ARGB DIB with an AND mask, as stored inside .ico."""
    xor = bytearray()
    for y in range(size - 1, -1, -1):
        base = y * size * 4
        for x in range(size):
            r = rgba[base + x * 4]
            g = rgba[base + x * 4 + 1]
            b = rgba[base + x * 4 + 2]
            a = rgba[base + x * 4 + 3]
            xor += bytes((b, g, r, a))
    and_stride = ((size + 31) // 32) * 4
    mask = bytearray(and_stride * size)
    for row in range(size):
        src_y = size - 1 - row
        base = src_y * size * 4
        for x in range(size):
            if rgba[base + x * 4 + 3] == 0:
                mask[row * and_stride + (x >> 3)] |= 0x80 >> (x & 7)
    header = struct.pack(
        "<IiiHHIIiiII",
        40,               # biSize
        size,             # biWidth
        size * 2,         # biHeight (XOR + AND)
        1,                # biPlanes
        32,               # biBitCount
        0,                # biCompression = BI_RGB
        len(xor) + len(mask),  # biSizeImage
        0, 0, 0, 0,       # pels per metre, clrUsed, clrImportant
    )
    return bytes(header + xor + mask)


def encode_ico(images):
    payloads = []
    for size in ICO_SIZES:
        if size == 256:
            data = encode_png(size, images[size])
            planes, bits = 1, 32
        else:
            data = encode_dib(size, images[size])
            planes, bits = 1, 32
        payloads.append((size, planes, bits, data))
    out = bytearray(struct.pack("<HHH", 0, 1, len(payloads)))
    offset = 6 + 16 * len(payloads)
    for size, planes, bits, data in payloads:
        dim = 0 if size >= 256 else size
        out += struct.pack(
            "<BBBBHHII", dim, dim, 0, 0, planes, bits, len(data), offset
        )
        offset += len(data)
    for _, _, _, data in payloads:
        out += data
    return bytes(out)


# --- SVG master ------------------------------------------------------------------

def _svg_stops(stops, indent="      "):
    lines = []
    for pos, color, alpha in stops:
        extra = "" if alpha >= 1.0 else f' stop-opacity="{alpha:g}"'
        lines.append(f'{indent}<stop offset="{pos * 100:g}%" stop-color="{color}"{extra}/>')
    return "\n".join(lines)


def build_svg():
    l1x, l1y, l1w, l1h, l1r = LINE1_RECT
    l2x, l2y, l2w, l2h, l2r = LINE2_RECT
    return f'''<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" width="512" height="512" viewBox="0 0 512 512" role="img" aria-label="VeyraSub">
  <title>VeyraSub</title>
  <desc>Deep ink-blue rounded tile with a warm gold V and two short subtitle bars.</desc>
  <defs>
    <linearGradient id="bg" gradientUnits="userSpaceOnUse" x1="256" y1="{BG_Y0:g}" x2="256" y2="{BG_Y1:g}">
{_svg_stops(BG_STOPS)}
    </linearGradient>
    <radialGradient id="glow" gradientUnits="userSpaceOnUse" cx="{GLOW_CENTER[0]:g}" cy="{GLOW_CENTER[1]:g}" r="{GLOW_RADIUS:g}">
{_svg_stops(GLOW_STOPS)}
    </radialGradient>
    <linearGradient id="edge" gradientUnits="userSpaceOnUse" x1="256" y1="{EDGE_Y0:g}" x2="256" y2="{EDGE_Y1:g}">
{_svg_stops(EDGE_STOPS)}
    </linearGradient>
    <linearGradient id="vGold" gradientUnits="userSpaceOnUse" x1="256" y1="{V_Y0:g}" x2="256" y2="{V_Y1:g}">
{_svg_stops(V_STOPS)}
    </linearGradient>
    <linearGradient id="lineWarm" gradientUnits="userSpaceOnUse" x1="{LINE1_X0:g}" y1="{LINE1_Y:g}" x2="{LINE1_X1:g}" y2="{LINE1_Y:g}">
{_svg_stops(LINE1_STOPS)}
    </linearGradient>
    <clipPath id="baseClip">
      <rect x="16" y="16" width="480" height="480" rx="112" ry="112"/>
    </clipPath>
  </defs>
  <rect x="16" y="16" width="480" height="480" rx="112" ry="112" fill="url(#bg)"/>
  <g clip-path="url(#baseClip)">
    <circle cx="{GLOW_CENTER[0]:g}" cy="{GLOW_CENTER[1]:g}" r="{GLOW_RADIUS:g}" fill="url(#glow)"/>
  </g>
  <rect x="19" y="19" width="474" height="474" rx="109" ry="109" fill="none" stroke="url(#edge)" stroke-width="2.6"/>
  <path d="{V_PATH}" fill="url(#vGold)"/>
  <rect x="{l1x:g}" y="{l1y:g}" width="{l1w:g}" height="{l1h:g}" rx="{l1r:g}" ry="{l1r:g}" fill="url(#lineWarm)"/>
  <rect x="{l2x:g}" y="{l2y:g}" width="{l2w:g}" height="{l2h:g}" rx="{l2r:g}" ry="{l2r:g}" fill="{LINE2_COLOR}"/>
</svg>
'''


# --- main ------------------------------------------------------------------------

def main():
    with open(os.path.join(ROOT, "app.svg"), "w", encoding="utf-8", newline="\n") as handle:
        handle.write(build_svg())

    images = {}
    for size in PNG_SIZES:
        rgba = render(size, SUPERSAMPLE[size])
        images[size] = rgba
        with open(os.path.join(ROOT, f"app-{size}.png"), "wb") as handle:
            handle.write(encode_png(size, rgba))
        print(f"app-{size}.png  {size}x{size}")

    ico = encode_ico(images)
    with open(os.path.join(ROOT, "app.ico"), "wb") as handle:
        handle.write(ico)
    print(f"app.ico  {len(ico)} bytes  sizes={','.join(str(s) for s in ICO_SIZES)}")
    print("app.svg  written")


if __name__ == "__main__":
    main()
