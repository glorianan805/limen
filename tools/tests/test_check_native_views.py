"""CPU checks of the isolated native-view fixture; no native UI is started."""
from importlib.machinery import SourceFileLoader
from importlib.util import module_from_spec, spec_from_loader
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
LOADER = SourceFileLoader("native_view_fixture", str(ROOT / "tools/check_native_views.py"))
MODULE = module_from_spec(spec_from_loader(LOADER.name, LOADER))
LOADER.exec_module(MODULE)


class NativeViewFixtureTests(unittest.TestCase):
    def test_resources_are_inert_and_runtime_download_is_impossible(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            executable = MODULE.create_fixture(root, ROOT / "config/graphics-catalogue.toml")
            contents = executable.parents[1]
            for relative in MODULE.INERT_PATHS:
                path = contents / relative
                self.assertFalse(path.is_symlink())
                self.assertFalse(os.access(path, os.X_OK))
                self.assertEqual(path.read_text(), "inert native-view fixture\n")
            self.assertEqual(
                (contents / "Resources/config/graphics-catalogue.toml").read_bytes(),
                (ROOT / "config/graphics-catalogue.toml").read_bytes(),
            )
            requirement = json.loads(
                (contents / "Resources/config/runtime-requirement.json").read_text())
            self.assertEqual(requirement["package_url"], (root / "missing-runtime.tar.zst").resolve().as_uri())
            self.assertFalse((root / "missing-runtime.tar.zst").exists())
            self.assertEqual(list(root.rglob("*.ext4")), [])
            recovery = contents / "Resources/ext4-tools/bin/e2fsck"
            self.assertEqual(subprocess.run([str(recovery)], check=False).returncode, 97)

    def test_failed_check_returns_status_and_removes_temporary_resources(self):
        seen = []
        def invoke(command, **kwargs):
            seen.append(Path(command[2]))
            self.assertEqual(command[1], "--offscreen-ui-check")
            self.assertEqual(len(command), 3)
            self.assertEqual(kwargs, {"check": False, "timeout": 90})
            self.assertTrue(seen[-1].is_file())
            return subprocess.CompletedProcess(command, 9)
        with patch.object(MODULE.sys, "platform", "darwin"), \
             patch.object(MODULE.subprocess, "run", side_effect=invoke):
            status = MODULE.run_check(Path(__file__), ROOT / "config/graphics-catalogue.toml")
        self.assertEqual(status, 9)
        self.assertFalse(seen[0].exists())

    def test_timeout_also_removes_temporary_resources(self):
        seen = []
        def invoke(command, **kwargs):
            seen.append(Path(command[2]))
            raise subprocess.TimeoutExpired(command, kwargs["timeout"])
        with patch.object(MODULE.sys, "platform", "darwin"), \
             patch.object(MODULE.subprocess, "run", side_effect=invoke):
            with self.assertRaises(subprocess.TimeoutExpired):
                MODULE.run_check(Path(__file__), ROOT / "config/graphics-catalogue.toml")
        self.assertFalse(seen[0].exists())

    def test_other_hosts_cannot_start_native_check(self):
        with patch.object(MODULE.sys, "platform", "linux"), \
             patch.object(MODULE.subprocess, "run") as run:
            with self.assertRaisesRegex(RuntimeError, "require macOS"):
                MODULE.run_check(Path(__file__), ROOT / "config/graphics-catalogue.toml")
            run.assert_not_called()


if __name__ == "__main__":
    unittest.main()
