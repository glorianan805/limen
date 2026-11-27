from pathlib import Path
import json
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import profiling_input


class OwnedWindowResolutionTests(unittest.TestCase):
    def setUp(self):
        self.bounds = [50, 75, 1280, 720]
        self.home = dict(id=7, pid=42, layer=0, bounds=self.bounds)

    def test_exact_owned_home_bounds_select_the_window(self):
        settings = dict(id=8, pid=42, layer=0, bounds=[100, 100, 600, 400])
        window = profiling_input.owned_window_at_bounds([settings, self.home], 42, self.bounds)
        self.assertEqual(window, 7)

    def test_another_process_at_the_same_bounds_is_rejected(self):
        other = dict(self.home, pid=99)
        with self.assertRaisesRegex(RuntimeError, 'no unique owned'):
            profiling_input.owned_window_at_bounds([other], 42, self.bounds)

    def test_two_owned_windows_at_the_same_bounds_are_rejected(self):
        duplicate = dict(self.home, id=9)
        with self.assertRaisesRegex(RuntimeError, 'no unique owned'):
            profiling_input.owned_window_at_bounds([self.home, duplicate], 42, self.bounds)

    def test_a_nonstandard_layer_is_rejected(self):
        overlay = dict(self.home, layer=1)
        with self.assertRaisesRegex(RuntimeError, 'no unique owned'):
            profiling_input.owned_window_at_bounds([overlay], 42, self.bounds)


class NonvisualDiagnosticTests(unittest.TestCase):
    def test_background_capture_uses_the_host_log_without_ax_or_swift_queries(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            host_log = directory / 'host.log'
            host_log.write_text('target_window=7\n')
            with mock.patch.object(profiling_input, 'MacOSInteractionBackend') as native:
                with mock.patch.object(profiling_input.subprocess, 'check_output') as query:
                    controls = profiling_input.backend(42, directory, capture_only=True,
                                                       host_log=host_log)

            native.assert_called_once_with(42, directory, host_log, capture_only=True)
            query.assert_not_called()
            self.assertFalse(controls.allow_capture_focus)

    def test_background_capture_resolves_an_owned_window_without_activating_it(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            host_log = directory / 'host.log'
            host_log.write_text('Metal presentation ready\n')
            with mock.patch.object(profiling_input, 'MacOSInteractionBackend') as native:
                with mock.patch.object(profiling_input.subprocess, 'check_output',
                                       return_value='[7]') as query:
                    controls = profiling_input.backend(42, directory, capture_only=True,
                                                       host_log=host_log)
            identity = directory / 'window.txt'
            self.assertEqual(identity.read_text(), 'target_window=7\n')
            native.assert_called_once_with(42, directory, identity, capture_only=True)
            self.assertFalse(controls.allow_capture_focus)
            self.assertNotIn('activate', query.call_args.args[0][-1])

    def test_background_capture_rejects_ambiguous_owned_windows(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            host_log = directory / 'host.log'
            host_log.write_text('Metal presentation ready\n')
            with mock.patch.object(profiling_input.subprocess, 'check_output',
                                   return_value='[7, 8]'):
                with self.assertRaisesRegex(RuntimeError, 'exactly one owned'):
                    profiling_input.backend(42, directory, capture_only=True, host_log=host_log)

    def test_background_capture_refuses_a_missing_window_identity_log(self):
        with tempfile.TemporaryDirectory() as temporary:
            with self.assertRaisesRegex(ValueError, 'window identity log'):
                profiling_input.backend(42, Path(temporary), capture_only=True)

    def test_skipped_capture_records_the_missing_visual_evidence(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            controls = profiling_input.NoWindowCapture(directory)
            controls.capture('loaded')
            records = (directory / 'skipped-window-captures.jsonl').read_text().splitlines()

            self.assertFalse(controls.allow_capture_focus)
            self.assertEqual(len(records), 1)
            self.assertEqual(json.loads(records[0])['name'], 'loaded')
            self.assertFalse(json.loads(records[0])['captured'])
            self.assertEqual(list(directory.glob('*.png')), [])


class ProfilingKeyTests(unittest.TestCase):
    def test_release_reacquires_focus_after_the_hold(self):
        controls = mock.Mock()

        with mock.patch.object(profiling_input.time, "sleep") as sleep:
            profiling_input.key(controls, "f9")

        self.assertEqual(
            controls.mock_calls,
            [
                mock.call.focus_window(),
                mock.call.key_event("f9", True),
                mock.call.focus_window(),
                mock.call.key_event("f9", False),
            ],
        )
        sleep.assert_called_once_with(0.1)

    def test_failed_focus_recovery_does_not_release_into_another_app(self):
        controls = mock.Mock()
        controls.focus_window.side_effect = [None, RuntimeError("lost focus")]

        with mock.patch.object(profiling_input.time, "sleep"):
            with self.assertRaisesRegex(RuntimeError, "lost focus"):
                profiling_input.key(controls, "f9")

        controls.key_event.assert_called_once_with("f9", True)


class ProfilingCloseTests(unittest.TestCase):
    def test_each_close_event_checks_the_owned_foreground(self):
        controls = mock.Mock()
        controls.cg.CGEventSourceFlagsState.return_value = 0
        controls.cg.CGEventSourceCreate.return_value = 1
        controls.cg.CGEventCreateKeyboardEvent.return_value = 2

        with mock.patch.object(profiling_input.time, "sleep"):
            profiling_input.close(controls)

        calls = controls.mock_calls
        creations = [
            index for index, call in enumerate(calls)
            if call[0] == "cg.CGEventCreateKeyboardEvent"
        ]
        self.assertEqual(len(creations), 4)
        for index in creations:
            self.assertEqual(
                calls[index - 2:index],
                [mock.call.focus_window(), mock.call._require_frontmost()],
            )


class ProfilingResizeTests(unittest.TestCase):
    def test_resize_restores_the_original_owned_window_dimensions(self):
        controls = mock.Mock()
        controls.pid = 123
        controls._native_window_bounds.return_value = (10, 20, 1280, 748)

        with mock.patch.object(profiling_input.time, "sleep"):
            profiling_input.check_input_resize(controls, "f1")

        scripts = [call.args[0] for call in controls._applescript.call_args_list]
        self.assertEqual(len(scripts), 2)
        self.assertIn('unix id is 123', scripts[0])
        self.assertIn('whose name is "Limen"', scripts[0])
        self.assertIn('{1024, 640}', scripts[0])
        self.assertIn('{1280, 748}', scripts[1])
        self.assertEqual(
            controls.capture.call_args_list,
            [mock.call('input-response'), mock.call('resized'),
             mock.call('resize-restored')],
        )

    def test_failed_resized_capture_still_restores_the_window(self):
        controls = mock.Mock()
        controls.pid = 123
        controls._native_window_bounds.return_value = (10, 20, 1280, 748)
        controls.capture.side_effect = [None, RuntimeError('capture failed')]

        with mock.patch.object(profiling_input.time, "sleep"):
            with self.assertRaisesRegex(RuntimeError, 'capture failed'):
                profiling_input.check_input_resize(controls, "f1")

        self.assertIn('{1280, 748}', controls._applescript.call_args_list[-1].args[0])


if __name__ == "__main__":
    unittest.main()
