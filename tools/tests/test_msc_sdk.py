#!/usr/bin/env python3
"""Integration controls for the real approved SDK, without a GPU or VM."""
import argparse
import hashlib
import importlib.util
import json
from pathlib import Path
import shutil
import tempfile


ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("msc_sdk", ROOT / "tools/msc_sdk.py")
sdk = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sdk)


def identities(directory):
    return {str(p.relative_to(directory)): (p.stat().st_ino, p.stat().st_mtime_ns,
                                           sdk.digest(p))
            for p in sorted(directory.rglob("*")) if p.is_file()}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.output.exists():
        parser.error("output already exists")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    source = args.source.resolve()
    baseline = identities(source)
    results = []

    def check(name, function):
        function()
        results.append({"case": name, "passed": True})

    def reject(function, fragment):
        try:
            function()
        except sdk.SDKError as error:
            assert fragment in str(error), str(error)
        else:
            raise AssertionError("invalid SDK was accepted")

    # These are owned test copies. No original binary is modified; tampering
    # uses one public header or an extra text file, never the converter dylib.
    with tempfile.TemporaryDirectory(prefix="limen-msc-sdk-e1-") as name:
        temporary = Path(name).resolve()
        candidate = temporary / "input"
        destination = temporary / "stable pin"
        sdk.run(["/usr/bin/ditto", "--rsrc", "--extattr", str(source), str(candidate)])
        check("approved source and Apple signatures", lambda: sdk.verify(candidate))

        def first_install():
            assert sdk.install(candidate, destination)["action"] == "installed"
            for relative in sdk.pin()["files"]:
                copied, original = destination / relative, candidate / relative
                assert not copied.is_symlink()
                assert copied.stat().st_ino != original.stat().st_ino
                assert sdk.digest(copied) == sdk.digest(original)
        check("independent complete verified install", first_install)

        def idempotent():
            before = identities(destination)
            assert sdk.install(candidate, destination)["action"] == "verified-existing"
            assert identities(destination) == before
        check("repeat install leaves existing bytes and inodes unchanged", idempotent)

        header = "include/metal_irconverter/ir_version.h"
        original_header = (candidate / header).read_bytes()
        (candidate / header).write_bytes(original_header + b"\n/* E1 rejection control */\n")
        check("tampered source rejected even when destination is valid",
              lambda: reject(lambda: sdk.install(candidate, destination), "checksum mismatch"))
        assert all(sdk.digest(destination / p) == sdk.digest(source / p)
                   for p in sdk.pin()["files"])
        (candidate / header).write_bytes(original_header)

        (destination / header).write_bytes(original_header + b"\n/* do not repair silently */\n")
        bad = identities(destination)
        check("tampered destination refused without replacement",
              lambda: reject(lambda: sdk.install(candidate, destination), "checksum mismatch"))
        assert identities(destination) == bad
        (destination / header).write_bytes(original_header)

        (candidate / header).unlink()
        check("missing build input rejected",
              lambda: reject(lambda: sdk.verify(candidate), "file set mismatch"))
        (candidate / header).symlink_to(source / header)
        check("symlinked input rejected",
              lambda: reject(lambda: sdk.verify(candidate), "symlink"))
        (candidate / header).unlink()
        shutil.copy2(source / header, candidate / header)

        extra = candidate / "include/metal_irconverter/unpinned.h"
        extra.write_text("/* unpinned include shadowing control */\n")
        check("additional include rejected",
              lambda: reject(lambda: sdk.verify(candidate), "unexpected"))
        extra.unlink()
        check("source valid again after controls", lambda: sdk.verify(candidate))

        outside = temporary / "not-a-destination"
        outside.mkdir()
        redirected = temporary / "redirected-parent"
        redirected.symlink_to(outside, target_is_directory=True)
        check("redirected destination parent rejected before creating directories",
              lambda: reject(lambda: sdk.install(candidate, redirected / "new" / "pin"),
                             "must not contain symlinks"))
        assert not (outside / "new").exists()

    assert identities(source) == baseline
    report = {"passed": True, "gpu_work": False, "vm_started": False,
              "cases": len(results), "results": results,
              "original_source_unchanged": True, "source": str(source),
              "owned_temporary_copies_removed": True,
              "source_sha256": {str(p.relative_to(ROOT)): hashlib.sha256(p.read_bytes()).hexdigest()
                                for p in (ROOT / "tools/msc_sdk.py", Path(__file__),
                                          ROOT / "config/metal-shader-converter.json")}}
    args.output.write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report))


if __name__ == "__main__":
    main()
