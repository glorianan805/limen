
try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import importlib.machinery
import importlib.util
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / 'guest/runtime/limen-steam-observer'
loader = importlib.machinery.SourceFileLoader('steam_observer', str(SCRIPT))
observer = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
loader.exec_module(observer)


class SteamObserverTests(unittest.TestCase):
    def test_native_exit_cleans_helpers_but_updater_42_keeps_its_restart_contract(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            native = root / 'steamrtarm64/steam'
            native.parent.mkdir()
            proc = root / 'proc'
            proc.mkdir()
            for status in (0, 17, 42):
                native.write_text('#!/bin/sh\nexit ' + str(status) + '\n')
                native.chmod(0o755)
                with patch.object(observer, 'stop_helpers', return_value=True) as cleanup:
                    self.assertEqual(observer.observe([str(native)], proc=proc,
                        route_notifications=SimpleNamespace(poll=lambda: None)), status)
                self.assertEqual(cleanup.call_count, 0 if status == 42 else 1)

    def test_only_the_x86_tool_without_rootfs_needs_notice(self):
        with tempfile.TemporaryDirectory() as directory:
            rootfs = Path(directory) / 'absent'
            self.assertTrue(observer.needs_rootfs('/Steam/steamapps/common/FEX-Emu/fex-compat-tool run', rootfs))
            self.assertFalse(observer.needs_rootfs('/opt/limen/steam-compat/proton', rootfs))
            self.assertFalse(observer.needs_rootfs('Proton 11 (ARM64)', rootfs))
            self.assertTrue(observer.needs_rootfs("AppID 123 adding PID 12 '/Steam/FEX-Emu'/fex-compat-tool", rootfs))
            provider = Path(directory) / 'provider'
            (provider / 'usr/lib').mkdir(parents=True)
            (provider / 'usr/lib/ld-linux-x86-64.so.2').touch()
            (provider / 'graphics_provider.json').write_text('{}')
            self.assertFalse(observer.needs_rootfs('STEAM_COMPAT_GRAPHICS_PROVIDER=' + str(provider / 'graphics_provider.json') + ' /FEX-Emu/fex-compat-tool', rootfs))
            rootfs.mkdir()
            self.assertTrue(observer.needs_rootfs('/FEX-Emu/fex-compat-tool', rootfs))
            (rootfs / 'lib64').mkdir()
            (rootfs / 'lib64/ld-linux-x86-64.so.2').touch()
            self.assertFalse(observer.needs_rootfs('/FEX-Emu/fex-compat-tool', rootfs))

    def test_native_exit_status_is_preserved_without_relaunch(self):
        with tempfile.TemporaryDirectory() as directory:
            for status in (0, 17, 42, 143):
                with self.subTest(status=status):
                    client = ("import os,signal; os.kill(os.getpid(), signal.SIGTERM)" if status == 143
                              else "print('one client'); raise SystemExit(" + str(status) + ")")
                    code = ("import runpy; from pathlib import Path; m=runpy.run_path(" + repr(str(SCRIPT)) + "); "
                            "raise SystemExit(m['observe']([" + repr(sys.executable) + ", '-c', "
                            + repr(client)
                            + "], proc=Path(" + repr(directory) + ")))")
                    result = subprocess.run([sys.executable, '-c', code],
                                            capture_output=True, text=True, timeout=5)
                    self.assertEqual(result.returncode, status, result.stderr)
                    self.assertEqual(result.stdout.count('one client'), 0 if status == 143 else 1)
                    self.assertEqual(result.stderr.count('LIMEN_STEAM_OBSERVER_STARTED:'), 1)
                    self.assertIn(':status=' + str(status) + ':', result.stderr)

    def test_output_eof_does_not_end_the_client_early(self):
        with tempfile.TemporaryDirectory() as directory:
            proof = Path(directory) / 'client-finished'
            client = ("import os,time; from pathlib import Path; os.close(1); os.close(2); "
                      "time.sleep(0.2); Path(" + repr(str(proof)) + ").write_text('finished'); raise SystemExit(17)")
            code = ("import runpy; from pathlib import Path; m=runpy.run_path(" + repr(str(SCRIPT)) + "); "
                    "raise SystemExit(m['observe']([" + repr(sys.executable) + ", '-c', "
                    + repr(client) + "], proc=Path(" + repr(directory) + ")))")
            result = subprocess.run([sys.executable, '-c', code],
                                    capture_output=True, text=True, timeout=5)
            self.assertEqual(result.returncode, 17, result.stderr)
            self.assertEqual(proof.read_text(), 'finished')

    def test_surviving_helper_cannot_hold_native_client_exit_open(self):
        with tempfile.TemporaryDirectory() as directory:
            # This private child inherits the client's output pipe, as CEF
            # helpers do. The observer must return before it closes that pipe.
            client = "import os,time; pid=os.fork(); time.sleep(4) if pid == 0 else None; os._exit(0)"
            code = ("import runpy; from pathlib import Path; m=runpy.run_path(" + repr(str(SCRIPT)) + "); "
                    "raise SystemExit(m['observe']([" + repr(sys.executable) + ", '-c', "
                    + repr(client) + "], proc=Path(" + repr(directory) + ")))")
            started = time.monotonic()
            result = subprocess.run([sys.executable, '-c', code],
                                    capture_output=True, text=True, timeout=5)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertLess(time.monotonic() - started, 3)
            self.assertIn(':status=0:', result.stderr)

    def test_fast_exit_is_detected_from_output_and_status_is_preserved(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            proof = root / 'notice'
            # Run the real supervisor; the launch can exit before proc polling.
            code = ("import runpy; from pathlib import Path; m=runpy.run_path(" + repr(str(SCRIPT)) + "); "
                    "raise SystemExit(m['observe']([" + repr(sys.executable) + ", '-c', "
                    "\"print(\\\"AppID 123 adding PID 12 '/Steam/FEX-Emu'/fex-compat-tool run\\\", flush=True); raise SystemExit(7)\"], "
                    "notice=lambda: Path(" + repr(str(proof)) + ").write_text('shown'), proc=Path(" + repr(directory) + "), "
                    "rootfs=Path(" + repr(str(root / 'missing')) + ")))" )
            result = subprocess.run([sys.executable, '-c', code], capture_output=True, text=True, timeout=5)
            self.assertEqual(result.returncode, 7, result.stderr)
            self.assertEqual(proof.read_text(), 'shown')
            self.assertEqual(result.stdout.count('LIMEN_STEAM_TOOL_UNAVAILABLE'), 1)


if __name__ == '__main__':
    unittest.main()
