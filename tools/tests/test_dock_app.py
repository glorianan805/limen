"""Pure tests for the dock's application menu and whole-application actions.

No compositor and no window bridge: the bridge call is replaced so the menu
text, the launcher lookup and the per-window fan-out can be checked on the
host. The generated text is also parsed by a real patched sfwbar in the
container check recorded in the desktop-integration report.
"""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()


import contextlib
from importlib.machinery import SourceFileLoader
from importlib.util import module_from_spec, spec_from_loader
import io
from pathlib import Path
import unittest


ROOT = Path(__file__).resolve().parents[2]
LOADER = SourceFileLoader(
    "limen_dock_app", str(ROOT / "guest/runtime/limen-dock-app")
)
DOCK = module_from_spec(spec_from_loader(LOADER.name, LOADER))
LOADER.exec_module(DOCK)


def window(identifier: str, title: str, app_id: str = "foot", active: bool = False) -> dict:
    return {"id": identifier, "title": title, "app_id": app_id, "active": active,
            "can_terminate": False}


IDS = ("0" * 31 + "1:1", "0" * 31 + "1:2", "0" * 31 + "1:3")


class FakeBridge:
    """Record every request and answer from a fixed window list."""

    def __init__(self, windows, error=False):
        self.windows = windows
        self.error = error
        self.calls = []

    def __call__(self, action, **extra):
        self.calls.append((action, extra))
        if action == "list":
            return {"windows": self.windows, "message": ""}
        answer = {"windows": self.windows, "message": "Request sent"}
        if self.error:
            answer["error"] = True
        return answer


class MenuTests(unittest.TestCase):
    def setUp(self):
        self._request = DOCK.request
        self._entry = DOCK.desktop_entry
        DOCK.desktop_entry = lambda app_id: Path("/usr/share/applications/foot.desktop")

    def tearDown(self):
        DOCK.request = self._request
        DOCK.desktop_entry = self._entry

    def test_several_windows_list_active_first_with_application_actions(self):
        DOCK.request = FakeBridge([
            window(IDS[0], "First window"),
            window(IDS[1], "Second window", active=True),
        ])
        menu = DOCK.menu("foot")
        self.assertIn(f'value = "Second window"; action = Exec("{DOCK.HELPER} activate {IDS[1]}")', menu)
        self.assertIn(f'value = "First window"; action = Exec("{DOCK.HELPER} activate {IDS[0]}")', menu)
        self.assertLess(menu.index("Second window"), menu.index("First window"))
        self.assertIn(f'value = "New Window"; action = Exec("{DOCK.HELPER} new foot")', menu)
        # The whole-application actions sit at the foot of their own submenu.
        self.assertIn(f'value = "All Windows"; action = Exec("{DOCK.HELPER} hide foot")', menu)
        self.assertIn(f'value = "Quit"; action = Exec("{DOCK.HELPER} quit foot")', menu)
        self.assertTrue(menu.startswith('menu("limen-app") {'))
        self.assertTrue(menu.rstrip().endswith("}"))

    def test_a_grouped_window_can_be_hidden_or_closed_on_its_own(self):
        """rc71 acceptance gap: a two-window group had no per-window actions."""
        DOCK.request = FakeBridge([
            window(IDS[0], "First window"),
            window(IDS[1], "Second window", active=True),
        ])
        menu = DOCK.menu("foot")
        self.assertIn('submenu("Hide") {', menu)
        self.assertIn('submenu("Close") {', menu)
        for identifier in (IDS[0], IDS[1]):
            self.assertIn(f'action = Exec("{DOCK.HELPER} hide-window {identifier}")', menu)
            self.assertIn(f'action = Exec("{DOCK.HELPER} close-window {identifier}")', menu)
        # Each window reads the same in the activation list and both submenus.
        for label in ('"First window"', '"Second window"'):
            self.assertEqual(menu.count(f"value = {label};"), 3)
        # Every submenu is closed, and the menu stays balanced.
        self.assertEqual(menu.count("{"), menu.count("}"))

    def test_repeated_titles_are_numbered_inside_the_submenus_too(self):
        DOCK.request = FakeBridge([window(IDS[0], "Terminal"), window(IDS[1], "Terminal")])
        menu = DOCK.menu("foot")
        self.assertEqual(menu.count('value = "Terminal (2)";'), 3)
        self.assertIn(f'value = "Terminal (2)"; action = Exec("{DOCK.HELPER} hide-window {IDS[1]}")',
                      menu)

    def test_one_window_uses_native_actions_for_that_window(self):
        DOCK.request = FakeBridge([window(IDS[0], "Only window", active=True)])
        menu = DOCK.menu("foot")
        # A single window needs no list, and sfwbar already hands the menu the
        # clicked window, so Hide/Close must not go through an identifier.
        self.assertNotIn("activate", menu)
        self.assertIn('value = "Hide"; action = Minimize()', menu)
        self.assertIn('value = "Close"; action = Close()', menu)
        self.assertIn("New Window", menu)
        self.assertNotIn("Quit", menu)

    def test_pinned_application_that_is_not_running_offers_only_open(self):
        DOCK.request = FakeBridge([])
        menu = DOCK.menu("foot")
        self.assertIn(f'value = "Open"; action = Exec("{DOCK.HELPER} new foot")', menu)
        for absent in ("Hide", "Close", "Quit", "activate"):
            self.assertNotIn(absent, menu)

    def test_running_application_without_a_launcher_offers_no_new_window(self):
        DOCK.desktop_entry = lambda app_id: None
        DOCK.request = FakeBridge([window(IDS[0], "Only window")])
        menu = DOCK.menu("foot")
        self.assertNotIn("New Window", menu)
        self.assertIn('action = Close()', menu)

    def test_unknown_application_id_still_reaches_the_clicked_window(self):
        DOCK.request = FakeBridge([])
        menu = DOCK.menu("")
        self.assertIn('value = "Hide"; action = Minimize()', menu)
        self.assertIn('value = "Close"; action = Close()', menu)
        self.assertNotIn("Exec(", menu)

    def test_nothing_running_and_nothing_to_launch_is_still_a_valid_menu(self):
        DOCK.desktop_entry = lambda app_id: None
        DOCK.request = FakeBridge([])
        menu = DOCK.menu("unknown-app")
        self.assertIn('value = "No Windows"', menu)
        self.assertEqual(menu.count("item {"), 1)

    def test_steam_always_has_a_real_quit_even_without_windows_or_bridge(self):
        for windows in ([], [window(IDS[0], 'Steam', 'steamwebhelper')],
                        [window(IDS[0], 'Steam', 'steamwebhelper'),
                         window(IDS[1], 'Friends', 'steamwebhelper')]):
            DOCK.request = FakeBridge(windows, error=True)
            menu = DOCK.menu('steamwebhelper')
            self.assertIn('value = "Quit Steam"; action = Exec("/usr/local/bin/limen-steam --quit")', menu)

    def test_window_ids_from_the_bridge_are_checked_before_they_reach_a_menu(self):
        DOCK.request = FakeBridge([
            window("not-an-id", "Forged"),
            window(IDS[0], "Real", active=True),
            window(IDS[1], "Other"),
        ])
        menu = DOCK.menu("foot")
        self.assertNotIn("Forged", menu)
        self.assertIn("Real", menu)

    def test_repeated_titles_are_numbered_so_two_entries_differ(self):
        DOCK.request = FakeBridge([
            window(IDS[0], "Limen Terminal", "LimenTerminal", True),
            window(IDS[1], "Limen Terminal", "LimenTerminal"),
            window(IDS[2], "Limen Terminal", "LimenTerminal"),
        ])
        menu = DOCK.menu("LimenTerminal")
        self.assertIn('value = "Limen Terminal";', menu)
        self.assertIn('value = "Limen Terminal (2)";', menu)
        self.assertIn('value = "Limen Terminal (3)";', menu)

    def test_only_the_named_application_appears(self):
        DOCK.request = FakeBridge([
            window(IDS[0], "Mine", app_id="foot"),
            window(IDS[1], "Theirs", app_id="steam"),
        ])
        menu = DOCK.menu("foot")
        self.assertNotIn("Theirs", menu)


class QuotingTests(unittest.TestCase):
    def test_client_titles_cannot_escape_a_generated_string(self):
        self.assertEqual(DOCK.quote('say "hi"'), '"say \\"hi\\""')
        self.assertEqual(DOCK.quote("back\\slash"), '"back\\\\slash"')
        self.assertEqual(DOCK.quote('a"; } menu("x") { item'),
                         '"a\\"; } menu(\\"x\\") { item"')

    def test_control_characters_and_empty_titles_are_replaced(self):
        self.assertEqual(DOCK.quote("one\ntwo\ttail"), '"one two tail"')
        self.assertEqual(DOCK.quote("   "), '"Untitled window"')
        self.assertEqual(DOCK.quote(""), '"Untitled window"')

    def test_long_titles_are_shortened_to_one_line_of_menu(self):
        quoted = DOCK.quote("x" * 200)
        self.assertEqual(len(quoted) - 2, DOCK.TITLE_LIMIT)
        self.assertTrue(quoted.endswith('…"'))


class LauncherTests(unittest.TestCase):
    def setUp(self):
        self._environ = dict(DOCK.os.environ)
        self._popen = DOCK.subprocess.Popen

    def tearDown(self):
        DOCK.os.environ.clear()
        DOCK.os.environ.update(self._environ)
        DOCK.subprocess.Popen = self._popen

    def write(self, directory: Path, name: str, body: str) -> Path:
        applications = directory / "applications"
        applications.mkdir(parents=True, exist_ok=True)
        entry = applications / name
        entry.write_text(body)
        return entry

    def test_an_entry_named_after_the_application_id_wins(self):
        import tempfile
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            wanted = self.write(root, "chromium.desktop",
                                "[Desktop Entry]\nExec=browser\nStartupWMClass=chromium\n")
            self.write(root, "aaa-other.desktop",
                       "[Desktop Entry]\nExec=other\nStartupWMClass=chromium\n")
            DOCK.os.environ["XDG_DATA_DIRS"] = str(root)
            self.assertEqual(DOCK.desktop_entry("chromium"), wanted)

    def test_other_applications_are_matched_on_startup_wm_class(self):
        import tempfile
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            wanted = self.write(root, "org.example.Thing.desktop",
                                "[Desktop Entry]\nExec=thing\nStartupWMClass=Thing\n")
            DOCK.os.environ["XDG_DATA_DIRS"] = str(root)
            self.assertEqual(DOCK.desktop_entry("Thing"), wanted)
            self.assertIsNone(DOCK.desktop_entry("Absent"))

    def test_relative_data_dir_entries_are_ignored(self):
        DOCK.os.environ["XDG_DATA_DIRS"] = "relative/path:"
        self.assertIsNone(DOCK.desktop_entry("anything"))

    def test_launching_strips_field_codes_and_the_dock_theme(self):
        import tempfile
        started = {}

        def fake_popen(argv, **kwargs):
            started["argv"] = argv
            started["env"] = kwargs["env"]
            return None

        DOCK.subprocess.Popen = fake_popen
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            self.write(root, "foot.desktop",
                       "[Desktop Entry]\nExec=env -u GTK_THEME /usr/bin/foot %U\n")
            DOCK.os.environ["XDG_DATA_DIRS"] = str(root)
            DOCK.os.environ["GTK_THEME"] = "Adwaita:dark"
            self.assertEqual(DOCK.launch("foot"), 0)
        self.assertEqual(started["argv"], ["env", "-u", "GTK_THEME", "/usr/bin/foot"])
        self.assertNotIn("GTK_THEME", started["env"])

    def test_launching_without_an_entry_or_exec_line_fails_quietly(self):
        import tempfile
        with tempfile.TemporaryDirectory() as temporary, \
                contextlib.redirect_stderr(io.StringIO()):
            root = Path(temporary)
            self.write(root, "broken.desktop", "[Desktop Entry]\nName=Broken\n")
            DOCK.os.environ["XDG_DATA_DIRS"] = str(root)
            self.assertEqual(DOCK.launch("broken"), 1)
            self.assertEqual(DOCK.launch("absent"), 1)


class CommandTests(unittest.TestCase):
    def setUp(self):
        self._request = DOCK.request
        self._entry = DOCK.desktop_entry
        DOCK.desktop_entry = lambda app_id: None
        quiet = contextlib.ExitStack()
        quiet.enter_context(contextlib.redirect_stdout(io.StringIO()))
        quiet.enter_context(contextlib.redirect_stderr(io.StringIO()))
        self.addCleanup(quiet.close)

    def tearDown(self):
        DOCK.request = self._request
        DOCK.desktop_entry = self._entry

    def test_hide_and_quit_act_on_every_window_of_the_application(self):
        for command, action in (("hide", "minimize"), ("quit", "close")):
            bridge = FakeBridge([window(IDS[0], "a", active=True),
                                 window(IDS[1], "b"),
                                 window(IDS[2], "c", app_id="steam")])
            DOCK.request = bridge
            self.assertEqual(DOCK.main(["limen-dock-app", command, "foot"]), 0)
            self.assertEqual([call for call in bridge.calls if call[0] != "list"],
                             [(action, {"id": IDS[0]}), (action, {"id": IDS[1]})])

    def test_a_refused_window_action_is_reported(self):
        DOCK.request = FakeBridge([window(IDS[0], "a")], error=True)
        self.assertEqual(DOCK.main(["limen-dock-app", "quit", "foot"]), 1)

    def test_per_window_actions_name_one_window_through_the_bridge(self):
        bridge = FakeBridge([window(IDS[0], "First"), window(IDS[1], "Second")])
        DOCK.request = bridge
        self.assertEqual(DOCK.main(["limen-dock-app", "hide-window", IDS[1]]), 0)
        self.assertEqual(DOCK.main(["limen-dock-app", "close-window", IDS[0]]), 0)
        self.assertEqual(bridge.calls, [("minimize", {"id": IDS[1]}),
                                        ("close", {"id": IDS[0]})])
        for command in ("hide-window", "close-window"):
            for forged in ("foot", "../etc", "0" * 31 + "1:x", IDS[0] + " extra"):
                self.assertEqual(DOCK.main(["limen-dock-app", command, forged]), 2)

    def test_activate_only_accepts_a_bridge_window_id(self):
        bridge = FakeBridge([])
        DOCK.request = bridge
        self.assertEqual(DOCK.main(["limen-dock-app", "activate", IDS[0]]), 0)
        self.assertEqual(bridge.calls, [("activate", {"id": IDS[0]})])
        for forged in ("../../etc", "deadbeef:1", "", IDS[0] + " extra"):
            self.assertEqual(DOCK.main(["limen-dock-app", "activate", forged]), 2)

    def test_application_ids_that_could_change_an_argument_are_refused(self):
        DOCK.request = FakeBridge([])
        for forged in ("-rf", "a b", "a;b", "../x", "a" * 65, ""):
            self.assertEqual(DOCK.main(["limen-dock-app", "new", forged]), 2)

    def test_unknown_commands_and_arities_are_refused(self):
        DOCK.request = FakeBridge([])
        self.assertEqual(DOCK.main(["limen-dock-app"]), 2)
        self.assertEqual(DOCK.main(["limen-dock-app", "launch", "foot"]), 2)
        self.assertEqual(DOCK.main(["limen-dock-app", "menu", "foot", "extra"]), 2)

    def test_a_menu_is_printed_even_when_the_identifier_is_lost(self):
        DOCK.request = FakeBridge([])
        # sfwbar drops an empty argument, so "menu" can arrive on its own.
        self.assertEqual(DOCK.main(["limen-dock-app", "menu"]), 0)
        self.assertEqual(DOCK.main(["limen-dock-app", "menu", "not a word"]), 0)


if __name__ == "__main__":
    unittest.main()
