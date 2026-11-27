"""Host-safe coverage for the tray-independent normal Steam shutdown action.

All process queries and the native client are private stubs. No real Steam
process, guest, account, network or system installation is used.
"""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tempfile
import time
import unittest
import xml.etree.ElementTree as ET


RUNTIME = Path(__file__).resolve().parents[2] / "guest/runtime"


class SteamQuitTests(unittest.TestCase):
    def test_logger_startup_failure_reaches_the_existing_dialog(self):
        for operation, arguments in (('start', []), ('quit', ['--quit'])):
            with self.subTest(operation=operation), tempfile.TemporaryDirectory(prefix='limen-steam-log-error-') as directory:
                root = Path(directory)
                helpers = root / 'bin'
                helpers.mkdir()
                home = root / 'home'
                home.mkdir()
                notice = root / 'notice'
                dialog = helpers / 'limen-quick-settings'
                dialog.write_text('#!/bin/sh\nprintf "%s\\n" "$@" > "$FIXTURE_NOTICE.tmp"\n'
                                  'mv "$FIXTURE_NOTICE.tmp" "$FIXTURE_NOTICE"\n')
                dialog.chmod(0o755)
                shutil.copyfile(RUNTIME / 'limen-run-logged', helpers / 'limen-run-logged')
                launcher = root / 'limen-steam'
                source = (RUNTIME / 'limen-steam').read_text().replace(
                    'export PATH=/usr/local/bin:/usr/bin:/bin',
                    'export PATH=' + shlex.quote(str(helpers)) + ':/usr/bin:/bin')
                launcher.write_text(source.replace('/usr/local/bin/', str(helpers) + '/'))
                cache = root / 'custom cache'
                log = cache / 'limen/log' / ('steam-launch.log' if operation == 'start' else 'steam-quit.log')
                # Deterministic open failure even when tests run as root. The
                # logger fails before any native client or process query starts.
                log.mkdir(parents=True)
                result = subprocess.run(
                    ['/bin/sh', str(launcher), *arguments], cwd=root,
                    env=dict(PATH=os.environ['PATH'], HOME=str(home), DISPLAY=':fixture',
                             XDG_CACHE_HOME=str(cache), FIXTURE_NOTICE=str(notice)),
                    capture_output=True, text=True, timeout=5)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn('IsADirectoryError', result.stderr)
                deadline = time.monotonic() + 1
                while not notice.exists() and time.monotonic() < deadline:
                    time.sleep(0.01)
                self.assertTrue(notice.is_file(), 'logger startup failure lost the launcher dialog')
                fields = notice.read_text().splitlines()
                self.assertEqual(len(fields), 3, 'failure should show exactly one existing dialog')
                self.assertEqual(fields[:2], ['--error', 'Steam Couldn’t ' + operation.capitalize()])
                self.assertEqual(fields[2], 'Try again. If it keeps happening, choose Help → Report a Problem… in Limen.')
                self.assertFalse((home / '.local/share/Steam').exists())
                # The recording parent owns its single error dialog even when
                # this logger fails before it could start the inner wrapper.
                notice.unlink()
                result = subprocess.run(
                    ['/bin/sh', str(launcher), *arguments], cwd=root,
                    env=dict(PATH=os.environ['PATH'], HOME=str(home), DISPLAY=':fixture',
                             XDG_CACHE_HOME=str(cache), FIXTURE_NOTICE=str(notice),
                             LIMEN_STEAM_DIALOG_OWNER='recording'),
                    capture_output=True, text=True, timeout=5)
                self.assertEqual(result.returncode, 1)
                self.assertFalse(notice.exists())

    def test_start_failure_keeps_the_custom_cache_log_out_of_the_dialog(self):
        with tempfile.TemporaryDirectory(prefix='limen-steam-error-') as directory:
            root = Path(directory)
            helpers = root / 'bin'
            helpers.mkdir()
            home = root / 'home'
            client = home / '.local/share/Steam/steamrtarm64/steam'
            client.parent.mkdir(parents=True)
            client.write_text('#!/bin/sh\nexit 98\n')
            client.chmod(0o755)
            notice = root / 'notice'
            for name, body in (
                    ('flock', 'exit 0'),
                    ('file', 'echo fixture-invalid-client'),
                    ('limen-quick-settings', 'printf "%s\\n" "$@" > "$FIXTURE_NOTICE"')):
                helper = helpers / name
                helper.write_text('#!/bin/sh\n' + body + '\n')
                helper.chmod(0o755)
            shutil.copyfile(RUNTIME / 'limen-run-logged', helpers / 'limen-run-logged')
            launcher = root / 'limen-steam'
            source = (RUNTIME / 'limen-steam').read_text()
            source = source.replace('export PATH=/usr/local/bin:/usr/bin:/bin',
                                    'export PATH=' + shlex.quote(str(helpers)) + ':/usr/bin:/bin')
            launcher.write_text(source.replace('/usr/local/bin/', str(helpers) + '/'))
            cache = root / 'nondefault cache'
            result = subprocess.run(['/bin/sh', str(launcher)], cwd=root,
                                    env=dict(PATH=os.environ['PATH'], HOME=str(home), DISPLAY=':fixture',
                                             XDG_CACHE_HOME=str(cache), FIXTURE_NOTICE=str(notice)),
                                    capture_output=True, text=True, timeout=5)
            self.assertEqual(result.returncode, 1, result.stderr)
            log = cache / 'limen/log/steam-launch.log'
            self.assertIn('LIMEN_STEAM_NATIVE_CLIENT_REJECTED:', log.read_text())
            self.assertNotIn(str(log), notice.read_text())
            self.assertNotIn('~/.cache', notice.read_text())

    def test_menu_quit_only_requests_shutdown_of_running_client(self):
        for name in ("labwc-menu.xml", "openbox-menu.xml"):
            menu = ET.parse(RUNTIME / name)
            items = [node for node in menu.iter()
                     if node.attrib.get("label") == "Quit Steam"]
            self.assertEqual(len(items), 1, name)
            commands = []
            for node in items[0].iter():
                if "command" in node.attrib:
                    commands.append(node.attrib["command"])
                elif node.tag.rsplit("}", 1)[-1] == "execute":
                    commands.append(node.text.strip())
            self.assertEqual(commands, ["/usr/local/bin/limen-steam --quit"])

        with tempfile.TemporaryDirectory(prefix="limen-steam-quit-") as directory:
            fixture = Path(directory)
            bin_dir = fixture / "bin"
            bin_dir.mkdir()
            home = fixture / "home"
            home.mkdir()
            record = fixture / "client-request"
            notice = fixture / "notice"
            queries = fixture / "process-query"
            forbidden = fixture / "unexpected-bootstrap"
            client_root = home / ".local/share/Steam"
            native = client_root / "steamrtarm64/steam"

            def script(path, body):
                path.write_text("#!/bin/sh\nset -eu\n" + body, encoding="utf-8")
                path.chmod(0o755)

            script(bin_dir / "id", "printf '%s\\n' 73519\n")
            script(bin_dir / "pgrep",
                   'printf "%s\\n" "$@" >"$FIXTURE_QUERY"\n'
                   'exit "$FIXTURE_RUNNING_STATUS"\n')
            script(bin_dir / "file", "echo 'ELF 64-bit LSB executable, ARM aarch64'\n")
            script(bin_dir / "flock",
                   'echo unexpected >"$FIXTURE_FORBIDDEN"\nexit 93\n')
            script(bin_dir / "limen-quick-settings",
                   'printf "%s\\n" "$@" >"$FIXTURE_NOTICE"\n')
            # Observer process-table / fallback behavior is covered below with
            # private /proc data. Here exercise the actual shell's handoff,
            # logging and failure dialog without executing a host Steam client.
            (bin_dir / 'limen-steam-observer').write_text(
                'import os, subprocess, sys\n'
                'if os.environ["FIXTURE_RUNNING_STATUS"] == "1":\n'
                '    print("LIMEN_STEAM_ALREADY_CLOSED", file=sys.stderr); sys.exit(0)\n'
                'assert sys.argv[1] == "--quit"\n'
                'assert len(sys.argv) == 3 or sys.argv[3:] == ["--graceful"]\n'
                'status = subprocess.call([sys.argv[2], "-shutdown"], cwd=os.path.dirname(os.path.dirname(sys.argv[2])))\n'
                'if status == 0: print("LIMEN_STEAM_QUIT_REQUESTED", file=sys.stderr)\n'
                'sys.exit(status)\n')

            launcher = fixture / "limen-steam"
            source = (RUNTIME / "limen-steam").read_text(encoding="utf-8")
            source = source.replace(
                "export PATH=/usr/local/bin:/usr/bin:/bin",
                f"export PATH={shlex.quote(str(bin_dir))}:/usr/bin:/bin",
            ).replace("/usr/local/bin/", str(bin_dir) + "/")
            launcher.write_text(source, encoding="utf-8")
            env = dict(os.environ)
            for key in ("DISPLAY", "WAYLAND_DISPLAY", "XDG_DATA_HOME",
                        "XDG_CACHE_HOME", "XDG_CONFIG_HOME", "LD_LIBRARY_PATH",
                        "LIMEN_STEAM_LOG_ACTIVE"):
                env.pop(key, None)
            env.update(HOME=str(home), FIXTURE_REQUEST=str(record),
                       FIXTURE_NOTICE=str(notice), FIXTURE_QUERY=str(queries),
                       FIXTURE_FORBIDDEN=str(forbidden),
                       FIXTURE_RUNNING_STATUS="1", FIXTURE_CLIENT_STATUS="0")

            def quit_client(*extra):
                return subprocess.run(
                    ["/bin/sh", str(launcher), "--quit", *extra],
                    env=env, cwd=fixture, capture_output=True, text=True,
                    timeout=5, check=False,
                )

            with self.subTest("closed client is not installed or started"):
                result = quit_client()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("LIMEN_STEAM_ALREADY_CLOSED", result.stderr)
                self.assertFalse(client_root.exists())
                self.assertFalse((home / ".steam").exists())
                self.assertFalse(record.exists())

            native.parent.mkdir(parents=True)
            script(native, 'printf "%s\\n" "$#" "$1" "$PWD" "$LD_LIBRARY_PATH" '
                   '> "$FIXTURE_REQUEST"\nexit "$FIXTURE_CLIENT_STATUS"\n')
            preserved = client_root / "user-settings"
            preserved.write_text("keep current account and game settings\n")
            env["FIXTURE_RUNNING_STATUS"] = "0"
            with self.subTest("background client receives only normal shutdown"):
                result = quit_client()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(record.read_text().splitlines(),
                                 ["1", "-shutdown", str(client_root.resolve()),
                                  str(native.parent)])
                self.assertIn("LIMEN_STEAM_QUIT_REQUESTED", result.stderr)
                self.assertFalse((client_root / "package").exists())
                self.assertFalse((home / ".steam").exists())
                self.assertFalse(forbidden.exists())
                self.assertEqual(preserved.read_text(),
                                 "keep current account and game settings\n")

            with self.subTest("failed request is visible and never retried"):
                env.update(FIXTURE_CLIENT_STATUS="17", DISPLAY=":fixture",
                           XDG_CACHE_HOME=str(fixture / 'custom cache'),
                           LIMEN_STEAM_LOG_ACTIVE="1")
                result = quit_client()
                self.assertEqual(result.returncode, 17, result.stderr)
                self.assertNotIn("LIMEN_STEAM_QUIT_REQUESTED", result.stderr)
                self.assertEqual(notice.read_text().splitlines()[:2],
                                 ["--error", "Steam Couldn’t Quit"])
                self.assertNotIn(str(fixture), notice.read_text())
                self.assertNotIn('~/.cache', notice.read_text())
                self.assertFalse(forbidden.exists())

            with self.subTest("quit does not forward a game request"):
                record.unlink()
                result = quit_client("steam://rungameid/230410")
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertFalse(record.exists())


if __name__ == "__main__":
    unittest.main()
