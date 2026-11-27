"""Resolver, integrity, architecture, and relocation tests for ext4-tools."""

from __future__ import annotations

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


TOOLS = Path(__file__).resolve().parents[1]
ROOT = TOOLS.parent
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

import build_ext4_tools  # noqa: E402
import ext4_image  # noqa: E402
import ext4_tools  # noqa: E402


def make_executable(path: Path, content: bytes = b"tool") -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(content)
    path.chmod(0o755)


class Ext4ToolsResolverTests(unittest.TestCase):
    def test_resolver_chooses_explicit_bundled_runtime(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            expected = root / "bin/e2fsck"
            make_executable(expected)
            self.assertEqual(
                ext4_tools.e2fsck_path(runtime_root=root, environment={}),
                expected.resolve(),
            )

    def test_environment_runtime_root_is_honored(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            expected = root / "bin/e2fsck"
            make_executable(expected)
            env = {ext4_tools.RUNTIME_ROOT_ENV: str(root)}
            self.assertEqual(ext4_tools.e2fsck_path(environment=env), expected.resolve())

    def test_missing_explicit_runtime_fails_without_homebrew_fallback(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / "missing"
            env = {
                ext4_tools.RUNTIME_ROOT_ENV: str(root),
                ext4_tools.ALLOW_HOMEBREW_FALLBACK_ENV: "1",
            }
            with self.assertRaisesRegex(ext4_tools.Ext4ToolsError, "configured Limen"):
                ext4_tools.e2fsck_path(environment=env)

    def test_homebrew_fallback_is_development_only_and_explicit(self):
        with tempfile.TemporaryDirectory() as directory:
            fallback_root = Path(directory)
            fallback = fallback_root / "e2fsck"
            make_executable(fallback)
            missing_default = Path(directory) / "missing-runtime"
            with (
                mock.patch.object(ext4_tools, "DEFAULT_RUNTIME_ROOT", missing_default),
                mock.patch.object(ext4_tools, "DEVELOPMENT_HOMEBREW_ROOT", fallback_root),
            ):
                with self.assertRaisesRegex(ext4_tools.Ext4ToolsError, "run `scripts/build"):
                    ext4_tools.e2fsck_path(environment={})
                self.assertEqual(
                    ext4_tools.e2fsck_path(
                        environment={ext4_tools.ALLOW_HOMEBREW_FALLBACK_ENV: "1"}
                    ),
                    fallback,
                )

    def test_app_bundle_contract_is_fixed_and_cache_independent(self):
        app = Path("/Applications/Limen.app")
        self.assertEqual(
            ext4_tools.app_bundle_e2fsck(app),
            app / "Contents/Resources/ext4-tools/bin/e2fsck",
        )

    def test_ext4_image_wraps_missing_runtime_as_policy_error(self):
        with (
            mock.patch.object(
                ext4_tools,
                "DEFAULT_RUNTIME_ROOT",
                Path("/definitely/not/an/limen/runtime"),
            ),
            mock.patch.object(ext4_image, "e2fsck_path", side_effect=ext4_tools.Ext4ToolsError("missing")),
        ):
            with self.assertRaisesRegex(ext4_image.Ext4ImageError, "missing"):
                ext4_image.read_only_check(Path("/tmp/disposable.ext4"))

    def test_no_python_module_hardcodes_homebrew_e2fsck_executable(self):
        forbidden = "/opt/homebrew/opt/e2fsprogs/sbin" + "/e2fsck"
        offenders = []
        for path in sorted(TOOLS.glob("*.py")):
            if forbidden in path.read_text(encoding="utf-8"):
                offenders.append(path.name)
        self.assertEqual(offenders, [])


class Ext4ToolsIntegrityTests(unittest.TestCase):
    def test_checksum_validation_detects_tampering(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            artifact = root / "bin/e2fsck"
            make_executable(artifact, b"original")
            digest = ext4_tools.sha256_file(artifact)
            (root / "artifacts.sha256").write_text(
                f"{digest}  bin/e2fsck\n", encoding="utf-8"
            )
            self.assertEqual(
                ext4_tools.verify_artifact_checksums(root),
                {Path("bin/e2fsck"): digest},
            )
            artifact.write_bytes(b"tampered")
            with self.assertRaisesRegex(ext4_tools.Ext4ToolsError, "checksum mismatch"):
                ext4_tools.verify_artifact_checksums(root)

    def test_checksum_manifest_rejects_escape_and_non_hex_digest(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "artifacts.sha256").write_text(
                f"{'z' * 64}  ../escape\n", encoding="utf-8"
            )
            with self.assertRaisesRegex(ext4_tools.Ext4ToolsError, "unsafe checksum"):
                ext4_tools.load_artifact_checksums(root)


class Ext4ToolsLockTests(unittest.TestCase):
    def test_lock_shipping_list_matches_app_bundle(self):
        script = (ROOT / "scripts/build-macos-app").read_text(encoding="utf-8")
        bundled = re.findall(r'^cp "\$\w+" "\$resources/ext4-tools/bin/([\w-]+)"$', script, re.M)
        self.assertIn("e2fsck", bundled)
        lock = build_ext4_tools.load_lock()
        self.assertEqual(sorted(bundled), sorted(lock["tools"]["shipping"]))

    def test_provenance_classification_follows_lock(self):
        lock = build_ext4_tools.load_lock()
        classes = build_ext4_tools.tool_classification(lock)
        self.assertEqual(sorted(name for name, kind in classes.items() if kind == "shipping"),
                         sorted(lock["tools"]["shipping"]))
        self.assertEqual(sorted(classes), sorted(path.name for path in build_ext4_tools.STAGED_TOOLS))

    def test_lock_must_list_each_staged_tool_once(self):
        for tools in ({"shipping": ["e2fsck", "e2image"], "development": ["mke2fs", "resize2fs"]},
                      {"shipping": ["e2fsck", "e2image", "debugfs"],
                       "development": ["mke2fs", "debugfs", "resize2fs"]}):
            with self.assertRaises(build_ext4_tools.BuildError):
                build_ext4_tools.tool_classification({"tools": tools})


BUNDLED = ext4_tools.DEFAULT_RUNTIME_ROOT
BUNDLED_E2FSCK = BUNDLED / "bin/e2fsck"
BUNDLED_MKE2FS = BUNDLED / "dev-bin/mke2fs"


@unittest.skipUnless(
    sys.platform == "darwin" and BUNDLED_E2FSCK.is_file() and BUNDLED_MKE2FS.is_file(),
    "requires scripts/build-ext4-tools-host",
)
class Ext4ToolsBuiltRuntimeTests(unittest.TestCase):
    def test_staged_runtime_checksums_architecture_and_dependencies(self):
        reports = ext4_tools.verify_macho_runtime(BUNDLED)
        self.assertIn(Path("bin/e2fsck"), reports)
        self.assertEqual(ext4_tools.macho_architectures(BUNDLED_E2FSCK), ("arm64",))
        for dependencies in reports.values():
            self.assertNotEqual(dependencies, ())
            for dependency in dependencies:
                self.assertFalse(dependency.startswith("/opt/homebrew/"))
                self.assertFalse(dependency.startswith("/usr/local/"))

    def test_provenance_matches_pinned_upstream_and_app_contract(self):
        data = json.loads((BUNDLED / "provenance.json").read_text(encoding="utf-8"))
        self.assertEqual(data["upstream"]["version"], "1.47.4")
        self.assertEqual(
            data["upstream"]["commit"],
            "7ee1d505ef3b37831215f490411f346fe57e9053",
        )
        self.assertEqual(
            data["source_sha256"],
            "fd5bf388cbdbe006a3d3b318d983b2948382440acc85a87f1e7d108653e8db0b",
        )
        self.assertEqual(data["app_bundle_resource"], "Contents/Resources/ext4-tools")
        shipping = [entry for entry in data["files"] if entry["classification"] == "shipping"]
        self.assertEqual([entry["path"] for entry in shipping],
                         ["bin/e2fsck", "bin/e2image", "dev-bin/debugfs"])

    def test_relocated_runtime_checks_disposable_ext4(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            relocated = root / "moved/ext4-tools"
            shutil.copytree(BUNDLED, relocated)
            image = root / "runtime.ext4"
            with image.open("wb") as stream:
                stream.truncate(32 * 1024 * 1024)
            subprocess.run(
                [str(relocated / "dev-bin/mke2fs"), "-q", "-F", "-t", "ext4", str(image)],
                check=True,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=30,
            )
            result = ext4_image.read_only_check(
                image,
                e2fsck=relocated / "bin/e2fsck",
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_default_resolver_uses_built_e2fsck_for_real_disposable_image(self):
        with tempfile.TemporaryDirectory() as directory:
            image = Path(directory) / "runtime.ext4"
            with image.open("wb") as stream:
                stream.truncate(32 * 1024 * 1024)
            subprocess.run(
                [str(BUNDLED_MKE2FS), "-q", "-F", "-t", "ext4", str(image)],
                check=True,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=30,
            )
            self.assertEqual(ext4_tools.e2fsck_path(), BUNDLED_E2FSCK)
            result = ext4_image.read_only_check(image)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
