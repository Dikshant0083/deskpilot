"""Shapes to mouse strokes, for drawing in an app's canvas (the Live `sketch` tool).

One shape per line, in 0-1000 coordinates of the canvas. Labels are drawn
as strokes too, so they work in any drawing app with only its pen or pencil.
"""

from __future__ import annotations

import math
import re
import unicodedata
from io import BytesIO

from PIL import Image

Point = tuple[int, int]
Box = tuple[int, int, int, int]
MAX_SHAPES = 40
MAX_POINTS = 4000
TEXT_PX = 22  # height of capitals, in screenshot pixels
MIN_TEXT_PX = 9

_O = "10 30 41 45 36 16 05 01 10"
# Capitals on a grid 4 wide and 6 high, "xy" per point, strokes split by "/".
FONT = {
    "A": "06 20 46/14 34", "B": "03 00 30 41 42 33 03 06 36 45 44 33", "C": "41 30 10 01 05 16 36 45",
    "D": "00 06 26 44 42 20 00", "E": "40 00 06 46/03 33", "F": "40 00 06/03 33", "G": "41 30 10 01 05 16 36 45 43 23",
    "H": "00 06/40 46/03 43", "I": "10 30/20 26/16 36", "J": "40 45 36 16 05", "K": "00 06/40 03 46", "L": "00 06 46",
    "M": "06 00 23 40 46", "N": "06 00 46 40", "O": _O, "P": "06 00 30 41 42 33 03", "Q": _O + "/24 46",
    "R": "06 00 30 41 42 33 03/23 46", "S": "41 30 10 01 02 13 33 44 45 36 16 05", "T": "00 40/20 26",
    "U": "00 05 16 36 45 40", "V": "00 26 40", "W": "00 16 23 36 40", "X": "00 46/40 06", "Y": "00 23 40/23 26",
    "Z": "00 40 06 46", "0": _O + "/41 05", "1": "11 20 26/16 36", "2": "01 10 30 41 42 06 46",
    "3": "00 40 23 33 44 45 36 16 05", "4": "36 30 04 44", "5": "40 00 02 32 43 45 36 16 05",
    "6": "30 10 02 05 16 36 45 44 33 03", "7": "00 40 16", "8": "13 02 01 10 30 41 42 33 13 04 05 16 36 45 44 33",
    "9": "16 36 44 41 30 10 01 02 13 43", "+": "21 25/03 43", "-": "03 43", "=": "02 42/04 44", "/": "40 06",
    "(": "30 12 14 36", ")": "10 32 34 16", ".": "25 26", ",": "25 16", ":": "21 22/24 25", ";": "21 22/24 15",
    "!": "20 24/25 26", "?": "01 10 30 41 42 23 24/25 26", "%": "40 06/00 01/45 46", "'": "20 21", '"': "10 11/30 31",
    "&": "46 11 20 31 04 05 16 26 44", "*": "21 25/02 44/42 04", "<": "41 03 45", ">": "01 43 05", "\u2192": "03 43/31 43 35",
    " ": "",
}  # fmt: skip
ADVANCE, LEADING = 5.5, 9.0  # grid units from one letter, and one line, to the next
_SHAPE = re.compile(r'\s*([a-z]+)((?:[\s,]+-?\d+(?:\.\d+)?)*)\s*(?:"(.*)")?\s*$', re.I | re.S)


def _spell(text: str) -> str:
    """Capitals the font has: CO\u2082 is CO2, caf\u00e9 is CAFE. Another alphabet is refused."""
    flat = unicodedata.normalize("NFKD", text.replace("\u2013", "-").replace("\u2014", "-").replace("\u2019", "'"))
    out = " ".join("".join(c for c in flat if not unicodedata.combining(c)).upper().split())
    if bad := sorted(set(out) - set(FONT)):
        raise ValueError(f"cannot write {''.join(bad)!r}: labels take English letters, digits and simple signs")
    return out


def _width(line: str) -> float:
    return len(line) * ADVANCE - (ADVANCE - 4)


def _letters(text: str, cx: float, cy: float, w: float, h: float, size: float) -> list[list[tuple[float, float]]]:
    """Strokes for `text` centred on a point: as big as fits w x h on one to four lines, at most `size` high."""
    words = _spell(text).split(" ")
    best: tuple[float, list[str]] = (0.0, [])
    for rows in range(1, min(4, len(words)) + 1):
        limit = max([len(" ".join(words)) / rows, *map(len, words)])
        lines = [words[0]]
        for word in words[1:]:
            if len(lines) < rows and len(lines[-1]) + 1 + len(word) / 2 > limit:
                lines.append(word)
            else:
                lines[-1] += " " + word
        unit = min(w / max(map(_width, lines)), h / ((len(lines) - 1) * LEADING + 6), size / 6)
        if unit > best[0] + 1e-9:
            best = (unit, lines)
    unit, lines = best
    if unit * 6 < MIN_TEXT_PX:
        raise ValueError(f"{text!r} does not fit there: use a bigger shape or fewer words")
    out = []
    top = cy - ((len(lines) - 1) * LEADING + 6) * unit / 2
    for row, line in enumerate(lines):
        left = cx - _width(line) * unit / 2
        for i, ch in enumerate(line):
            for stroke in filter(None, FONT[ch].split("/")):
                out.append(
                    [
                        (left + (i * ADVANCE + int(p[0])) * unit, top + (row * LEADING + int(p[1])) * unit)
                        for p in stroke.split()
                    ]
                )
    return out


def _oval(cx: float, cy: float, rx: float, ry: float) -> list[tuple[float, float]]:
    n = max(16, min(48, round(math.tau * max(rx, ry) / 12)))
    return [(cx + rx * math.cos(a), cy + ry * math.sin(a)) for a in (math.tau * i / n for i in range(n + 1))]


def _arrow(x1: float, y1: float, x2: float, y2: float) -> list[list[tuple[float, float]]]:
    length = math.hypot(x2 - x1, y2 - y1)
    if length < 1:
        raise ValueError("an arrow needs two different points")
    head, way = min(14.0, length / 2), math.atan2(y2 - y1, x2 - x1)
    side = [(x2 - head * math.cos(way + s), y2 - head * math.sin(way + s)) for s in (0.5, -0.5)]
    return [[(x1, y1), (x2, y2)], [side[0], (x2, y2), side[1]]]


CELL = 8  # pixels


def find_canvas(jpeg: bytes) -> Box | None:
    """The biggest white area of the screen, ink on it included: (left, top, right, bottom), a little
    inside its edges. None when nothing white is big enough (a dark canvas).

    The model's own guess of these edges moves from call to call, and its parts no longer fit together."""
    white = Image.open(BytesIO(jpeg)).convert("L").point(lambda v: 255 if v >= 248 else 0)
    small = white.reduce(CELL)
    w, h = small.width, small.height
    left = {i for i, v in enumerate(small.tobytes()) if v >= 250}
    best: list[int] = []
    while left:
        todo = [left.pop()]
        for i in todo:  # grows while it runs
            near = [i - w, i + w, *([i - 1] if i % w else []), *([i + 1] if (i + 1) % w else [])]
            for j in near:
                if j in left:
                    left.remove(j)
                    todo.append(j)
        best = max(best, todo, key=len)
    if len(best) < w * h / 20:
        return None
    xs, ys = [i % w for i in best], [i // w for i in best]
    return (min(xs) + 1) * CELL, (min(ys) + 1) * CELL, max(xs) * CELL - 1, max(ys) * CELL - 1


class Ink:
    """What is drawn on a white canvas already."""

    def __init__(self, jpeg: bytes) -> None:
        self.dark = Image.open(BytesIO(jpeg)).convert("L").point(lambda v: 255 if v < 225 else 0)

    def has(self, path: list[Point]) -> bool:
        """Most of this path is drawn: the same stroke ran before."""
        n = hit = 0
        for (x1, y1), (x2, y2) in zip(path, path[1:]):
            for i in range(0, max(1, round(math.hypot(x2 - x1, y2 - y1))), 4):
                t = i / max(1, math.hypot(x2 - x1, y2 - y1))
                x, y = round(x1 + (x2 - x1) * t), round(y1 + (y2 - y1) * t)
                n += 1
                hit += self.dark.crop((x - 1, y - 1, x + 2, y + 2)).getbbox() is not None
        return hit >= 0.8 * n

    def under(self, paths: list[list[Point]]) -> bool:
        """Something is drawn where these strokes (a label) go."""
        xs, ys = zip(*(p for path in paths for p in path))
        return self.dark.crop((min(xs), min(ys), max(xs) + 1, max(ys) + 1)).getbbox() is not None


def missing(shapes: list[str], area: Box, ink: Ink) -> tuple[list[list[Point]], int]:
    """The strokes of `shapes` that are not on the canvas yet, and how many shapes are there in full.
    A request that was cut short comes again as a whole; drawing it all again would double every line."""
    strokes(shapes, area)  # all of them can be drawn, or none is
    out: list[list[Point]] = []
    there = 0
    for shape in shapes:
        paths = strokes([shape], area)
        todo = [p for p in paths if not ink.has(p)]
        there += not todo
        label = _SHAPE.match(shape)
        # Nothing of it is there yet, and something else is in the place of its text.
        if len(todo) == len(paths) and label and (label.group(3) or "").strip():
            text = paths if label.group(1).lower() == "text" else paths[1:]
            if ink.under(text):
                raise ValueError(f"{shape!r} would go over something already drawn")
        out += todo
    return out, there


def strokes(shapes: list[str], area: Box) -> list[list[Point]]:
    """Mouse paths in screenshot pixels for `shapes` inside `area` (left, top, right, bottom)."""
    if not shapes or len(shapes) > MAX_SHAPES:
        raise ValueError(f"give 1 to {MAX_SHAPES} shapes per call")
    left, top, right, bottom = area
    w, h = right - left, bottom - top
    out: list[list[tuple[float, float]]] = []
    for shape in shapes:
        m = _SHAPE.match(shape) if isinstance(shape, str) else None
        if not m:
            raise ValueError(f"cannot read the shape {shape!r}")
        verb, label = m.group(1).lower(), (m.group(3) or "").replace('\\"', '"').strip()
        n = [float(v) for v in re.findall(r"-?\d+(?:\.\d+)?", m.group(2))]
        if any(not 0 <= v <= 1000 for v in n):
            raise ValueError(f"{shape!r}: numbers go from 0 to 1000, across and down the canvas")
        xy = [(left + x * w / 1000, top + y * h / 1000) for x, y in zip(n[::2], n[1::2])]
        if verb in ("box", "oval") and len(n) == 4:
            (x1, x2), (y1, y2) = (sorted(v) for v in zip(*xy))
            cx, cy, rx, ry = (x1 + x2) / 2, (y1 + y2) / 2, (x2 - x1) / 2, (y2 - y1) / 2
            out.append([(x1, y1), (x2, y1), (x2, y2), (x1, y2), (x1, y1)] if verb == "box" else _oval(cx, cy, rx, ry))
            room = 1.7 if verb == "box" else 1.3
        elif verb == "circle" and len(n) == 3:
            (cx, cy), rx = xy[0], n[2] * w / 1000
            if not (left <= cx - rx and cx + rx <= right and top <= cy - rx and cy + rx <= bottom):
                raise ValueError(f"{shape!r} goes outside the canvas (the radius is in thousandths of its width)")
            ry, room = rx, 1.3
            out.append(_oval(cx, cy, rx, ry))
        elif verb in ("line", "arrow") and len(n) == 4:
            out += [xy] if verb == "line" else _arrow(*xy[0], *xy[1])
            if label:
                raise ValueError(f"{shape!r}: label a {verb} with its own text shape beside it")
            continue
        elif verb == "path" and len(n) >= 4 and len(n) % 2 == 0:
            out.append(xy)
            continue
        elif verb == "text" and len(n) == 2 and label:
            cx, cy = xy[0]
            rx, ry, room = min(cx - left, right - cx), min(cy - top, bottom - cy), 2.0
        else:
            raise ValueError(f"cannot read the shape {shape!r}")
        if label:
            out += _letters(label, cx, cy, rx * room, ry * room, TEXT_PX)
    done = [[p for i, p in enumerate(s) if i == 0 or p != s[i - 1]] for s in ([(round(x), round(y)) for x, y in s] for s in out)]
    done = [s for s in done if len(s) > 1]
    if not done:
        raise ValueError("the shapes are too small to draw")
    if sum(map(len, done)) > MAX_POINTS:
        raise ValueError("too much for one call: draw it in parts")
    # An arrow head or a round edge may stick out by a pixel or two.
    return [[(min(max(x, left), right), min(max(y, top), bottom)) for x, y in s] for s in done]
