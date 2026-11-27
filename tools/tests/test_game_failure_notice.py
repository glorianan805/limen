"""A failed standalone launch never leaves an xterm over the desktop."""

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
import subprocess
import sys
import tempfile
import unittest


class GameFailureNoticeTests(unittest.TestCase):
    def test_recovery_exit_keeps_its_status_without_a_terminal(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            target = root / 'unrelated-game.exe'
            target.touch()
            helpers = root / 'bin'
            helpers.mkdir()
            proton = helpers / 'proton-run'
            proton.write_text(f'#!{sys.executable}\nimport os\nfrom pathlib import Path\n'
                'Path(os.environ["PROTON_LOG_DIR"], "steam-480.log").write_text('
                '"\\n".join("wine-debug-" + str(i) for i in range(140)))\n'
                'os.write(1, b"verbose-output" * 1500000)\n'
                'print("LIMEN_GAME_RECOVERY:closed game loader-lock owner 015c")\n'
                'raise SystemExit(124)\n')
            proton.chmod(0o755)
            terminal = helpers / 'xterm'
            terminal.write_text(f'#!{sys.executable}\nimport os, subprocess, sys\nfrom pathlib import Path\n'
                'command = sys.argv[sys.argv.index("-e") + 1:]\n'
                'result = subprocess.run(command, input="\\n", text=True, capture_output=True)\n'
                'Path(os.environ["TEST_TRANSCRIPT"]).write_text(result.stdout)\n'
                'raise SystemExit(result.returncode)\n')
            terminal.chmod(0o755)
            transcript = root / 'transcript'
            env = dict(os.environ, HOME=str(root), XDG_DATA_HOME=str(root / 'data'),
                       XDG_CACHE_HOME=str(root / 'cache'), LIMEN_GAME_LOG_DIR=str(root / 'logs'),
                       PROTON_LOG_DIR=str(root / 'proton-logs'), PROTON_LOG='-fex', SteamAppId='480',
                       DISPLAY=':99', PATH=str(helpers) + os.pathsep + os.environ['PATH'],
                       TEST_TRANSCRIPT=str(transcript))
            source = Path(__file__).resolve().parents[2] / 'guest/runtime/limen-open-exe'
            fixture = root / 'limen-open-exe'
            fixture.write_text(source.read_text().replace('/usr/local/bin/limen-run-logged',
                                                         str(source.with_name('limen-run-logged'))))
            result = subprocess.run(['sh', str(fixture), str(target)], env=env,
                                    capture_output=True, text=True, timeout=10)
            self.assertEqual(result.returncode, 124)
            self.assertFalse(transcript.exists(), 'a guest terminal was opened')
            self.assertLessEqual((root / 'logs/unrelated-game.log').stat().st_size, 16 * 1024 * 1024)


if __name__ == '__main__':
    unittest.main()
