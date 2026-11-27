#!/usr/bin/env python3
"""Stage Limen's 1x/2x Openbox decorations from one pinned source theme."""

from __future__ import annotations

import argparse
from pathlib import Path


def xbm(name: str, pixels: set[tuple[int, int]], size: int = 24) -> str:
    rows = []
    for y in range(size):
        for byte_start in range(0, size, 8):
            bits = sum(1 << bit for bit in range(8) if (byte_start + bit, y) in pixels)
            rows.append(f"0x{bits:02x}")
    data = "\n".join("    " + ", ".join(rows[offset:offset + 12]) + ","
                     for offset in range(0, len(rows), 12))
    return (f"#define {name}_width {size}\n#define {name}_height {size}\n"
            f"static unsigned char {name}_bits[] = {{\n{data}\n}};\n")


def controls(size: int) -> dict[str, set[tuple[int, int]]]:
    if size not in (12, 24):
        raise ValueError("Window controls support only 1x and 2x")
    margin = size // 12
    stroke = margin
    lo, hi = margin, size - margin - 1
    close = {(x, y) for x in range(lo, hi + 1) for y in range(lo, hi + 1)
             if abs(x - y) < stroke or abs(x + y - (size - 1)) < stroke}
    maximize = {(x, y) for x in range(lo, hi + 1) for y in range(lo, hi + 1)
                if x < lo + stroke or x > hi - stroke
                or y < lo + stroke or y > hi - stroke}
    minimize = {(x, y) for x in range(lo, hi + 1)
                for y in range(hi - stroke + 1, hi + 1)}
    return {"close": close, "max": maximize, "iconify": minimize}


def stage(template: Path, destination: Path) -> None:
    source = template.read_text(encoding="utf-8")
    normal = destination / "Limen" / "openbox-3"
    retina = destination / "Limen-Retina" / "openbox-3"
    normal.mkdir(parents=True, exist_ok=True)
    retina.mkdir(parents=True, exist_ok=True)
    (normal / "themerc").write_text(source, encoding="utf-8")
    scaled = source.replace("padding.width: 7", "padding.width: 12")
    scaled = scaled.replace("padding.height: 5", "padding.height: 10")
    scaled = scaled.replace("border.width: 1", "border.width: 2")
    (retina / "themerc").write_text(scaled, encoding="utf-8")
    for size, theme in ((12, normal), (24, retina)):
        for name, pixels in controls(size).items():
            (theme / f"{name}.xbm").write_text(xbm(name, pixels, size), encoding="ascii")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("template", type=Path)
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    stage(args.template, args.destination)
