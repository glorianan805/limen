import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock
import subprocess

TOOLS = Path(__file__).resolve().parents[1]
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

from validation_interaction import (  # noqa: E402
    INPUT_KEY_TARGET_WINDOW_RE,
    INPUT_TARGET_WINDOW_RE,
    INPUT_WINDOW_RE,
    InteractionExecutionError,
    InteractionScriptError,
    JsonlRecorder,
    MAX_ACTIONS,
    MacOSInteractionBackend,
    execute_script,
    load_script,
    parse_script,
)


class CaptureOnlyTests(unittest.TestCase):
    def setUp(self):
        self.backend = MacOSInteractionBackend.__new__(MacOSInteractionBackend)
        self.backend.capture_only = True

    def test_capture_only_backend_refuses_focus_before_calling_appkit(self):
        with self.assertRaisesRegex(InteractionExecutionError, 'capture-only'):
            self.backend.focus_window()

    def test_capture_only_backend_refuses_key_down_and_key_up(self):
        for pressed in (True, False):
            with self.subTest(pressed=pressed):
                with self.assertRaisesRegex(InteractionExecutionError, 'capture-only'):
                    self.backend.key_event('a', pressed)

    def test_capture_only_backend_refuses_unicode_input(self):
        with self.assertRaisesRegex(InteractionExecutionError, 'capture-only'):
            self.backend.text_input('probe')

    def test_capture_only_backend_refuses_mouse_event_creation(self):
        with self.assertRaisesRegex(InteractionExecutionError, 'capture-only'):
            self.backend._post_mouse(1, (10, 10), 0)

    def test_capture_only_uses_logged_window_metadata_without_accessibility(self):
        with tempfile.TemporaryDirectory() as directory:
            self.backend.capture_dir = Path(directory)
            self.backend.checkpoints = {}
            self.backend._native_window_info = mock.Mock(return_value={'window_number': 42})
            self.backend._window = mock.Mock(side_effect=AssertionError('AX must not run'))
            self.backend._capture_exact_window = lambda path: path.write_bytes(b'window pixels')

            path, digest = self.backend.capture('background')

            self.assertEqual(path.read_bytes(), b'window pixels')
            self.assertEqual(len(digest), 64)
            self.backend._window.assert_not_called()


class MockBackend:
    def __init__(self, *, window=True, transition_after_key=False):
        self.window = window
        self.transition_after_key = transition_after_key
        self.changed = False
        self.focused = False
        self.moves = []
        self.clicks = []
        self.keys = []
        self.checkpoints = {}

    def wait_window(self, _title_contains, _timeout_ms):
        return self.window

    def focus_window(self):
        self.focused = True

    def pointer_move(self, x_milli, y_milli):
        self.moves.append((x_milli, y_milli))

    def pointer_move_relative(self, dx, dy):
        self.moves.append(("relative", dx, dy))

    def pointer_move_guest(self, x_milli, y_milli, _timeout_ms, _tolerance_px):
        self.moves.append(("guest", x_milli, y_milli))
        return (733, 548)

    def pointer_click(self, button, count):
        self.clicks.append((button, count))

    def key_event(self, key, pressed):
        self.keys.append((key, pressed))
        if self.transition_after_key and key == "return" and not pressed:
            self.changed = True

    def text_input(self, text):
        self.keys.append((text, True))

    def capture(self, checkpoint):
        self.checkpoints[checkpoint] = self.changed
        return Path(f"/{checkpoint}.png"), "0" * 64

    def wait_visual_transition(self, checkpoint, _timeout_ms, _min_changed_milli):
        if checkpoint not in self.checkpoints:
            raise AssertionError(checkpoint)
        return 250 if self.changed != self.checkpoints[checkpoint] else None

    def wait_visual_state(
        self,
        checkpoint,
        expected_dhash,
        _timeout_ms,
        _max_distance,
        expected_ahash=None,
        _max_ahash_distance=64,
    ):
        self.checkpoints[checkpoint] = self.changed
        return ("1" * 64, 0, 0 if expected_ahash is not None else None) if expected_dhash == "0123456789abcdef" else None

    def observe_visual_activity(
        self,
        duration_ms,
        _sample_interval_ms,
        _min_changed_milli,
        min_active_samples,
    ):
        return {
            "duration_ms": duration_ms,
            "observed_ms": duration_ms,
            "samples": max(min_active_samples, 2),
            "active_samples": min_active_samples,
            "max_changed_milli": 125,
        }


class ValidationInteractionTests(unittest.TestCase):
    def test_key_target_feedback_binds_to_exact_native_window(self):
        self.assertEqual(
            INPUT_KEY_TARGET_WINDOW_RE.findall(
                "LIMEN_INPUT_STAGE:appkit-received:event=NSEventType(2):"
                "event_window=23900:target_window=23900:target_key=true"
            ),
            ["23900"],
        )

        backend = object.__new__(MacOSInteractionBackend)
        backend._native_window_number = lambda: 23900
        backend._trace_text = lambda: (
            "target_window=23899:target_key=true\n"
            "target_window=23900:target_key=true\n"
        )
        self.assertTrue(backend._trace_reports_key_window())

    def test_window_lookup_falls_back_to_exact_logged_native_window(self):
        backend = object.__new__(MacOSInteractionBackend)
        backend.pid = 123
        backend._applescript = lambda _body: ""
        backend._native_window_bounds = lambda: (10, 20, 1280, 720)
        self.assertEqual(backend._window(), (10, 20, 1280, 720, ""))
        self.assertIsNone(backend._window("Limen"))

    def test_ksl_scenario_does_not_qualify_unreviewed_gameplay(self):
        scenario_path = TOOLS / "validation-scenarios/ksl-first-run.json"
        duplicate_path = TOOLS / "validation-scripts/ksl-first-run.json"
        self.assertEqual(scenario_path.read_text(), duplicate_path.read_text())

        script = load_script(scenario_path)
        checkpoint_actions = [
            (action.kind, action.parameters.get("checkpoint"))
            for action in script.actions
            if "checkpoint" in action.parameters
        ]
        self.assertEqual(
            checkpoint_actions,
            [
                ("wait-visual-state", "configuration"),
                ("wait-visual-transition", "configuration"),
                ("capture", "eux-splash"),
                ("wait-visual-state", "start-game"),
                ("wait-visual-transition", "start-game"),
                ("wait-visual-state", "taxi-tutorial"),
                ("wait-visual-transition", "taxi-tutorial"),
                ("wait-visual-state", "tutorial-dismissed"),
                ("capture", "driving-start"),
                ("wait-visual-transition", "driving-start"),
                ("capture", "driving"),
                ("capture", "sustained-driving"),
            ],
        )
        roles = set()
        for action in script.actions:
            role = action.parameters.get("qualification_role")
            if role is not None:
                roles.add(role)
            roles.update(action.parameters.get("qualification_roles", []))
        self.assertEqual(
            roles,
            {"configuration-completed"},
        )
        action_kinds = [action.kind for action in script.actions]
        semantic_pointer_targets = [
            index
            for index, action in enumerate(script.actions)
            if action.kind == "pointer-move-guest"
        ]
        self.assertEqual(len(semantic_pointer_targets), 2)
        for pointer_index in semantic_pointer_targets:
            self.assertEqual(script.actions[pointer_index + 1].kind, "pointer-click")
        start_game_pointer = semantic_pointer_targets[1]
        self.assertEqual(script.actions[start_game_pointer].parameters["y_milli"], 680)
        self.assertEqual(
            script.actions[start_game_pointer + 2].parameters["checkpoint"], "start-game"
        )
        tutorial_return = next(
            index
            for index, action in enumerate(script.actions)
            if action.kind == "key-press" and action.parameters.get("key") == "return"
        )
        self.assertEqual(script.actions[tutorial_return - 1].kind, "focus-window")
        self.assertEqual(script.actions[tutorial_return + 1].parameters["duration_ms"], 100)
        self.assertEqual(script.actions[tutorial_return + 2].kind, "key-release")
        self.assertEqual(
            script.actions[tutorial_return + 3].parameters["checkpoint"], "taxi-tutorial"
        )
        w_down = next(
            index
            for index, action in enumerate(script.actions)
            if action.kind == "key-press" and action.parameters.get("key") == "w"
        )
        self.assertEqual(script.actions[w_down + 1].kind, "delay")
        self.assertEqual(script.actions[w_down + 1].parameters["duration_ms"], 2000)
        self.assertEqual(script.actions[w_down + 2].kind, "key-release")
        activity = next(
            action for action in script.actions if action.kind == "observe-visual-activity"
        )
        self.assertGreaterEqual(activity.parameters["duration_ms"], 10_000)
        self.assertIn("pointer-move-guest", action_kinds)
        self.assertLessEqual(script.declared_wait_ms, 120_000)

    def test_native_window_trace_prefers_explicit_window_marker(self):
        text = "\n".join(
            [
                "LIMEN_INPUT_STAGE:appkit-received:event=x:target_window=41:target_key=true",
                "LIMEN_INPUT_WINDOW:number=73",
            ]
        )
        self.assertEqual(INPUT_WINDOW_RE.findall(text), ["73"])
        self.assertEqual(INPUT_TARGET_WINDOW_RE.findall(text), ["41"])

    def test_parser_is_bounded_and_rejects_generic_or_unsafe_actions(self):
        with self.assertRaises(InteractionScriptError):
            parse_script({"schema_version": 1, "actions": [{"action": "shell", "cmd": "id"}]})
        with self.assertRaises(InteractionScriptError):
            parse_script(
                {
                    "schema_version": 1,
                    "actions": [{"action": "delay", "duration_ms": 1}] * (MAX_ACTIONS + 1),
                }
            )
        with self.assertRaises(InteractionScriptError):
            parse_script(
                {"schema_version": 1, "actions": [{"action": "text-input", "text": "ok\nrm"}]}
            )
        with self.assertRaises(InteractionScriptError):
            parse_script(
                {
                    "schema_version": 1,
                    "actions": [
                        {"action": "wait-window", "timeout_ms": 30_000},
                        {"action": "wait-window", "timeout_ms": 30_000},
                        {"action": "wait-window", "timeout_ms": 60_000},
                        {"action": "delay", "duration_ms": 1},
                    ],
                }
            )

    def test_timeout_is_a_failed_action_with_timestamped_trace(self):
        script = parse_script(
            {"schema_version": 1, "actions": [{"action": "wait-window", "timeout_ms": 10}]}
        )
        with tempfile.TemporaryDirectory() as temporary:
            trace = Path(temporary) / "trace.jsonl"
            with self.assertRaisesRegex(InteractionExecutionError, "timed out"):
                execute_script(script, MockBackend(window=False), JsonlRecorder(trace))
            records = [json.loads(line) for line in trace.read_text().splitlines()]
        self.assertEqual([record["status"] for record in records], ["started", "failed"])
        self.assertTrue(all(record["timestamp_utc"].endswith("Z") for record in records))

    def test_mock_ksl_dialog_transition_uses_bounded_native_input_sequence(self):
        script = parse_script(
            {
                "schema_version": 1,
                "actions": [
                    {"action": "wait-window", "timeout_ms": 1000},
                    {"action": "focus-window"},
                    {"action": "capture", "checkpoint": "configuration"},
                    {"action": "pointer-move", "x_milli": 500, "y_milli": 700},
                    {"action": "pointer-click", "button": "left"},
                    {"action": "pointer-move-relative", "dx": -100, "dy": 200},
                    {
                        "action": "pointer-move-guest",
                        "x_milli": 573,
                        "y_milli": 763,
                        "timeout_ms": 1000,
                        "tolerance_px": 4,
                    },
                    {"action": "key-press", "key": "return"},
                    {"action": "key-release", "key": "return"},
                    {
                        "action": "wait-visual-transition",
                        "checkpoint": "configuration",
                        "timeout_ms": 1000,
                        "min_changed_milli": 50,
                    },
                ],
            }
        )
        backend = MockBackend(transition_after_key=True)
        with tempfile.TemporaryDirectory() as temporary:
            summary = execute_script(
                script,
                backend,
                JsonlRecorder(Path(temporary) / "trace.jsonl"),
                sleep=lambda _seconds: None,
            )
        self.assertTrue(summary.window_observed)
        self.assertTrue(summary.application_state_changed)
        self.assertTrue(backend.focused)
        self.assertEqual(
            backend.moves,
            [(500, 700), ("relative", -100, 200), ("guest", 573, 763)],
        )
        self.assertEqual(backend.clicks, [("left", 1)])
        self.assertEqual(backend.keys, [("return", True), ("return", False)])
        self.assertEqual(summary.attempted, summary.completed)

    def test_relative_pointer_move_is_bounded_and_nonzero(self):
        for action in (
            {"action": "pointer-move-relative", "dx": 4097, "dy": 0},
            {"action": "pointer-move-relative", "dx": 0, "dy": 0},
        ):
            with self.assertRaises(InteractionScriptError):
                parse_script({"schema_version": 1, "actions": [action]})

    def test_guest_pointer_move_has_bounded_feedback_wait(self):
        with self.assertRaises(InteractionScriptError):
            parse_script(
                {
                    "schema_version": 1,
                    "actions": [
                        {
                            "action": "pointer-move-guest",
                            "x_milli": 500,
                            "y_milli": 500,
                            "timeout_ms": 10_001,
                        }
                    ],
                }
            )

    def test_visual_state_and_activity_actions_are_bounded_and_traced(self):
        script = parse_script(
            {
                "schema_version": 1,
                "actions": [
                    {
                        "action": "wait-visual-state",
                        "checkpoint": "gameplay",
                        "dhash": "0123456789abcdef",
                        "max_distance": 4,
                        "timeout_ms": 1000,
                        "qualification_roles": ["gameplay-scene", "rendering-correct"],
                    },
                    {
                        "action": "observe-visual-activity",
                        "duration_ms": 2000,
                        "sample_interval_ms": 500,
                        "min_changed_milli": 2,
                        "min_active_samples": 2,
                    },
                ],
            }
        )
        with tempfile.TemporaryDirectory() as temporary:
            trace = Path(temporary) / "trace.jsonl"
            summary = execute_script(
                script,
                MockBackend(),
                JsonlRecorder(trace),
                sleep=lambda _seconds: None,
            )
            records = [json.loads(line) for line in trace.read_text().splitlines()]
        completed = [record for record in records if record["status"] == "completed"]
        self.assertEqual(summary.completed, 2)
        self.assertEqual(
            completed[0]["detail"]["qualification_roles"],
            ["gameplay-scene", "rendering-correct"],
        )
        self.assertEqual(completed[0]["detail"]["distance"], 0)
        self.assertEqual(completed[1]["detail"]["observed_ms"], 2000)
        self.assertEqual(completed[1]["detail"]["active_samples"], 2)

    def test_visual_state_rejects_untrusted_role_or_hash(self):
        for action in (
            {
                "action": "wait-visual-state",
                "checkpoint": "gameplay",
                "dhash": "not-a-hash",
                "timeout_ms": 1000,
            },
            {
                "action": "wait-visual-state",
                "checkpoint": "gameplay",
                "dhash": "0123456789abcdef",
                "timeout_ms": 1000,
                "qualification_role": "anything-goes",
            },
            {
                "action": "wait-visual-state",
                "checkpoint": "gameplay",
                "dhash": "0123456789abcdef",
                "timeout_ms": 1000,
                "qualification_roles": ["gameplay-scene", "anything-goes"],
            },
        ):
            with self.assertRaises(InteractionScriptError):
                parse_script({"schema_version": 1, "actions": [action]})

    def test_visual_transition_role_is_limited_to_gameplay_input_response(self):
        with self.assertRaises(InteractionScriptError):
            parse_script(
                {
                    "schema_version": 1,
                    "actions": [
                        {"action": "capture", "checkpoint": "before"},
                        {
                            "action": "wait-visual-transition",
                            "checkpoint": "before",
                            "timeout_ms": 1000,
                            "qualification_role": "gameplay-scene",
                        },
                    ],
                }
            )


class NativeHarnessTests(unittest.TestCase):
    def backend(self, directory):
        backend = MacOSInteractionBackend.__new__(MacOSInteractionBackend)
        backend.pid = 123
        backend.capture_dir = Path(directory)
        backend.cg = mock.Mock()
        backend.cf = mock.Mock()
        backend._require_frontmost = mock.Mock()
        backend.focus_window = mock.Mock()
        backend.cg.CGEventSourceFlagsState.return_value = 0
        backend.cg.CGEventSourceCreate.return_value = 99
        backend.cg.CGEventCreateKeyboardEvent.return_value = 100
        backend.cg.CGEventGetFlags.return_value = 0
        return backend

    def test_private_zero_modifier_key_uses_normal_hid_post(self):
        with tempfile.TemporaryDirectory() as directory:
            backend = self.backend(directory)
            backend.key_event("space", True)
            backend.cg.CGEventSourceCreate.assert_called_once_with(-1)
            backend.cg.CGEventCreateKeyboardEvent.assert_called_once_with(99, 49, True)
            backend.cg.CGEventSetFlags.assert_called_once_with(100, 0)
            backend.cg.CGEventPost.assert_called_once_with(0, 100)
            self.assertEqual(backend.cf.CFRelease.call_args_list, [mock.call(100), mock.call(99)])

    def test_held_host_modifier_refuses_key_without_releasing_user_state(self):
        with tempfile.TemporaryDirectory() as directory:
            backend = self.backend(directory)
            backend.cg.CGEventSourceFlagsState.return_value = 1 << 19
            with mock.patch("validation_interaction.time.monotonic", side_effect=[0, 6]), self.assertRaisesRegex(
                InteractionExecutionError, "modifiers are held after 5s"
            ):
                backend.key_event("space", True)
            backend.cg.CGEventPost.assert_not_called()
            backend.cg.CGEventSourceCreate.assert_not_called()

    def test_modifier_wait_posts_key_after_user_releases_modifier(self):
        with tempfile.TemporaryDirectory() as directory:
            backend = self.backend(directory)
            backend.cg.CGEventSourceFlagsState.side_effect = [0, 1 << 19, 0, 0]
            with mock.patch("validation_interaction.time.sleep") as sleep:
                backend.key_event("space", True)
            sleep.assert_called_once()
            backend.cg.CGEventPost.assert_called_once_with(0, 100)
            events = (Path(directory) / "native-events.jsonl").read_text()
            self.assertIn('"stage": "modifier-wait-clean"', events)

    def test_modifier_wait_stops_if_owned_window_loses_focus(self):
        with tempfile.TemporaryDirectory() as directory:
            backend = self.backend(directory)
            backend.cg.CGEventSourceFlagsState.return_value = 1 << 18
            backend._require_frontmost.side_effect = [None, InteractionExecutionError("focus lost")]
            with mock.patch("validation_interaction.time.sleep"), self.assertRaisesRegex(
                InteractionExecutionError, "focus lost"
            ):
                backend.wait_for_clean_modifiers()
            backend.cg.CGEventPost.assert_not_called()

    def test_guest_window_cycle_uses_private_alt_tab_and_releases_alt(self):
        from profiling_input import cycle_guest_window

        with tempfile.TemporaryDirectory() as directory:
            backend = self.backend(directory)
            with mock.patch("profiling_input.time.sleep"):
                cycle_guest_window(backend)
            self.assertEqual(
                backend.cg.CGEventCreateKeyboardEvent.call_args_list,
                [mock.call(99, 58, True), mock.call(99, 48, True),
                 mock.call(99, 48, False), mock.call(99, 58, False)],
            )
            self.assertEqual(backend.cg.CGEventPost.call_count, 4)

    def test_capture_retries_same_owned_window_and_records_stderr(self):
        with tempfile.TemporaryDirectory() as directory:
            backend = self.backend(directory)
            backend._native_window_number = lambda: 7
            backend._native_window_info = lambda: {"window_number": 7, "owner_pid": 123, "onscreen": True}
            backend.focus_window = mock.Mock()
            output = Path(directory) / "test.png"
            def capture(command, **kwargs):
                if not backend.focus_window.called:
                    return subprocess.CompletedProcess(command, 1, "", "could not create image from window")
                output.write_bytes(b"captured image")
                return subprocess.CompletedProcess(command, 0, "", "")
            with mock.patch("validation_interaction.subprocess.run", side_effect=capture) as run:
                backend._capture_exact_window(output)
            self.assertEqual(run.call_count, 2)
            self.assertTrue(all("-l7" in row.args[0] for row in run.call_args_list))
            self.assertIn("could not create image", (Path(directory) / "native-events.jsonl").read_text())

    def test_capture_never_substitutes_a_different_window(self):
        with tempfile.TemporaryDirectory() as directory:
            backend = self.backend(directory)
            backend._native_window_number = lambda: 7
            backend._native_window_info = lambda: {"window_number": 8, "owner_pid": 123}
            with mock.patch("validation_interaction.subprocess.run") as run:
                with self.assertRaisesRegex(InteractionExecutionError, "no longer belongs"):
                    backend._capture_exact_window(Path(directory) / "capture.png")
                run.assert_not_called()

    def test_background_capture_failure_never_activates_the_window(self):
        with tempfile.TemporaryDirectory() as directory:
            backend = self.backend(directory)
            backend.allow_capture_focus = False
            backend._native_window_number = lambda: 7
            backend._native_window_info = lambda: {
                'window_number': 7, 'owner_pid': 123, 'onscreen': True,
            }
            backend.focus_window = mock.Mock()
            failed = subprocess.CompletedProcess([], 1, '', 'window disappeared')
            with mock.patch('validation_interaction.subprocess.run', return_value=failed):
                with self.assertRaisesRegex(InteractionExecutionError, 'focus retry disabled'):
                    backend._capture_exact_window(Path(directory) / 'capture.png')
            backend.focus_window.assert_not_called()

    def test_background_capture_never_raises_an_offscreen_window(self):
        with tempfile.TemporaryDirectory() as directory:
            backend = self.backend(directory)
            backend.allow_capture_focus = False
            backend._native_window_number = lambda: 7
            backend._native_window_info = lambda: {
                'window_number': 7, 'owner_pid': 123, 'onscreen': False,
            }
            backend.focus_window = mock.Mock()
            with mock.patch('validation_interaction.subprocess.run') as capture:
                with self.assertRaisesRegex(InteractionExecutionError, 'refused to raise'):
                    backend._capture_exact_window(Path(directory) / 'capture.png')
                capture.assert_not_called()
            backend.focus_window.assert_not_called()

    def test_stale_key_window_trace_cannot_override_current_foreground_pid(self):
        with tempfile.TemporaryDirectory() as directory:
            backend = self.backend(directory)
            backend._appkit_script = mock.Mock(return_value="456")
            backend._trace_reports_key_window = mock.Mock(return_value=True)
            backend._applescript = mock.Mock(return_value="Test-owned window")
            with self.assertRaisesRegex(InteractionExecutionError, "not frontmost"):
                MacOSInteractionBackend._require_frontmost(backend)
            backend._trace_reports_key_window.assert_not_called()

    def test_focus_loss_records_app_identity_without_publishing_window_title(self):
        with tempfile.TemporaryDirectory() as directory:
            backend = self.backend(directory)
            backend._appkit_script = mock.Mock(side_effect=[
                '456', '{"pid":456,"name":"Browser","bundle_id":"example.browser"}',
            ])
            backend._applescript = mock.Mock(return_value='Private browsing title')
            with self.assertRaisesRegex(InteractionExecutionError, 'not frontmost'):
                MacOSInteractionBackend._require_frontmost(backend)
            text = (Path(directory) / 'native-events.jsonl').read_text()
            self.assertIn('example.browser', text)
            self.assertIn('window_title_sha256', text)
            self.assertNotIn('Private browsing title', text)

    def test_focus_reactivates_after_a_transient_foreground_miss(self):
        with tempfile.TemporaryDirectory() as directory:
            backend = self.backend(directory)
            backend._appkit_script = mock.Mock()
            backend._applescript = mock.Mock()
            backend._require_frontmost.side_effect = [
                InteractionExecutionError("not frontmost"),
                InteractionExecutionError("not frontmost"),
                None,
            ]
            with mock.patch("validation_interaction.time.sleep"):
                MacOSInteractionBackend.focus_window(backend)
            self.assertEqual(backend._appkit_script.call_count, 2)
            self.assertEqual(backend._require_frontmost.call_count, 3)

    def test_focus_does_not_reactivate_an_already_frontmost_vmm(self):
        with tempfile.TemporaryDirectory() as directory:
            backend = self.backend(directory)
            backend._appkit_script = mock.Mock()
            backend._applescript = mock.Mock()

            MacOSInteractionBackend.focus_window(backend)

            backend._appkit_script.assert_not_called()
            backend._applescript.assert_not_called()

    def test_pointer_targets_logged_window_bounds_instead_of_ax_window_one(self):
        with tempfile.TemporaryDirectory() as directory:
            backend = self.backend(directory)
            backend._native_window_bounds = lambda: (100, 200, 640, 392)
            backend._native_window_number = lambda: 7
            backend._window = mock.Mock(side_effect=AssertionError("AX window used"))
            self.assertEqual(backend._point(500, 500), (420, 396))
            backend._window.assert_not_called()


if __name__ == "__main__":
    unittest.main()
