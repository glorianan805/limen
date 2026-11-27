"""PID 1 must survive errors and a poweroff applet that returns."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

from pathlib import Path
import subprocess
import unittest

INIT = Path(__file__).resolve().parents[2] / 'guest/runtime/limen-runtime-init'


class InitFailureTests(unittest.TestCase):
    def test_guard_is_installed_before_the_first_fallible_mount(self):
        source = INIT.read_text()
        self.assertIn("trap 'runtime_init_exit $?' EXIT", source)
        self.assertLess(source.index("trap 'runtime_init_exit"), source.index('mount -o remount,rw /'))

    def test_poweroff_return_cannot_reach_exit_or_skip_readonly(self):
        source = INIT.read_text()
        self.assertIn('runtime_poweroff() {', source)
        helper = source.split('runtime_poweroff() {', 1)[1].split('\n}\n', 1)[0]
        helper = helper.replace('/bin/busybox poweroff -f', 'mock_poweroff')
        script = '''
set -eu
attempt=0
sync() { :; }
mount() { echo readonly; }
mock_poweroff() { attempt=$((attempt + 1)); echo poweroff; return 1; }
sleep() { if test "$attempt" -ge 2; then exit 0; fi; }
runtime_poweroff() {
''' + helper + '''
}
runtime_poweroff
echo BUG_RETURNED
'''
        result = subprocess.run(['sh'], input=script, text=True, capture_output=True, timeout=5)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertNotIn('BUG_RETURNED', result.stdout)
        self.assertIn('readonly', result.stdout)
        self.assertEqual(result.stdout.count('poweroff\n'), 2)
        self.assertIn('LIMEN_RUNTIME_POWEROFF_RETURNED', result.stdout)

    def test_errexit_uses_guard_and_preserves_exit_status(self):
        source = INIT.read_text().split('# The bootstrap initramfs', 1)[0]
        source = source.replace('"$$" != 1', '1 != 1')
        source = source.replace('/proc/self/stat', '/nonexistent-init-test-proc-stat')
        script = source + '''
runtime_poweroff() { echo guarded_poweroff; exit 0; }
sh -c 'exit 2'
echo BUG_RETURNED
'''
        result = subprocess.run(['sh'], input=script, text=True, capture_output=True, timeout=5)
        self.assertNotIn('BUG_RETURNED', result.stdout)
        self.assertIn('LIMEN_RUNTIME_INIT_FAILED:exit=2', result.stdout)
        self.assertIn('guarded_poweroff', result.stdout)


if __name__ == '__main__':
    unittest.main()
