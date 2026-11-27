"""Render Limen's original vector branding; developer tooling only.

Requires the built ARM64 guest image, Docker, ImageMagick and macOS iconutil.
Uses the guest's librsvg renderer, not ImageMagick's limited MSVG fallback.
No network or additional font dependency; this is not part of app startup.
The two SVGs are the editable sources; generated PNG/ICNS are normal build inputs.
"""
from __future__ import annotations

from pathlib import Path
import os
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def main() -> None:
    magick = shutil.which("magick")
    iconutil = shutil.which("iconutil")
    docker = shutil.which("docker")
    if not magick or not iconutil or not docker:
        raise SystemExit("Rendering branding requires Docker, ImageMagick and macOS iconutil")
    # Colima shares /Users, not macOS's per-process /var/folders temp tree.
    cache_root = Path.home() / "Library/Caches/Limen"
    cache_root.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="branding-", dir=cache_root) as directory:
        temporary = Path(directory)
        wallpaper = temporary / "limen-wallpaper.png"
        master = temporary / "Limen.png"
        for name, size, output in (("limen-wallpaper", 3840, wallpaper),
                                   ("Limen", 1024, master)):
            subprocess.run([docker, "run", "--rm", "--network", "none",
                            "-v", f"{ROOT / 'assets/branding'}:/source:ro",
                            "-v", f"{temporary}:/output",
                            "limen-runtime-arm64:debian-trixie",
                            "gdk-pixbuf-thumbnailer", "-s", str(size),
                            f"/source/{name}.svg", f"/output/{output.name}"], check=True)
        iconset = temporary / "Limen.iconset"
        iconset.mkdir()
        for size in (16, 32, 128, 256, 512):
            for scale in (1, 2):
                suffix = "@2x" if scale == 2 else ""
                subprocess.run([magick, str(master), "-resize", f"{size * scale}x{size * scale}",
                                str(iconset / f"icon_{size}x{size}{suffix}.png")], check=True)
        icon = temporary / "Limen.icns"
        subprocess.run([iconutil, "-c", "icns", str(iconset), "-o", str(icon)], check=True)
        for source, destination in ((wallpaper, ROOT / "guest/runtime/limen-wallpaper.png"),
                                    (master, ROOT / "assets/branding/Limen.png"),
                                    (icon, ROOT / "config/macos/Limen.icns")):
            staging = destination.with_suffix(destination.suffix + ".rendering")
            shutil.copyfile(source, staging)
            os.replace(staging, destination)
            print(f"Rendered {destination.relative_to(ROOT)} ({destination.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
