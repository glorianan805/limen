#!/usr/bin/env python3
"""Score exact UNORM clear readbacks/XImages and test a packed/padded-row model.

Usage: compare_clear_layers.py IMAGE... --output result.json
The fixture clears RGB to (13,31,38). Tolerance of one covers UNORM rounding.
The pitch model is diagnostic, never a passing rendering result.
"""
import argparse
import json
from pathlib import Path

import numpy as np
from PIL import Image


def score(path):
    pixels = np.asarray(Image.open(path).convert("RGB"))
    height, width, _ = pixels.shape
    error = np.max(np.abs(pixels.astype(int) - [13, 31, 38]), axis=2)
    black = np.all(pixels == 0, axis=2)
    pitch_pixels = ((width * 4 + 255) // 256) * 64
    # Native linear imports round rows to 16 bytes on this driver. PRIME
    # exports round to 256. Include the receiver's own padding for odd widths.
    receiver_pixels = ((width + 3) // 4) * 4
    address = np.arange(height)[:, None] * receiver_pixels + np.arange(width)[None, :]
    predicted = address % pitch_pixels >= width
    return {"image": str(path), "width": width, "height": height,
            "bad_pixels": int(np.count_nonzero(error > 1)),
            "black_pixels": int(black.sum()), "pass": bool(np.all(error <= 1)),
            "predicted_pitch_bytes": pitch_pixels * 4,
            "receiver_pitch_bytes": receiver_pixels * 4,
            "pitch_model_mismatches": int(np.count_nonzero(black != predicted))}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("images", nargs="+", type=Path)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    results = [score(p) for p in args.images]
    args.output.write_text(json.dumps(results, indent=2) + "\n")
    print(f"{sum(r['pass'] for r in results)}/{len(results)} uniform images")
    return 0 if all(r["pass"] for r in results) else 1


if __name__ == "__main__":
    raise SystemExit(main())
