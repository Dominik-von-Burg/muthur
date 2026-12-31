"""Generate the orange launcher icons and monochrome README marks from assets/logo.svg.

Run python scripts/icons.py. The source uses clockwise convex polygons in SVG coordinates.
"""
import functools
import math
import pathlib
import re
import struct
import zlib

ASSETS = pathlib.Path(__file__).resolve().parent.parent / "assets"
SVG = (ASSETS / "logo.svg").read_text(encoding="utf-8")
TILE = (0x16, 0x17, 0x19)
ORANGE = (0xFF, 0x66, 0x35)
SIZES = [16, 20, 24, 32, 40, 48, 64, 256]
SAMPLES = 8  # per pixel and direction
MARGIN, RADIUS, SCALE = 4, 26, 0.8
BOX = 128


def edges(points):
    """Outward unit normals and offsets for the polygon's supporting lines."""
    vertices = [tuple(map(float, pair.split(","))) for pair in points.split()]
    for (x, y), (u, v) in zip(vertices, vertices[1:] + vertices[:1]):
        length = math.hypot(u - x, v - y)
        nx, ny = (v - y) / length, (x - u) / length
        yield nx, ny, nx * x + ny * y


POLYGONS = [list(edges(points)) for points in re.findall(r'points="([^"]+)"', SVG)]


def distance(x, y):
    """A conservative distance bound, negative inside any polygon."""
    return min(max(nx * x + ny * y - offset for nx, ny, offset in polygon) for polygon in POLYGONS)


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
    palette = [bytes(round(bg + (fg - bg) * m / 255) for bg, fg in zip(TILE, ORANGE)) for m in range(256)]
    pixels = [palette[m] + bytes([a]) for m, a in zip(coverage(on_tile, size), coverage(tile, size))]
    rows = b"".join(b"\0" + b"".join(pixels[r * size:(r + 1) * size]) for r in range(size))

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
