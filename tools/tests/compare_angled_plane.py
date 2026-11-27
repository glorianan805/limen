#!/usr/bin/env python3
"""Compare probe RGBA/PNG files and independently check fine derivatives.

Requires numpy and Pillow. Exit 1 on missing/blank frames, coverage errors,
derivative oracle errors or significant cross-driver pixel differences.
Threshold: >8/255 channel error on >0.5% of interior pixels. This is a
regression alarm, not a Vulkan conformance tolerance. Filtering differences
must still be inspected. Background and a two-pixel silhouette rim are excluded.
"""
import argparse
import json
from pathlib import Path

import numpy as np
from PIL import Image

W, H = 512, 384
ANGLES = (45, 65, 75, 82)


def coordinates(angle, x, y):
    a = np.deg2rad(angle)
    qx, qy = (x + 0.5) * 2 / W - 1, (y + 0.5) * 2 / H - 1
    z = 4 * qy / (2.2 * np.cos(a) - qy * np.sin(a))
    px = qx * (4 + z * np.sin(a)) / 2.2
    return px * 8, z * 8


def interior(mask):
    result = mask.copy()
    for offset in (1, 2):
        for axis in (0, 1):
            result &= np.roll(mask, offset, axis) & np.roll(mask, -offset, axis)
    result[:2] = result[-2:] = False
    result[:, :2] = result[:, -2:] = False
    return result


def load(folder, stem):
    raw = folder / (stem + ".rgba")
    if raw.exists():
        return np.frombuffer(raw.read_bytes(), np.uint8).reshape(H, W, 4)
    im = np.array(Image.open(folder / (stem + ".png")).convert("RGBA"))
    if im.shape != (H, W, 4):
        raise ValueError(f"bad image dimensions: {folder / stem}")
    return im


def compare(reference, candidate, output):
    output.mkdir(parents=True, exist_ok=True)
    y, x = np.mgrid[:H, :W]
    rows = []
    for angle in ANGLES:
        u, v = coordinates(angle, x, y)
        expected_mask = (abs(u) < 24) & (abs(v) < 24)
        roi = interior(expected_mask)
        if roi.sum() < 1000:
            raise ValueError("oracle plane is too small")
        dx = coordinates(angle, (x // 2) * 2 + 1, y)[0] - coordinates(angle, (x // 2) * 2, y)[0]
        u1, v1 = coordinates(angle, x, (y // 2) * 2 + 1)
        u0, v0 = coordinates(angle, x, (y // 2) * 2)
        oracle = np.rint(np.clip(np.stack([abs(dx), abs(v1 - v0), abs(u1 - u0)], axis=-1), 0, 1) * 255)
        for mode in range(5):
            stem = f"angle-{angle}-mode-{mode}"
            images = [load(p, stem) for p in (reference, candidate)]
            diff = abs(images[0].astype(np.int16) - images[1].astype(np.int16))
            changed = diff[:, :, :3].max(axis=2) > 8
            row = {"angle": angle, "mode": mode, "interior_pixels": int(roi.sum()),
                   "pixels_over_8": int((changed & roi).sum()),
                   "fraction_over_8": float(changed[roi].mean()),
                   "mean_error": float(diff[roi, :3].mean()), "max_error": int(diff[roi, :3].max())}
            row["lanes"] = []
            for label, im in zip(("reference", "candidate"), images):
                coverage = int(((im[:, :, 3] != 255) & roi).sum())
                outside = int(((im[:, :, 3] != 0) & interior(~expected_mask)).sum())
                data = {"lane": label, "missing_interior": coverage, "unexpected_exterior": outside}
                if mode == 4:
                    error = abs(im[:, :, :3].astype(float) - oracle).max(axis=2)
                    data["derivative_oracle_max_error"] = float(error[roi].max())
                    data["derivative_oracle_pixels_over_2"] = int(((error > 2) & roi).sum())
                row["lanes"].append(data)
                Image.fromarray(im).save(output / f"{label}-{stem}.png")
            row["pass"] = (row["fraction_over_8"] <= 0.005 and all(
                not d["missing_interior"] and not d["unexpected_exterior"] and
                not d.get("derivative_oracle_pixels_over_2", 0) for d in row["lanes"]))
            heat = np.zeros((H, W, 3), dtype=np.uint8)
            heat[:, :, 0] = np.clip(diff[:, :, :3].max(axis=2) * 8, 0, 255)
            Image.fromarray(heat).save(output / f"diff-{stem}.png")
            rows.append(row)
    # Catch a harness that ignores the angle or mode push constants.
    harness = {}
    for label, folder in (("reference", reference), ("candidate", candidate)):
        harness[label] = {
            "distinct_angles": len({load(folder, f"angle-{a}-mode-4").tobytes() for a in ANGLES}),
            # Implicit LOD and textureGrad are allowed to be byte-identical.
            "distinct_control_modes": len({load(folder, f"angle-65-mode-{m}").tobytes() for m in (0, 1, 3, 4)})}
    passed = all(r["pass"] for r in rows) and all(
        h["distinct_angles"] == 4 and h["distinct_control_modes"] == 4 for h in harness.values())
    result = {"pass": passed, "reference": str(reference), "candidate": str(candidate),
              "threshold": "RGB error >8/255 on >0.5% interior; fine derivative oracle <=2/255",
              "harness": harness, "frames": rows}
    (output / "summary.json").write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps({"pass": passed, "failed_frames": [(r["angle"], r["mode"]) for r in rows if not r["pass"]],
                      "harness": harness}, indent=2))
    return passed


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    raise SystemExit(0 if compare(args.reference, args.candidate, args.output) else 1)
