#!/usr/bin/env python3
"""Verify and stage the pinned, unmodified Metal Shader Converter library."""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import platform
import stat
import subprocess
import sys

try:
    from tools import msc_sdk
except ImportError:  # direct execution from tools/
    import msc_sdk  # type: ignore

ROOT = Path(__file__).resolve().parents[1]
LIBRARY = "libmetalirconverter.dylib"
APP_LIBRARY = "Contents/Frameworks/" + LIBRARY
NOTICE = ROOT / "docs/third-party/metal-shader-converter/NOTICE"
LICENSES = {
    "LICENSE-EA1844.txt": "LICENSE-EA1844.txt",
    "SDK-LICENSE.txt": "include/metal_irconverter/LICENSE.txt",
    "Acknowledgements.rtf": "include/metal_irconverter/Acknowledgements.rtf",
}
LAYOUTS = {
    "driver": ("lib/" + LIBRARY, "licenses/metal-shader-converter",
               "msc-bundle.json", "bin/limen-msc-compile-worker"),
    "app": (APP_LIBRARY, "Contents/Resources/third-party/metal-shader-converter",
            "Contents/Resources/config/metal-shader-converter.json",
            "Contents/MacOS/limen-msc-compile-worker"),
}


class BundleError(RuntimeError):
    pass


def regular_file(path: Path) -> None:
    if not stat.S_ISREG(path.lstat().st_mode):
        raise BundleError(f"MSC payload must be a regular file, not a symlink: {path}")


def contained(root: Path, name: str) -> Path:
    """Reject symlink components inside a selected staging root."""
    path = root
    for component in Path(name).parts:
        path /= component
        if path.is_symlink():
            raise BundleError(f"MSC payload path contains a symlink: {path}")
    return path


def file_identity(path: Path) -> dict:
    regular_file(path)
    return {"size": path.stat().st_size, "sha256": msc_sdk.digest(path),
            "executable": bool(path.stat().st_mode & 0o111)}


def verify_identity(path: Path, expected: dict) -> None:
    if file_identity(path) != expected:
        raise BundleError(f"MSC checksum or executable-mode mismatch: {path}")


def verify_library(path: Path) -> dict:
    """The exception is a name, exact bytes, both slices, and Apple signature."""
    if path.name != LIBRARY:
        raise BundleError(f"not the Metal Shader Converter filename: {path}")
    expected = msc_sdk.pin()["files"]["lib/" + LIBRARY]
    verify_identity(path, expected)
    if sys.platform != "darwin" or platform.machine() != "arm64":
        raise BundleError("MSC signature qualification requires native ARM64 macOS")
    arch = msc_sdk.run(["/usr/bin/lipo", "-archs", str(path)])
    if sorted(arch["stdout"].split()) != ["arm64", "x86_64"]:
        raise BundleError(f"MSC architecture mismatch: {path}")
    signature = msc_sdk.run(["/usr/bin/codesign", "--verify", "--strict",
                             "--all-architectures", "-R", "=anchor apple", str(path)])
    # Detect a concurrent replacement during signature verification too.
    verify_identity(path, expected)
    return {"path": str(path),
            "sha256": expected["sha256"], "architectures": ["arm64", "x86_64"],
            "signature_requirement": "anchor apple", "checks": [arch, signature]}


def expected_record(layout: str) -> dict:
    library, licenses, record, worker = LAYOUTS[layout]
    pin = msc_sdk.pin()
    files = {library: pin["files"]["lib/" + LIBRARY]}
    files.update({licenses + "/" + name: pin["files"][source]
                  for name, source in LICENSES.items()})
    files[licenses + "/NOTICE"] = file_identity(NOTICE)
    return {"schema_version": 1,
            "release": pin["release"], "sdk_manifest_sha256": msc_sdk.digest(msc_sdk.MANIFEST),
            "layout": layout, "library": library, "worker": worker, "files": files}


def verify(root: Path, layout: str) -> dict:
    root = root.resolve(strict=True)
    expected = expected_record(layout)
    record_path = contained(root, LAYOUTS[layout][2])
    regular_file(record_path)
    if json.loads(record_path.read_text()) != expected:
        raise BundleError(f"MSC distribution record does not match the approved pin: {record_path}")
    for name, identity in expected["files"].items():
        verify_identity(contained(root, name), identity)
    library = verify_library(contained(root, expected["library"]))
    worker = contained(root, expected["worker"])
    regular_file(worker)
    if not worker.stat().st_mode & 0o111:
        raise BundleError(f"MSC compiler worker is not executable: {worker}")
    architectures = msc_sdk.run(["/usr/bin/lipo", "-archs", str(worker)])
    if architectures["stdout"].split() != ["arm64"]:
        raise BundleError(f"MSC compiler worker is not ARM64-only: {worker}")
    worker_signature = msc_sdk.run(["/usr/bin/codesign", "--verify", "--strict", str(worker)])
    return {"verified": True, "root": str(root), "layout": layout, "library": library,
            "record": expected, "worker": {"path": str(worker),
            "checks": [architectures, worker_signature]}}


def _stage(sources: dict[str, Path], root: Path, layout: str) -> dict:
    root = root.resolve(strict=True)
    expected = expected_record(layout)
    record_path = contained(root, LAYOUTS[layout][2])
    destinations = [contained(root, name) for name in expected["files"]] + [record_path]
    # Never replace a prior build, including a partial or corrupt distribution.
    for destination in destinations:
        if destination.exists() or destination.is_symlink():
            raise BundleError(f"refusing to overwrite MSC payload: {destination}")
    for name, identity in expected["files"].items():
        verify_identity(sources[name], identity)
    verify_library(sources[expected["library"]])
    for name, source in sources.items():
        destination = contained(root, name)
        destination.parent.mkdir(parents=True, exist_ok=True)
        msc_sdk.run(["/usr/bin/ditto", "--rsrc", "--extattr", str(source), str(destination)])
    record_path.parent.mkdir(parents=True, exist_ok=True)
    # Exclusive creation keeps the manifest from silently replacing another run.
    with record_path.open("x") as stream:
        json.dump(expected, stream, indent=2, sort_keys=True)
        stream.write("\n")
    return verify(root, layout)


def stage_driver(sdk: Path, root: Path) -> dict:
    # The SDK verifier owns acquisition and pinning. Distribution has no SDK CLI.
    msc_sdk.verify(sdk)
    sdk = sdk.resolve(strict=True)
    library, licenses, _, _ = LAYOUTS["driver"]
    sources = {library: sdk / "lib" / LIBRARY,
               licenses + "/NOTICE": NOTICE}
    sources.update({licenses + "/" + name: sdk / source
                    for name, source in LICENSES.items()})
    return _stage(sources, root, "driver")


def stage_app(driver: Path, app: Path) -> dict:
    verify(driver, "driver")
    driver = driver.resolve(strict=True)
    old = expected_record("driver")
    new = expected_record("app")
    sources = {new["library"]: driver / old["library"]}
    old_licenses = LAYOUTS["driver"][1]
    new_licenses = LAYOUTS["app"][1]
    sources.update({new_licenses + "/" + name: driver / old_licenses / name
                    for name in (*LICENSES, "NOTICE")})
    return _stage(sources, app, "app")


def driver_enabled(root: Path) -> bool:
    # An old MSC-enabled output must fail, not silently become an MSL-only app.
    markers = [root / name for name in (LAYOUTS["driver"][0], LAYOUTS["driver"][2],
                                       LAYOUTS["driver"][3])]
    lock = root / "build.lock"
    enabled = any(path.exists() or path.is_symlink() for path in markers)
    if lock.is_file():
        enabled |= any(line.startswith("msc_sdk_manifest_sha256=")
                       for line in lock.read_text().splitlines())
    if enabled:
        verify(root, "driver")
    return enabled


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    stage = commands.add_parser("stage-driver")
    stage.add_argument("--sdk", default="pinned")
    stage.add_argument("--root", type=Path, required=True)
    app = commands.add_parser("stage-app")
    app.add_argument("--driver", type=Path, required=True)
    app.add_argument("--app", type=Path, required=True)
    check = commands.add_parser("verify")
    check.add_argument("--root", type=Path, required=True)
    check.add_argument("--layout", choices=LAYOUTS, required=True)
    library = commands.add_parser("verify-library")
    library.add_argument("path", type=Path)
    enabled = commands.add_parser("enabled")
    enabled.add_argument("--driver", type=Path, required=True)
    args = parser.parse_args()
    try:
        if args.command == "stage-driver":
            sdk = msc_sdk.stable_path() if args.sdk == "pinned" else Path(args.sdk)
            result = stage_driver(sdk, args.root)
        elif args.command == "stage-app":
            result = stage_app(args.driver, args.app)
        elif args.command == "verify":
            result = verify(args.root, args.layout)
        elif args.command == "verify-library":
            result = verify_library(args.path)
        else:
            print(int(driver_enabled(args.driver)))
            return
        print(json.dumps(result, indent=2, sort_keys=True))
    except (BundleError, msc_sdk.SDKError, OSError, ValueError,
            subprocess.TimeoutExpired) as error:
        parser.exit(1, f"MSC bundle: {error}\n")


if __name__ == "__main__":
    main()
