"""CPU tests for the real desktop helper logic; no GTK/display or services."""
from __future__ import annotations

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
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[2]


def load_helper(name, filename):
    gtk = SimpleNamespace(Window=object, ApplicationWindow=object, main_quit=Mock())
    glib = SimpleNamespace(source_remove=Mock(), timeout_add=Mock(return_value=19),
                           idle_add=Mock(), Error=RuntimeError)
    repository = SimpleNamespace(Gtk=gtk, GLib=glib, Gdk=SimpleNamespace(),
                                 Gio=SimpleNamespace(), Pango=SimpleNamespace(),
                                 GtkLayerShell=SimpleNamespace())
    with patch.dict(sys.modules, {
        "gi": SimpleNamespace(require_version=lambda *_: None),
        "gi.repository": repository,
    }):
        loader = importlib.machinery.SourceFileLoader(name, str(ROOT / "guest/runtime" / filename))
        module = importlib.util.module_from_spec(importlib.util.spec_from_loader(name, loader))
        loader.exec_module(module)
    return module


CONTROLS = load_helper("desktop_controls_fixture", "limen-quick-settings")
APPS = load_helper("app_catalog_fixture", "limen-apps")


class Control:
    def __init__(self, handler=1):
        self.value = 50
        self.text = ""
        self.sensitive = True
        self.active = False
        self.handler = handler
        self.blocked = set()
        self.changed = Mock()

    def handler_block(self, handler):
        self.blocked.add(handler)

    def handler_unblock(self, handler):
        self.blocked.remove(handler)

    def set_value(self, value):
        self.value = value
        if self.handler not in self.blocked:
            self.changed()

    def get_value(self):
        return self.value

    def set_active(self, active):
        self.active = active
        if self.handler not in self.blocked:
            self.changed()

    def set_sensitive(self, enabled):
        self.sensitive = enabled

    def set_text(self, text):
        self.text = text


def panel():
    view = object.__new__(CONTROLS.QuickSettings)
    view.controls_closed = view.controls_refreshing = False
    view.controls_refresh_timeout = 7
    view.control_revisions = {"volume": 0, "brightness": 0}
    view.control_drags = {"volume": False, "brightness": False}
    view.volume_timeout = view.brightness_timeout = 0
    view.volume_handler, view.brightness_handler, view.mute_handler = 1, 2, 3
    view.volume_scale, view.brightness_scale, view.mute = Control(1), Control(2), Control(3)
    view.volume_value, view.brightness_value = Control(), Control()
    view.last_nonzero_volume = 75
    return view


class ControlTests(unittest.TestCase):
    def test_external_changes_refresh_sliders_and_mute_without_writing_back(self):
        view = panel()
        view.show_controls(dict(view.control_revisions), {"volume": 0, "brightness": 40})
        self.assertEqual((view.volume_scale.value, view.brightness_scale.value), (0, 40))
        self.assertTrue(view.mute.active)
        self.assertEqual(view.brightness_value.text, "40%")
        for widget in (view.volume_scale, view.brightness_scale, view.mute):
            widget.changed.assert_not_called()
        self.assertEqual(view.last_nonzero_volume, 75)

    def test_unavailable_service_can_recover_while_panel_stays_open(self):
        view = panel()
        revisions = dict(view.control_revisions)
        view.show_controls(revisions, {"volume": None, "brightness": None})
        self.assertFalse(view.volume_scale.sensitive)
        self.assertFalse(view.mute.sensitive)
        self.assertEqual(view.brightness_value.text, "Unavailable")
        view.show_controls(revisions, {"volume": 82, "brightness": 100})
        self.assertTrue(view.volume_scale.sensitive)
        self.assertTrue(view.mute.sensitive)
        self.assertTrue(view.brightness_scale.sensitive)
        self.assertEqual(view.last_nonzero_volume, 82)

    def test_sample_started_before_an_edit_cannot_undo_it(self):
        view = panel()
        revisions = dict(view.control_revisions)
        view.control_revisions["volume"] += 1
        view.show_controls(revisions, {"volume": 20, "brightness": 30})
        self.assertEqual(view.volume_scale.value, 50)
        self.assertEqual(view.brightness_scale.value, 30)

    def test_pending_and_held_slider_edits_are_not_overwritten(self):
        view = panel()
        view.volume_timeout = 2
        view.control_drag("brightness", True)
        view.show_controls(dict(view.control_revisions), {"volume": 10, "brightness": 25})
        self.assertEqual((view.volume_scale.value, view.brightness_scale.value), (50, 50))

    def test_sampling_is_off_the_ui_thread_and_only_one_is_in_flight(self):
        view = panel()
        with (patch.object(CONTROLS.threading, "Thread") as thread,
              patch.object(CONTROLS, "mixer_level", return_value=77) as volume,
              patch.object(CONTROLS, "brightness_level", return_value=80),
              patch.object(CONTROLS.GLib, "idle_add") as idle):
            self.assertTrue(view.refresh_controls())
            self.assertTrue(view.refresh_controls())
            thread.assert_called_once()
            volume.assert_not_called()
            thread.call_args.kwargs["target"]()
            idle.assert_called_once()
            self.assertEqual(view.volume_scale.value, 50)
            callback, revisions, values = idle.call_args.args
            callback(revisions, values)
        self.assertEqual(view.volume_scale.value, 77)
        self.assertFalse(view.controls_refreshing)

    def test_sample_started_during_debounce_stays_stale_after_write_finishes(self):
        view = panel()
        view.volume_timeout = 4
        with (patch.object(CONTROLS.threading, "Thread") as thread,
              patch.object(CONTROLS, "mixer_level", return_value=10),
              patch.object(CONTROLS, "brightness_level", return_value=70),
              patch.object(CONTROLS.GLib, "idle_add") as idle):
            view.refresh_controls()
            thread.call_args.kwargs["target"]()
            view.volume_timeout = 0
            callback, revisions, values = idle.call_args.args
            callback(revisions, values)
        self.assertEqual(view.volume_scale.value, 50)
        self.assertEqual(view.brightness_scale.value, 70)

    def test_close_removes_timers_and_late_samples_do_nothing(self):
        view = panel()
        view.volume_timeout = 8
        view.brightness_timeout = 9
        with (patch.object(CONTROLS.GLib, "source_remove") as remove,
              patch.object(CONTROLS.Gtk, "main_quit") as quit_main):
            view.on_destroy()
            self.assertEqual([c.args[0] for c in remove.call_args_list], [7, 8, 9])
            quit_main.assert_called_once()
        self.assertFalse(view.refresh_controls())
        view.show_controls(dict(view.control_revisions), {"volume": 10, "brightness": 20})
        self.assertEqual((view.volume_scale.value, view.brightness_scale.value), (50, 50))

    def test_real_user_change_advances_revision_and_debounces_write(self):
        view = panel()
        view.volume_timeout = 6
        view.volume_scale.value = 65
        with (patch.object(CONTROLS.GLib, "source_remove") as remove,
              patch.object(CONTROLS.GLib, "timeout_add", return_value=12) as schedule):
            view.volume_changed(view.volume_scale)
            remove.assert_called_once_with(6)
            schedule.assert_called_once_with(120, view.apply_volume, 65)
        self.assertEqual(view.control_revisions["volume"], 1)
        self.assertEqual(view.volume_timeout, 12)
        view.mute.changed.assert_not_called()

    def test_brightness_malformed_out_of_range_and_failed_reply_are_unavailable(self):
        for code, text in ((0, ""), (0, "bad"), (0, "19"), (0, "101"), (1, "50")):
            with self.subTest(code=code, text=text), patch.object(
                    CONTROLS, "command", return_value=subprocess.CompletedProcess([], code, text, "")):
                self.assertIsNone(CONTROLS.brightness_level())
        with patch.object(CONTROLS, "command", return_value=subprocess.CompletedProcess([], 0, "40\n", "")):
            self.assertEqual(CONTROLS.brightness_level(), 40)


class App:
    def __init__(self, identifier, name, categories="", description="", keywords=None, visible=True):
        self.identifier, self.name, self.categories = identifier, name, categories
        self.description, self.keywords, self.visible = description, keywords, visible
        self.launch = Mock()

    def get_id(self):
        return self.identifier

    def get_display_name(self):
        return self.name

    def get_categories(self):
        return self.categories

    def get_description(self):
        return self.description

    def get_keywords(self):
        return self.keywords

    def should_show(self):
        return self.visible


class CatalogTests(unittest.TestCase):
    def test_visibility_deduplication_and_stable_sort(self):
        terminal = App("limen-terminal.desktop", "Terminal", "System;TerminalEmulator;")
        hidden = App("hidden.desktop", "Hidden", visible=False)
        browser = App("limen-browser.desktop", "Browser", "Network;WebBrowser;")
        duplicate = App(terminal.identifier, "duplicate")
        internal = App("foot.desktop", "Foot")
        self.assertEqual(APPS.visible_apps([terminal, duplicate, internal, hidden, browser]),
                         [browser, terminal])

    def test_categories_respect_game_priority_and_missing_metadata(self):
        self.assertEqual(APPS.app_category(App("steam.desktop", "Steam", "Network;Game;")), "Games")
        self.assertEqual(APPS.app_category(App("unknown.desktop", "Unknown", None)), "Other")
        self.assertEqual(APPS.app_category(SimpleNamespace()), "Other")
        self.assertEqual(APPS.app_category(App("editor.desktop", "Editor", "Development;")), "Work")

    def test_search_uses_description_keywords_and_all_words(self):
        browser = App("limen-browser.desktop", "Chromium", "Network;", "Browse the web",
                      ["Internet", "WWW"])
        other = App("game.desktop", "Internet Game", "Game;")
        self.assertEqual(APPS.matching_apps([browser, other], "WEB internet", "All"), [browser])
        self.assertEqual(APPS.matching_apps([browser], "LIMEN-BROWSER", "Internet"), [browser])

    def test_category_and_search_empty_results_are_explicit(self):
        browser = App("browser.desktop", "Browser", "Network;")
        self.assertEqual(APPS.matching_apps([browser], "  ", "All"), [browser])
        self.assertEqual(APPS.matching_apps([browser], "", "Games"), [])
        self.assertEqual(APPS.matching_apps([], "", "All"), [])

    def test_catalog_size_fits_small_and_retina_workareas(self):
        self.assertEqual(APPS.catalog_size(1280, 720), (820, 620))
        self.assertEqual(APPS.catalog_size(640, 360), (608, 296))
        self.assertEqual(APPS.catalog_size(800, 480), (768, 416))

    def test_activation_uses_visible_row_reference_after_inventory_reorders(self):
        shown = App("a.desktop", "First")
        replacement = App("b.desktop", "Replacement")
        catalog = object.__new__(APPS.AppCatalog)
        catalog.apps = [replacement, shown]
        catalog.destroy = Mock()
        catalog.launch(None, SimpleNamespace(app=shown))
        shown.launch.assert_called_once_with([], None)
        replacement.launch.assert_not_called()
        catalog.destroy.assert_called_once()

    def test_enter_with_no_results_launches_nothing(self):
        catalog = object.__new__(APPS.AppCatalog)
        catalog.rows = SimpleNamespace(get_selected_children=lambda: [])
        catalog.launch = Mock()
        catalog.activate_selected()
        catalog.launch.assert_not_called()

    def test_second_activation_presents_existing_catalogue(self):
        existing = Mock()
        application = SimpleNamespace(get_active_window=lambda: existing)
        with patch.object(APPS, "AppCatalog") as create:
            APPS.activate_catalog(application)
            create.assert_not_called()
        existing.present.assert_called_once()

    def test_first_activation_creates_one_application_window(self):
        application = SimpleNamespace(get_active_window=lambda: None)
        with patch.object(APPS, "AppCatalog") as create:
            APPS.activate_catalog(application)
            create.assert_called_once_with(application)
            create.return_value.show_all.assert_called_once()
            create.return_value.present.assert_called_once()


if __name__ == "__main__":
    unittest.main()
