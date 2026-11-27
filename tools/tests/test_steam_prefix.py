
try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

from importlib.machinery import SourceFileLoader
import importlib.util
from pathlib import Path
import tempfile
import unittest

loader = SourceFileLoader("steam_prefix", str(Path(__file__).resolve().parents[2] / "guest/runtime/limen-steam-prefix"))
module = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
loader.exec_module(module)


class SteamPrefixTests(unittest.TestCase):
    def test_known_library_reuses_appid_but_unrecognized_and_ambiguous_do_not(self):
        with tempfile.TemporaryDirectory() as temporary:
            library = Path(temporary) / "steamapps"
            game = library / "common/Game/bin/game.exe"
            game.parent.mkdir(parents=True)
            game.touch()
            self.assertIsNone(module.resolve(game))
            manifest = library / "appmanifest_123.acf"
            manifest.write_text('"AppState" { "appid" "123" "installdir" "Game" }')
            self.assertEqual(module.resolve(game), ("123", str(library.resolve() / "compatdata/123")))
            (library / "appmanifest_456.acf").write_text('"appid" "456" "installdir" "Game"')
            self.assertIsNone(module.resolve(game))

    def test_manifest_cannot_escape_common(self):
        with tempfile.TemporaryDirectory() as temporary:
            library = Path(temporary) / "steamapps"
            library.mkdir()
            (library / "appmanifest_123.acf").write_text('"appid" "123" "installdir" "../other"')
            self.assertIsNone(module.resolve(library / "other/game.exe"))
