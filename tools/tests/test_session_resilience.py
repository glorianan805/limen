"""Run production desktop recovery loops with owned process/time stubs."""
from pathlib import Path
import os
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
SESSION = (ROOT / 'guest/runtime/limen-labwc-session').read_text()
INIT = (ROOT / 'guest/runtime/limen-runtime-init').read_text()


class DesktopRecoveryTests(unittest.TestCase):
    def test_desktop_child_state_distinguishes_sleeping_zombie_and_missing(self):
        source = INIT.split('desktop_child_is_running() {', 1)[1].split('\n}', 1)[0]
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for pid, state in ((123, 'S'), (124, 'Z'), (125, 'X')):
                proc = root / str(pid)
                proc.mkdir()
                (proc / 'stat').write_text(f'{pid} (child) Z name) {state} 1 2\n')
            source = source.replace('/proc/', f'{root}/')
            result = subprocess.run(
                ['/bin/sh', '-eu'],
                input='desktop_child_is_running() {' + source + '\n}\n' +
                'for pid in 123 124 125 126; do\n'
                '    if desktop_child_is_running "$pid"; then echo "$pid"; fi\ndone\n',
                text=True, capture_output=True, timeout=5,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout, '123\n')
            self.assertEqual(result.stderr, '')

    def test_running_session_does_not_trip_pid1_boot_errexit_on_child_failure(self):
        source = INIT.split('    echo LIMEN_LINUX_SHELL_READY\n', 1)[1].split(
            '    echo "Interactive Linux userspace', 1)[0]
        for diagnostic, expected in ((False, 0), (True, 1)):
            result = subprocess.run(['/bin/sh', '-e'], input=
                                    ('grep() { return 0; }\n' if diagnostic else 'grep() { return 1; }\n') +
                                    source + '\nfalse\necho kept-running\n',
                                    text=True, capture_output=True, timeout=5)
            self.assertEqual(result.returncode, expected, result.stderr)
            self.assertEqual('kept-running' in result.stdout, not diagnostic)

    def test_recovery_reopens_steam_without_a_game_url(self):
        source = (ROOT / 'guest/runtime/labwc-autostart').read_text()
        source = 'if test -e "$XDG_RUNTIME_DIR/limen-desktop.restore-steam";' + source.split(
            'if test -e "$XDG_RUNTIME_DIR/limen-desktop.restore-steam";', 1)[1].split(
                '\nif grep -qw limen.linux_browser', 1)[0]
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / 'limen-desktop.restore-steam').touch()
            steam = root / 'steam'
            steam.write_text('#!/bin/sh\nprintf "arguments:%s\\n" "$#"\n')
            steam.chmod(0o755)
            source = source.replace('/usr/local/bin/limen-steam ', str(steam) + ' ')
            result = subprocess.run(['/bin/sh'], input=f'log_dir="{root}"\n' + source + '\nwait\n',
                                    env=dict(os.environ, XDG_RUNTIME_DIR=temporary),
                                    text=True, capture_output=True, timeout=5)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse((root / 'limen-desktop.restore-steam').exists())
            self.assertEqual((root / 'steam-autostart.log').read_text(), 'arguments:0\n')

    def test_labwc_restarts_twenty_times_then_honours_shutdown(self):
        source = SESSION.split('cd "$HOME"\n', 1)[1]
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            stub = root / 'labwc'
            stub.write_text('''#!/bin/sh
n=$(cat "$XDG_RUNTIME_DIR/count" 2>/dev/null || echo 0)
n=$((n + 1))
echo "$n" > "$XDG_RUNTIME_DIR/count"
if test "$n" -eq 21; then touch "$XDG_RUNTIME_DIR/shutdown"; fi
exit 7
''')
            stub.chmod(0o755)
            source = source.replace('/run/limen/control.shutdown', str(root / 'control'))
            stubs = f'''
set -eu
log="{root / 'labwc.log'}"
shutdown_request="{root / 'shutdown'}"
labwc_debug=0
steam_was_running="{root / 'steam-running'}"
sleep() {{ echo "$1" >> "{root / 'delays'}"; /bin/sleep 0.001; }}
timeout() {{ return 0; }}
grep() {{ return 1; }}
'''
            result = subprocess.run(['/bin/sh'], input=stubs + source,
                                    env=dict(os.environ, XDG_RUNTIME_DIR=temporary,
                                             PATH=temporary + os.pathsep + os.environ['PATH']),
                                    capture_output=True, text=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stderr.count('LIMEN_DESKTOP_WM_RESTART:'), 20)
            self.assertIn('LIMEN_DESKTOP_SHUTDOWN_REQUESTED', result.stdout)
            self.assertNotIn('LIMEN_DESKTOP_FAILED:', result.stderr)
            self.assertIn('delay=30', result.stderr)

    def test_pid1_restarts_exited_session_and_only_shutdown_stops_account(self):
        source = INIT.split('        desktop_restarting=0\n', 1)[1].split(
            '        wait "$desktop_session_pid" || status=$?', 1)[0]
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = source.replace('/run/user/1000/limen-desktop.shutdown', str(root / 'desktop.shutdown'))
            source = source.replace('/run/user/1000/limen-desktop.ready', str(root / 'ready'))
            stubs = f'''
set -eu
desktop_session_pid=123
desktop_backend=x11
control_shutdown_request="{root / 'control'}"
controlled_shutdown=0
desktop_restarting=0
restarts=0
desktop_child_is_running() {{ return 1; }}
wait() {{ return 7; }}
sleep() {{ :; }}
stop_desktop_account() {{ echo account-stopped; }}
restart_desktop_session() {{
    restarts=$((restarts + 1))
    echo restarted
    if test "$restarts" -eq 5; then touch "$control_shutdown_request"; fi
}}
'''
            result = subprocess.run(['/bin/sh'], input=stubs + source, text=True,
                                    capture_output=True, timeout=5)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout.count('restarted'), 5)
            self.assertEqual(result.stdout.count('account-stopped'), 1)
            self.assertIn('LIMEN_CONTROL_SHUTDOWN_REQUESTED', result.stdout)

    def test_dead_session_bus_stops_compositor_for_a_fresh_bus(self):
        source = SESSION.split('    (\n        trap - EXIT HUP INT TERM\n', 1)[1].split('    ) &', 1)[0]
        with tempfile.TemporaryDirectory() as temporary:
            marker = Path(temporary) / 'failed'
            stubs = f'''
set -eu
labwc_pid=123
session_uid=1000
bus_failed="{marker}"
steam_was_running="{Path(temporary) / 'steam-running'}"
pgrep() {{ return 1; }}
sleep() {{ :; }}
timeout() {{ return 1; }}
kill() {{ echo "stopped-compositor:$1"; }}
'''
            result = subprocess.run(['/bin/sh'], input=stubs + source, text=True,
                                    capture_output=True, timeout=5)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertTrue(marker.exists())
            self.assertIn('stopped-compositor:123', result.stdout)

    def test_steam_recovery_marker_changes_only_when_steam_changes_state(self):
        source = SESSION.split('            if pgrep ', 1)[1].split('            bus_tick=', 1)[0]
        with tempfile.TemporaryDirectory() as temporary:
            marker = Path(temporary) / 'steam-running'
            script = f'''
set -eu
session_uid=1000
steam_was_running="{marker}"
pgrep() {{
    test "$*" = '-u 1000 -x steam' || exit 9
    test "$running" = yes
}}
rm() {{ printf '%s\\n' removed; command rm "$@"; }}
check() {{
    if pgrep {source}
}}
running=no
check
test ! -e "$steam_was_running"
running=yes
check
test -e "$steam_was_running"
printf '%s\\n' retained > "$steam_was_running"
check
test "$(cat "$steam_was_running")" = retained
running=no
check
check
test ! -e "$steam_was_running"
'''
            result = subprocess.run(['/bin/sh'], input=script, capture_output=True,
                                    text=True, timeout=5)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout, 'removed\n')

    def test_seat_service_death_is_paced_and_restarted(self):
        source = INIT.split('        ensure_desktop_seat() {', 1)[1].split('\n        }', 1)[0]
        with tempfile.TemporaryDirectory() as temporary:
            source = source.replace('/var/log/limen/seatd.log', str(Path(temporary) / 'seatd.log'))
            stubs = '''
set -eu
seatd_pid=123
desktop_child_is_running() { return 1; }
wait() { return 7; }
sleep() { echo "delay:$1"; }
seatd() { echo seat-started; }
ensure_desktop_seat() {
'''
            result = subprocess.run(['/bin/sh'], input=stubs + source + '\n}\n' +
                                    'ensure_desktop_seat\nwait || true\n', text=True,
                                    capture_output=True, timeout=5)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn('delay:5', result.stdout)
            self.assertIn('LIMEN_DESKTOP_RESTARTING:seat-service', result.stdout)
            self.assertIn('seat-started', (Path(temporary) / 'seatd.log').read_text())

    def test_slow_output_and_dead_optional_helpers_do_not_exit_compositor(self):
        source = (ROOT / 'guest/runtime/labwc-autostart').read_text().split('\nready=0\n', 1)[1]
        source = source.split('\nif grep -qw limen.linux_shell_test', 1)[0]
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            randr = root / 'wlr-randr'
            randr.write_text(f'''#!/bin/sh
n=$(cat "{root / 'attempts'}" 2>/dev/null || echo 0)
n=$((n + 1)); echo "$n" > "{root / 'attempts'}"
test "$n" -ge 75 || exit 1
echo Virtual-1
''')
            randr.chmod(0o755)
            stubs = f'''
set -eu
ready=0
log_dir="{root}"
desktop_pid=1 dimmer_pid=2 top_pid=3 dock_pid=4 display_follow_pid=5
kill() {{ return 1; }}
sleep() {{ :; }}
labwc() {{ echo BUG_EXITED; exit 99; }}
'''
            result = subprocess.run(['/bin/sh'], input=stubs + source,
                                    env=dict(os.environ, XDG_RUNTIME_DIR=temporary,
                                             PATH=temporary + os.pathsep + os.environ['PATH']),
                                    text=True, capture_output=True, timeout=5)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertTrue((root / 'limen-desktop.ready').exists())
            self.assertEqual(int((root / 'attempts').read_text()), 75)
            self.assertIn('LIMEN_DESKTOP_DEGRADED:labwc-components', result.stderr)
            self.assertNotIn('BUG_EXITED', result.stdout)


if __name__ == '__main__':
    unittest.main()
