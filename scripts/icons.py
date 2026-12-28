"""Make every icon from assets/logo.svg, the one place that holds the logo's geometry: python scripts/icons.py

  icon.ico               the exes and the window: white on a black tile whose thin light edge shows it on dark
  logo-black.svg, logo-white.svg   for pages that pick one by theme (README.md)

Needs only Python. It reads the two shapes of the logo (a path of M, L, H and V, and a circle) and nothing more of SVG.
"""
import functools
import math
import pathlib
import re
import struct
import zlib

ASSETS = pathlib.Path(__file__).resolve().parent.parent / "assets"
SVG = (ASSETS / "logo.svg").read_text(encoding="utf-8")
BLACK, WHITE, LIGHT = 0x08, 0xF5, 0x8C  # the tile, the logo on it, the tile's edge
SIZES = [16, 20, 24, 32, 40, 48, 64, 256]
SAMPLES = 8  # per pixel and direction
# the app icons' tile, for a box of 128: its margin and corner radius, and the size of the logo on it
# The app's titlebar draws the same tile (crates/app/src/chrome.rs, a test compares).
MARGIN, RADIUS, SCALE, EDGE = 8, 32, 0.8, 4


def attr(name):
    return re.search(rf'\b{name}="([^"]*)"', SVG).group(1)


def points(path):
    x = y = 0.0
    out = []
    for cmd, args in re.findall(r"([A-Za-z])([^A-Za-z]*)", path):
        n = [float(v) for v in re.findall(r"-?[\d.]+", args)]
        if cmd in "ML":
            x, y = n
        elif cmd == "H":
            x, = n
        elif cmd == "V":
            y, = n
        else:
            raise SystemExit(f"logo.svg: path command {cmd} is not supported")
        out.append((x, y))
    return out


BOX = float(attr("viewBox").split()[2])
LINE = points(attr("d"))
HALF = float(attr("stroke-width")) / 2
DOT = [float(attr(k)) for k in ("cx", "cy", "r")]


def distance(x, y):
    """From the edge of the logo, negative inside. Round caps and joins: the stroke is every point at most HALF from the line."""
    best = math.hypot(x - DOT[0], y - DOT[1]) - DOT[2]
    for (ax, ay), (bx, by) in zip(LINE, LINE[1:]):
        dx, dy = bx - ax, by - ay
        t = max(0.0, min(1.0, ((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)))
        best = min(best, math.hypot(x - ax - t * dx, y - ay - t * dy) - HALF)
    return best


def tile(x, y):
    """From the edge of the tile, negative inside: a square with round corners."""
    inner = BOX / 2 - MARGIN - RADIUS
    dx, dy = abs(x - BOX / 2) - inner, abs(y - BOX / 2) - inner
    return math.hypot(max(dx, 0), max(dy, 0)) + min(max(dx, dy), 0) - RADIUS


def on_tile(x, y):
    """The logo, scaled around the middle."""
    return SCALE * distance(BOX / 2 + (x - BOX / 2) / SCALE, BOX / 2 + (y - BOX / 2) / SCALE)


@functools.cache
def coverage(shape, size):
    """How much of each pixel the shape covers, 0 to 255. Only pixels on an edge are sampled."""
    px = BOX / size
    out = []
    for row in range(size):
        for col in range(size):
            d = shape((col + 0.5) * px, (row + 0.5) * px)
            if abs(d) >= px:
                out.append(0 if d > 0 else 255)
                continue
            at = [(i + 0.5) / SAMPLES * px for i in range(SAMPLES)]
            hit = sum(shape(col * px + i, row * px + j) <= 0 for i in at for j in at)
            out.append(round(255 * hit / SAMPLES ** 2))
    return out


def png(size):
    """The logo on the tile. The edge is never thinner than a pixel."""
    width = max(EDGE, BOX / size)

    def inside(x, y):
        return tile(x, y) + width

    pixels = []
    for m, a, i in zip(coverage(on_tile, size), coverage(tile, size), coverage(inside, size)):
        back = LIGHT + (BLACK - LIGHT) * i / 255
        pixels.append((round(back + (WHITE - back) * m / 255), a))
    rows = b"".join(b"\0" + b"".join(bytes([g, g, g, a]) for g, a in pixels[r * size:(r + 1) * size]) for r in range(size))

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    head = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", head) + chunk(b"IDAT", zlib.compress(rows, 9)) + chunk(b"IEND", b"")


def ico(name, sizes):
    images = [png(s) for s in sizes]
    at = 6 + 16 * len(images)
    out = struct.pack("<HHH", 0, 1, len(images))
    for s, data in zip(sizes, images):
        out += struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(data), at)
        at += len(data)
    (ASSETS / name).write_bytes(out + b"".join(images))


def svg(name, text):
    (ASSETS / name).write_text(text, encoding="utf-8", newline="\n")


ico("icon.ico", SIZES)
(ASSETS / "icon.png").write_bytes(png(256))  # the window and the desktop entry on Linux
svg("logo-black.svg", SVG.replace("currentColor", "#000"))
svg("logo-white.svg", SVG.replace("currentColor", "#fff"))
