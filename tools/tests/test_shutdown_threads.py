"""Run production teardown with a zombie leader whose worker still owns files."""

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
import tempfile
import unittest

INIT = Path(__file__).resolve().parents[2] / "guest/runtime/limen-runtime-init"


class DesktopThreadShutdownTests(unittest.TestCase):
    def test_readonly_transition_waits_for_delayed_kernel_writers(self):
        source = INIT.read_text().split("remount_runtime_readonly() {", 1)[1].split(
            "\n}\n", 1)[0] + "\n}\n"
        script = '''
attempt=0
sync() { :; }
sleep() { :; }
ps() { :; }
mount() { attempt=$((attempt + 1)); test "$attempt" -ge 3; }
remount_runtime_readonly() {
''' + source + '''
remount_runtime_readonly
test "$attempt" = 3
'''
        result = subprocess.run(["sh", "-eu"], input=script, text=True,
                                capture_output=True, timeout=5)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("LIMEN_RUNTIME_ROOT_WAITING", result.stdout)

    def test_zombie_leader_does_not_hide_a_live_worker(self):
        source = INIT.read_text().split("stop_desktop_account() {", 1)[1].split(
            "\nprepare_internet()", 1)[0]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            script = f'''
desktop_user=limen
desktop_session_pid=123
XDG_RUNTIME_DIR={root}
kill() {{ :; }}
pkill() {{ case "$*" in *KILL*) touch {root}/killed ;; esac; }}
sleep() {{ :; }}
ps() {{
    if test ! -f {root}/killed; then echo S; return; fi
    case "$*" in
        *-L*)
            if test ! -f {root}/worker-exited; then
                echo Z; echo D
                touch {root}/worker-exited
            else echo Z; fi ;;
        *) echo Zl ;;
    esac
}}
stop_desktop_account() {{
''' + source + f'''
stop_desktop_account
test -f {root}/worker-exited
'''
            result = subprocess.run(["sh", "-eu"], input=script, text=True,
                                    capture_output=True, timeout=5)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
