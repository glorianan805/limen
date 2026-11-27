"""Pure layout tests for the persistent Limen desktop setup helper."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()


from importlib.machinery import SourceFileLoader
from importlib.util import module_from_spec, spec_from_loader
from pathlib import Path
import unittest
import xml.etree.ElementTree as ET


ROOT = Path(__file__).resolve().parents[2]
LOADER = SourceFileLoader(
    "limen_desktop_setup", str(ROOT / "guest/runtime/limen-desktop-setup")
)
SETUP = module_from_spec(spec_from_loader(LOADER.name, LOADER))
LOADER.exec_module(SETUP)
NS = {"o": SETUP.OPENBOX_NS_URI}


def tree_from(body: str) -> ET.ElementTree:
    return ET.ElementTree(ET.fromstring(body))


class WindowRuleTests(unittest.TestCase):
    """The audited X11 rule set, and the shape check_guest_display relies on."""

    def rules(self):
        config = ET.parse(ROOT / "guest/runtime/labwc-rc.xml")
        return config.findall("windowRules/windowRule")

    def test_only_steam_s_own_windows_get_a_border_and_header_drag(self):
        # Audited 2026-10-19: every other X11 client Limen ships accepts the
        # default server decoration, so a rule for it would only risk putting
        # a titlebar on a game or a popup. Steam draws its own titlebar, so it
        # gets a resize border rather than a second titlebar (2026-11-01).
        shapes = []
        for rule in self.rules():
            action = rule.find("action")
            shapes.append((rule.get("identifier"), rule.get("clientHeaderDrag"),
                           rule.get("serverDecoration"), action.get("name"),
                           action.get("decorations"), action.get("forceSSD")))
        self.assertEqual(shapes, [
            ("steam", "yes", None, "SetDecorations", "border", "yes"),
            ("steamwebhelper", "yes", None, "SetDecorations", "border", "yes"),
        ])

    def test_the_header_drag_patch_is_built_into_labwc(self):
        dockerfile = (ROOT / "tools/runtime-arm64.Dockerfile").read_text()
        self.assertIn("patch --fuzz=0 -p1 < /build/labwc-client-header-drag.patch",
                      dockerfile)
        patch = (ROOT / "tools/labwc-client-header-drag.patch").read_text()
        self.assertIn('"clientHeaderDrag"', patch)

    def test_no_rule_can_reach_a_game_window(self):
        for rule in self.rules():
            identifier = rule.get("identifier") or ""
            self.assertNotIn("*", identifier)
            self.assertFalse(identifier.startswith("steam_app"))

    def test_the_rules_block_stays_injectable(self):
        # tools/check_guest_display.py adds its own frame-event rule by
        # replacing this closing tag.
        self.assertIn("</windowRules>",
                      (ROOT / "guest/runtime/labwc-rc.xml").read_text())


class SessionTests(unittest.TestCase):
    def test_desktop_apps_never_skip_cold_draws(self):
        # Chromium and Steam redraw only damaged regions; a skipped draw stayed
        # blank until hovered (2026-11-01). Games set their mode in proton-run.
        session = (ROOT / "guest/runtime/limen-labwc-session").read_text()
        self.assertIn("\nexport LIMEN_COLD_DRAW_MODE=off\n", session)
        routes = (ROOT / "guest/runtime/limen-title-routes").read_text()
        self.assertIn("exports['LIMEN_COLD_DRAW_MODE'] = mode", routes)


class DockTests(unittest.TestCase):
    """The dock's pins, its generated menu wiring and its running indicator."""

    def config(self) -> str:
        return (ROOT / "guest/runtime/limen-dock.config").read_text()

    def pins(self) -> list[str]:
        line = next(line for line in self.config().splitlines()
                    if line.strip().startswith("pins ="))
        return [part.strip().strip('";') for part in line.split("=", 1)[1].split(",")]

    def test_every_pin_has_a_launcher_named_after_it(self):
        # sfwbar matches a pin against the compositor's app_id and launches it
        # through "<app_id>.desktop", so the two names cannot drift apart.
        pin_dir = ROOT / "guest/runtime/limen-dock-pins"
        for pin in self.pins():
            self.assertTrue((pin_dir / f"{pin}.desktop").is_file(), pin)

    def test_the_terminal_declares_one_wm_class_for_both_halves(self):
        # labwc 0.9.8 turns the WM_CLASS instance into the app_id and labwc
        # after commit d564394 (2026-06-10) takes the class, so a client whose
        # two strings differ matches the pin on only one of them.
        terminal = (ROOT / "guest/runtime/limen-terminal").read_text()
        self.assertIn("-class LimenTerminal", terminal)
        self.assertIn("-name LimenTerminal", terminal)
        self.assertIn("LimenTerminal", self.pins())
        desktop = (ROOT / "guest/runtime/limen-terminal.desktop").read_text()
        self.assertIn("StartupWMClass=LimenTerminal", desktop)

    def test_right_click_builds_the_application_menu_for_the_clicked_app(self):
        config = self.config()
        self.assertIn("action[RightClick] = AppMenu();", config)
        self.assertIn('MenuClear("limen-app");', config)
        self.assertIn('Config(ExecRead("/usr/local/bin/limen-dock-app menu "', config)
        self.assertIn('Menu("limen-app");', config)

    def test_an_application_id_reaches_the_helper_only_as_a_plain_word(self):
        # ExecRead splits with shell quoting without running a shell; the
        # pattern keeps a window from adding an argument of its own.
        self.assertEqual(
            self.config().count(
                'Extract(WindowInfo("appid"), "^([A-Za-z0-9][A-Za-z0-9._+-]*)$")'),
            2)

    def test_left_and_middle_click_focus_or_launch_rather_than_duplicate(self):
        config = self.config()
        self.assertIn("action[LeftClick] = ToggleFocus();", config)
        self.assertIn("action[MiddleClick] = Exec(", config)
        self.assertIn("/usr/local/bin/limen-dock-app new ", config)

    def test_running_applications_are_marked_apart_from_pins(self):
        config = self.config()
        self.assertIn("button#taskbar_popup.running {", config)
        self.assertIn("button#taskbar_popup.running.focused {", config)

    def test_the_dock_stays_a_thin_bar(self):
        config = self.config()
        self.assertIn('edge = "bottom";', config)
        self.assertIn("min-width: 32px; min-height: 32px;", config)
        self.assertIn("grid#layout { padding: 1px 8px;", config)


class DesktopSetupTests(unittest.TestCase):
    def test_labwc_binds_forward_and_reverse_window_switching(self):
        config = ET.parse(ROOT / "guest/runtime/labwc-rc.xml")
        actions = {
            binding.attrib["key"]: binding.find("action").attrib["name"]
            for binding in config.findall("keyboard/keybind")
        }
        self.assertEqual(actions["A-Tab"], "NextWindow")
        self.assertEqual(actions["A-S-Tab"], "PreviousWindow")
        self.assertEqual(actions["W-a"], "Execute")
        # Limen's window-bar Home, Windows and Close buttons send these.
        self.assertEqual(actions["W-d"], "ToggleShowDesktop")
        self.assertEqual(actions["W-w"], "ShowMenu")
        self.assertEqual(actions["A-F4"], "Close")
        # Minimise from the keyboard; Alt-Tab is the restore path because
        # labwc unminimises a view when it focuses it.
        self.assertEqual(actions["W-h"], "Iconify")

    def test_openbox_gets_window_bar_keys_once_without_replacing_user_binds(self):
        tree = tree_from(
            f'<openbox_config xmlns="{SETUP.OPENBOX_NS_URI}"><keyboard>'
            '<keybind key="A-F4"><action name="Execute"/></keybind>'
            "</keyboard></openbox_config>"
        )
        self.assertTrue(SETUP.ensure_openbox_limen_keybinds(tree))
        self.assertFalse(SETUP.ensure_openbox_limen_keybinds(tree))
        binds = {
            bind.attrib["key"]: bind.find("o:action", NS)
            for bind in tree.findall("o:keyboard/o:keybind", NS)
        }
        self.assertEqual(binds["A-F4"].attrib["name"], "Execute")
        self.assertEqual(binds["W-d"].attrib["name"], "ToggleShowDesktop")
        self.assertEqual(
            binds["W-w"].find("o:menu", NS).text, "client-list-combined-menu"
        )

    def test_first_boot_dock_items_use_current_plank_preferences_group(self):
        setup = (ROOT / "guest/runtime/limen-desktop-setup").read_text()
        self.assertIn('dest.write_text("[PlankDockItemPreferences]\\n"', setup)
        self.assertNotIn('dest.write_text("[PlankItemsDockItemPreferences]\\n"', setup)

    def test_status_panel_1x_keeps_logical_template(self):
        template = (ROOT / "guest/runtime/tint2rc").read_text()
        self.assertEqual(SETUP.scaled_status_panel(template, 1), template)

    def test_status_panel_2x_scales_clock_and_spacing_with_panel(self):
        template = (ROOT / "guest/runtime/tint2rc").read_text()
        panel = SETUP.scaled_status_panel(template, 2)
        for value in ("panel_size = 100% 60", "time1_font = DejaVu Sans 20",
                      "tooltip_font = DejaVu Sans 20", "clock_padding = 20 0",
                      "systray_icon_size = 36", "panel_padding = 16 6 12",
                      "execp_font = DejaVu Sans 20", "execp_padding = 16 0 8",
                      "execp_icon_w = 32", "execp_icon_h = 32"):
            self.assertIn(value, panel)
        self.assertIn("panel_items = CFSE", panel)
        self.assertIn("panel_dock = 0", panel)
        self.assertIn("panel_position = top center horizontal", panel)
        self.assertEqual(SETUP.scaled_status_panel(template, 2), panel)
        self.assertEqual(SETUP.scaled_status_panel(template, 1), template)

    def test_small_retina_mode_has_compact_bar_and_readable_icons(self):
        template = (ROOT / "guest/runtime/tint2rc").read_text()
        compact = SETUP.status_panel_for_mode(template, 2, "1288x726")
        self.assertIn("panel_size = 100% 44", compact)
        self.assertIn("time1_format = %a %H:%M", compact)
        self.assertIn("execp_icon_w = 28", compact)
        self.assertIn("execp_font = DejaVu Sans 18", compact)
        self.assertIn("panel_size = 100% 60",
                      SETUP.status_panel_for_mode(template, 2, "3024x1898"))

    def test_status_panel_rejects_untyped_scale(self):
        for scale in (0, 3, -1, "2"):
            with self.assertRaises(ValueError):
                SETUP.scaled_status_panel("", scale)

    def test_desktop_typography_and_wallpaper_contract(self):
        terminal = (ROOT / "guest/runtime/limen-terminal").read_text()
        desktop = (ROOT / "guest/runtime/pcmanfm-desktop.conf").read_text()
        self.assertIn('-fa "DejaVu Sans Mono"', terminal)
        self.assertIn('-fs 10', terminal)
        self.assertIn('desktop_font=DejaVu Sans 10', desktop)
        self.assertIn('wallpaper_mode=crop', desktop)
        self.assertIn('/usr/share/backgrounds/limen/limen-wallpaper.png', desktop)

    def test_only_steam_gets_forced_onscreen_without_moving_the_dock(self):
        tree = tree_from(
            '<openbox_config xmlns="http://openbox.org/3.4/rc">'
            "<margins><bottom>0</bottom></margins><applications/>"
            "</openbox_config>"
        )
        self.assertTrue(SETUP.ensure_openbox_window_safety(tree, 1))
        self.assertEqual(tree.findtext("o:margins/o:bottom", namespaces=NS), "0")
        rule = tree.find("o:applications/o:application", NS)
        self.assertIsNotNone(rule)
        self.assertEqual(rule.attrib, {"class": "steam*", "type": "normal"})
        position = rule.find("o:position", NS)
        self.assertEqual(position.get("force"), "yes")
        self.assertEqual(position.findtext("o:x", namespaces=NS), "center")
        self.assertEqual(position.findtext("o:y", namespaces=NS), "center")
        self.assertEqual(position.findtext("o:monitor", namespaces=NS), "1")
        self.assertFalse(SETUP.ensure_openbox_window_safety(tree, 1))

    def test_legacy_force_every_window_rule_is_removed(self):
        tree = tree_from(
            '<openbox_config xmlns="http://openbox.org/3.4/rc">'
            "<applications>"
            '<application name="*" class="*" type="normal">'
            '<position force="yes"><x>center</x><y>center</y><monitor>1</monitor></position>'
            "</application>"
            "</applications></openbox_config>"
        )
        self.assertTrue(SETUP.ensure_openbox_window_safety(tree, 1))
        rules = tree.findall("o:applications/o:application", NS)
        self.assertFalse(any(rule.get("class") == "*" for rule in rules))
        self.assertTrue(any(rule.get("class") == "steam*" for rule in rules))

    def test_existing_application_rules_and_user_margin_are_preserved(self):
        tree = tree_from(
            '<openbox_config xmlns="http://openbox.org/3.4/rc">'
            "<margins><bottom>96</bottom></margins><applications>"
            '<application class="MyApp"><desktop>1</desktop></application>'
            "</applications></openbox_config>"
        )
        SETUP.ensure_openbox_window_safety(tree, 1)
        self.assertEqual(tree.findtext("o:margins/o:bottom", namespaces=NS), "96")
        custom = tree.find('o:applications/o:application[@class="MyApp"]', NS)
        self.assertEqual(custom.findtext("o:desktop", namespaces=NS), "1")


if __name__ == "__main__":
    unittest.main()
