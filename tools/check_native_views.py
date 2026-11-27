#!/usr/bin/env python3
"""Run production native view checks with temporary, inert bundle-shaped resources."""
import argparse
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
INERT_PATHS = (
    "MacOS/Limen",
    "MacOS/limen-vmm",
    "MacOS/virgl_render_server",
    "XPCServices/LimenVMMService.xpc/Contents/MacOS/limen-vmm-service",
    "Frameworks/libMoltenVK.dylib",
    "Frameworks/libvulkan_kosmickrisp.dylib",
    "Frameworks/libvulkan.1.dylib",
    "Frameworks/libdxmt-native.dylib",
    "Resources/kosmickrisp/icd.d/kosmickrisp_mesa_icd.aarch64.json",
)


def create_fixture(root: Path, catalogue: Path) -> Path:
    """There is no runnable VMM, loadable driver, guest disk or runtime package."""
    contents = root / "OffscreenFixture.app" / "Contents"
    contents.mkdir(parents=True)
    for name in INERT_PATHS:
        path = contents / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("inert native-view fixture\n")
        path.chmod(0o600)
    config = contents / "Resources/config"
    config.mkdir(parents=True)
    shutil.copyfile(catalogue, config / "graphics-catalogue.toml")
    requirement = {
        "format_version": 1,
        "runtime_version": "native-view-test",
        # If startup is accidentally attempted it fails locally, without a download.
        "package_url": (root / "missing-runtime.tar.zst").resolve().as_uri(),
        "package_sha256": "0" * 64,
        "package_size": 1,
    }
    (config / "runtime-requirement.json").write_text(json.dumps(requirement))
    recovery = contents / "Resources/ext4-tools/bin/e2fsck"
    recovery.parent.mkdir(parents=True)
    recovery.write_text("#!/bin/sh\nexit 97\n")
    recovery.chmod(0o700)
    image_recovery = recovery.with_name("e2image")
    image_recovery.write_text("#!/bin/sh\nexit 97\n", encoding="utf-8")
    image_recovery.chmod(0o700)
    return contents / "MacOS/Limen"


def run_check(binary: Path, catalogue: Path) -> int:
    if sys.platform != "darwin":
        raise RuntimeError("native view checks require macOS")
    binary = binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="limen-native-views-") as directory:
        fixture = create_fixture(Path(directory), catalogue)
        result = subprocess.run(
            [str(binary), "--offscreen-ui-check", str(fixture)],
            check=False,
            timeout=90,
        )
        return result.returncode


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True,
                        help="source-built Limen binary; not an installed app")
    args = parser.parse_args()
    return run_check(args.binary, ROOT / "config/graphics-catalogue-product.toml")


if __name__ == "__main__":
    raise SystemExit(main())
