"""limen-proton-steam installs a Steam game's library icon for the dock."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import ast
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest import mock

SOURCE = Path(__file__).resolve().parents[2] / "guest/runtime/limen-proton-steam"


def load_function():
    tree = ast.parse(SOURCE.read_text())
    node = next(item for item in tree.body
                if isinstance(item, ast.FunctionDef) and item.name == "install_dock_icon")
    namespace = {"os": os, "subprocess": subprocess}
    exec(compile(ast.Module([node], []), str(SOURCE), "exec"), namespace)
    return namespace["install_dock_icon"]


class DockGameIconTest(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp())
        self.home = self.root / "home"
        self.cache = self.root / "steam/appcache/librarycache/230410"
        self.cache.mkdir(parents=True)
        (self.cache / "logo").mkdir()
        self.icon = self.cache / ("22064646470f4c53388ba87774c7ac10f0a91ffa" + ".jpg")
        self.icon.write_bytes(b"jpeg")
        self.env = {"HOME": str(self.home), "SteamAppId": "230410",
                    "STEAM_COMPAT_CLIENT_INSTALL_PATH": str(self.root / "steam")}
        self.target = self.home / ".local/share/icons/hicolor/32x32/apps/steam_icon_230410.png"

    def run_helper(self, **env):
        calls = []
        with mock.patch.dict(os.environ, {**self.env, **env}, clear=True), \
                mock.patch.object(subprocess, "run", side_effect=lambda *a, **k: calls.append(a[0])):
            load_function()()
        return calls

    def test_converts_library_icon(self):
        calls = self.run_helper()
        self.assertEqual(len(calls), 1)
        self.assertEqual(calls[0][-2:], [str(self.icon), str(self.target)])

    def test_keeps_existing_icon(self):
        self.target.parent.mkdir(parents=True)
        self.target.write_bytes(b"png")
        self.assertEqual(self.run_helper(), [])

    def test_ignores_bad_appid_and_missing_cache(self):
        self.assertEqual(self.run_helper(SteamAppId="../x"), [])
        self.assertEqual(self.run_helper(SteamAppId="480"), [])

    def test_conversion_failure_never_raises(self):
        with mock.patch.dict(os.environ, self.env, clear=True), \
                mock.patch.object(subprocess, "run", side_effect=subprocess.TimeoutExpired("x", 10)):
            load_function()()


if __name__ == "__main__":
    unittest.main()
