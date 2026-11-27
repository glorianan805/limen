from __future__ import annotations

import hashlib
import json
from pathlib import Path
import shutil
import tempfile
import unittest
from unittest import mock

from tools import msc_bundle as bundle
from tools import msc_sdk


class ConverterBundleTests(unittest.TestCase):
    """Portable negative controls; real Apple signature proof is a Mac fixture."""

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="limen-msc-bundle-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.sdk = self.root / "sdk"
        self.sdk.mkdir()
        payloads = {"lib/" + bundle.LIBRARY: b"\xca\xfe\xba\xbe" + b"pinned-converter"}
        payloads.update({source: source.encode() for source in bundle.LICENSES.values()})
        self.pin = {"schema_version": 1, "release": "fixture", "files": {}}
        for name, data in payloads.items():
            path = self.sdk / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
            executable = name.startswith("lib/")
            path.chmod(0o755 if executable else 0o644)
            self.pin["files"][name] = {"sha256": hashlib.sha256(data).hexdigest(),
                                      "size": len(data), "executable": executable}
        self.manifest = self.root / "pin.json"
        self.manifest.write_text(json.dumps(self.pin))
        self.notice = self.root / "NOTICE"
        self.notice.write_text("fixture third-party notice\n")
        self.driver = self.root / "driver"
        self.worker(self.driver, "driver")
        self.app = self.root / "Limen.app"
        self.worker(self.app, "app")
        for target, value in (
            ("tools.msc_sdk.pin", lambda: self.pin),
            ("tools.msc_sdk.MANIFEST", self.manifest),
            ("tools.msc_sdk.verify", mock.Mock(return_value={"verified": True})),
            ("tools.msc_bundle.NOTICE", self.notice),
            ("tools.msc_bundle.sys.platform", "darwin"),
            ("tools.msc_bundle.platform.machine", lambda: "arm64"),
        ):
            patch = mock.patch(target, value)
            patch.start()
            self.addCleanup(patch.stop)
        self.commands = []
        patch = mock.patch("tools.msc_sdk.run", side_effect=self.run_command)
        patch.start()
        self.addCleanup(patch.stop)

    def worker(self, root, layout):
        path = root / bundle.LAYOUTS[layout][3]
        path.parent.mkdir(parents=True)
        path.write_bytes(b"arm64-worker-fixture")
        path.chmod(0o755)

    def run_command(self, command):
        self.commands.append(command)
        output = ""
        if command[0] == "/usr/bin/ditto":
            shutil.copy2(command[-2], command[-1])
        elif command[0] == "/usr/bin/lipo":
            output = "x86_64 arm64\n" if command[-1].endswith(bundle.LIBRARY) else "arm64\n"
        elif command[0] != "/usr/bin/codesign":
            self.fail(f"unexpected command: {command}")
        return {"command": command, "stdout": output, "stderr": ""}

    def test_distribution_keeps_exact_payload_and_does_not_copy_sdk_cli(self):
        result = bundle.stage_driver(self.sdk, self.driver)
        self.assertTrue(result["verified"])
        self.assertEqual(set(result["record"]["files"]), {
            "lib/" + bundle.LIBRARY,
            *("licenses/metal-shader-converter/" + name
              for name in (*bundle.LICENSES, "NOTICE")),
        })
        self.assertFalse((self.driver / "bin/metal-shaderconverter").exists())
        self.assertTrue(bundle.driver_enabled(self.driver))
        bundle.stage_app(self.driver, self.app)
        self.assertEqual(msc_sdk.digest(self.sdk / "lib" / bundle.LIBRARY),
                         msc_sdk.digest(self.app / bundle.APP_LIBRARY))
        self.assertTrue(any("--all-architectures" in command and "=anchor apple" in command
                            for command in self.commands))
        self.assertFalse(any("--sign" in command or "-thin" in command
                             for command in self.commands))

    def test_rejects_wrong_bytes_before_any_copy_or_signature_command(self):
        (self.sdk / "lib" / bundle.LIBRARY).write_bytes(b"replacement")
        with self.assertRaisesRegex(bundle.BundleError, "checksum"):
            bundle.stage_driver(self.sdk, self.driver)
        self.assertEqual(self.commands, [])

    def test_rejects_library_symlink(self):
        path = self.sdk / "lib" / bundle.LIBRARY
        other = path.with_suffix(".original")
        path.rename(other)
        path.symlink_to(other.name)
        with self.assertRaisesRegex(bundle.BundleError, "regular file"):
            bundle.stage_driver(self.sdk, self.driver)

    def test_rejects_wrong_filename(self):
        with self.assertRaisesRegex(bundle.BundleError, "filename"):
            bundle.verify_library(self.sdk / "lib/other.dylib")

    def test_rejects_thinned_architectures(self):
        with mock.patch("tools.msc_sdk.run", return_value={"stdout": "arm64\n"}):
            with self.assertRaisesRegex(bundle.BundleError, "architecture mismatch"):
                bundle.verify_library(self.sdk / "lib" / bundle.LIBRARY)

    def test_rejects_invalid_apple_signature(self):
        def invalid(command):
            if command[0] == "/usr/bin/codesign":
                raise msc_sdk.SDKError("Apple signature invalid")
            return self.run_command(command)
        with mock.patch("tools.msc_sdk.run", side_effect=invalid):
            with self.assertRaisesRegex(msc_sdk.SDKError, "signature invalid"):
                bundle.verify_library(self.sdk / "lib" / bundle.LIBRARY)

    def test_rejects_non_native_qualification(self):
        with mock.patch("tools.msc_bundle.platform.machine", return_value="x86_64"):
            with self.assertRaisesRegex(bundle.BundleError, "native ARM64"):
                bundle.verify_library(self.sdk / "lib" / bundle.LIBRARY)

    def test_rejects_destination_symlink_without_writing_outside(self):
        outside = self.root / "outside"
        outside.mkdir()
        (self.driver / "lib").symlink_to(outside)
        with self.assertRaisesRegex(bundle.BundleError, "symlink"):
            bundle.stage_driver(self.sdk, self.driver)
        self.assertEqual(list(outside.iterdir()), [])

    def test_never_replaces_an_existing_distribution(self):
        bundle.stage_driver(self.sdk, self.driver)
        with self.assertRaisesRegex(bundle.BundleError, "overwrite"):
            bundle.stage_driver(self.sdk, self.driver)

    def test_missing_and_modified_licence_fail(self):
        bundle.stage_driver(self.sdk, self.driver)
        licence = self.driver / "licenses/metal-shader-converter/LICENSE-EA1844.txt"
        licence.write_bytes(b"incorrect")
        with self.assertRaisesRegex(bundle.BundleError, "checksum"):
            bundle.verify(self.driver, "driver")
        licence.unlink()
        with self.assertRaises(FileNotFoundError):
            bundle.verify(self.driver, "driver")

    def test_modified_manifest_is_not_trusted(self):
        bundle.stage_driver(self.sdk, self.driver)
        (self.driver / "msc-bundle.json").write_text("{}")
        with self.assertRaisesRegex(bundle.BundleError, "record"):
            bundle.verify(self.driver, "driver")

    def test_missing_worker_fails(self):
        bundle.stage_driver(self.sdk, self.driver)
        (self.driver / bundle.LAYOUTS["driver"][3]).unlink()
        with self.assertRaises(FileNotFoundError):
            bundle.verify(self.driver, "driver")

    def test_old_msc_output_cannot_be_silently_omitted(self):
        with self.assertRaises(FileNotFoundError):
            bundle.driver_enabled(self.driver)
        (self.driver / bundle.LAYOUTS["driver"][3]).unlink()
        (self.driver / "build.lock").write_text("msc_sdk_manifest_sha256=previous\n")
        with self.assertRaises(FileNotFoundError):
            bundle.driver_enabled(self.driver)

    def test_plain_driver_does_not_require_the_sdk(self):
        empty = self.root / "plain-driver"
        empty.mkdir()
        self.assertFalse(bundle.driver_enabled(empty))


if __name__ == "__main__":
    unittest.main()
