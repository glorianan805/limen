"""CPU fixtures for guest toolbar controls; no services or desktop are started."""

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
import subprocess
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[2]
LOADER = SourceFileLoader('toolbar_window_control', str(ROOT / 'guest/runtime/limen-window-control'))
CONTROL = module_from_spec(spec_from_loader(LOADER.name, LOADER))
LOADER.exec_module(CONTROL)


class GuestControlsTests(unittest.TestCase):
    def setUp(self):
        self.controls = CONTROL.GuestControls(start_worker=False)
        self.levels = {'volume': 70, 'brightness': 90}
        self.uid = patch.object(CONTROL.os, 'getuid', return_value=1000)
        self.uid.start()
        self.addCleanup(self.uid.stop)
        self.runner = patch.object(CONTROL.subprocess, 'run', side_effect=self.command)
        self.run = self.runner.start()
        self.addCleanup(self.runner.stop)

    def command(self, arguments, **kwargs):
        self.assertTrue(self.controls.lock.acquire(blocking=False),
                        'subprocess work must not hold the socket-facing lock')
        self.controls.lock.release()
        control = 'volume' if arguments[0].endswith('limen-volume') else 'brightness'
        if len(arguments) == 3:
            self.levels[control] = int(arguments[2])
        return subprocess.CompletedProcess(arguments, 0, str(self.levels[control]), '')

    @staticmethod
    def request(control='volume', value=55, request_id=1):
        return {'action': 'set-guest-control', 'control': control,
                'value': value, 'request_id': request_id}

    def test_socket_operations_do_not_run_commands_or_invent_initial_values(self):
        self.assertIsNone(self.controls.snapshot()['volume'])
        self.assertIsNone(self.controls.snapshot()['sample_age_ms'])
        self.controls.read()
        self.controls.read()
        self.controls.set(self.request())
        self.run.assert_not_called()
        self.assertTrue(self.controls.wake.is_set())
        self.assertEqual(len(self.controls.pending), 1)

    def test_fixed_commands_keep_complete_desktop_environment_and_bound_time(self):
        self.controls.set(self.request())
        self.controls.set(self.request('brightness', 65, 2))
        self.controls.update()
        self.assertEqual([call.args[0] for call in self.run.call_args_list], [
            ['/usr/local/bin/limen-volume', 'set', '55'],
            ['/usr/local/bin/limen-display-dimmer', '--set', '65'],
            ['/usr/local/bin/limen-volume', 'get'],
            ['/usr/local/bin/limen-display-dimmer', '--get'],
        ])
        for call in self.run.call_args_list:
            self.assertNotIn('env', call.kwargs)
            self.assertNotIn('shell', call.kwargs)
            self.assertEqual(call.kwargs['timeout'], 3)
            self.assertEqual(call.kwargs['stdin'], subprocess.DEVNULL)
        report = self.controls.snapshot()
        self.assertEqual((report['volume'], report['brightness']), (55, 65))
        self.assertEqual({r['request_id'] for r in report['results']}, {1, 2})
        self.assertTrue(all(not result['error'] for result in report['results']))

    def test_invalid_controls_values_identities_and_root_never_run(self):
        for request in [
            self.request('host-volume'), self.request([]), self.request(value=True),
            self.request(value=-1), self.request(value=101),
            self.request(value='50; anything'), self.request('brightness', 19),
            self.request(request_id=0), self.request(request_id=True),
            self.request(request_id=2**64),
        ]:
            with self.assertRaises(ValueError):
                self.controls.set(request)
        with patch.object(CONTROL.os, 'getuid', return_value=0), self.assertRaises(ValueError):
            self.controls.set(self.request())
        self.assertEqual(self.controls.pending, {})
        self.run.assert_not_called()

    def test_duplicates_are_idempotent_and_each_control_has_one_pending_change(self):
        self.controls.set(self.request())
        self.controls.set(self.request())
        with self.assertRaisesRegex(ValueError, 'reused'):
            self.controls.set(self.request(value=45))
        with self.assertRaisesRegex(ValueError, 'still in progress'):
            self.controls.set(self.request(request_id=2))
        self.controls.update()
        count = self.run.call_count
        self.controls.set(self.request())
        self.assertEqual(self.controls.pending, {})
        self.assertEqual(self.run.call_count, count)
        self.controls.set(self.request('brightness', 80, 2))
        self.controls.update()
        self.assertEqual(len(self.controls.snapshot()['results']), 2)

    def test_helper_failure_is_correlated_and_preserves_observed_value(self):
        def failed_set(arguments, **kwargs):
            if len(arguments) == 3:
                return subprocess.CompletedProcess(arguments, 1, '', 'Audio sink unavailable')
            return self.command(arguments, **kwargs)
        self.run.side_effect = failed_set
        self.controls.set(self.request())
        self.controls.update()
        report = self.controls.snapshot()
        self.assertEqual(report['volume'], 70)
        self.assertTrue(report['results'][0]['error'])
        self.assertEqual(report['results'][0]['request_id'], 1)
        self.assertEqual(report['results'][0]['message'], 'Couldn’t make that change. Try again.')

    def test_timeout_is_visible_and_another_control_can_still_be_observed(self):
        def timed_out(arguments, **kwargs):
            if len(arguments) == 3:
                raise subprocess.TimeoutExpired(arguments, 3)
            return self.command(arguments, **kwargs)
        self.run.side_effect = timed_out
        self.controls.set(self.request())
        self.controls.update()
        report = self.controls.snapshot()
        self.assertEqual(report['results'][0]['message'], 'Couldn’t make that change. Try again.')
        self.assertTrue(report['results'][0]['error'])
        self.assertEqual(report['brightness'], 90)
        self.assertEqual(self.controls.busy, {})

    def test_missing_or_malformed_readback_does_not_claim_success(self):
        for output in ['', 'Volume: 0.5', '101', '-1']:
            def missing_readback(arguments, **kwargs):
                if arguments[-1] == 'get':
                    return subprocess.CompletedProcess(arguments, 0, output, '')
                return self.command(arguments, **kwargs)
            self.run.side_effect = missing_readback
            self.controls.set(self.request(request_id=self.run.call_count + 1))
            self.controls.update()
            report = self.controls.snapshot()
            self.assertIsNone(report['volume'])
            self.assertTrue(report['results'][0]['error'])
            self.assertIn('couldn’t confirm', report['results'][0]['message'])

    def test_reading_does_not_freshen_old_samples_and_snapshot_is_detached(self):
        with patch.object(CONTROL.time, 'monotonic', return_value=100):
            self.controls.set(self.request())
            self.controls.update()
        with patch.object(CONTROL.time, 'monotonic', return_value=105):
            self.controls.read()
            report = self.controls.snapshot()
        self.assertEqual(report['sample_age_ms'], 5000)
        report['results'][0]['message'] = 'mutated'
        self.assertNotEqual(self.controls.snapshot()['results'][0]['message'], 'mutated')

    def test_controls_remain_advertised_when_compositor_connection_fails(self):
        service = CONTROL.WindowService()
        service.controls = self.controls
        service.bridge = Mock()
        bridge = service.bridge
        bridge.request.side_effect = OSError('compositor disconnected')
        report = service.request({'action': 'read-guest-controls'})
        self.assertTrue(report['error'])
        self.assertIn('guest_controls', report)
        self.assertTrue(self.controls.wake.is_set())
        self.run.assert_not_called()
        bridge.request.assert_called_once_with({'action': 'list'})
        bridge.sock.close.assert_called_once()


if __name__ == '__main__':
    unittest.main()
