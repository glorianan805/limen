"""Don't let a misloaded driver turn diagnostic gaps into a driver finding."""
import sys
from pathlib import Path
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from check_guest_display import ROOT, driver_trace_proof, present_trace_summary
from graphics_backends import host_vulkan_lane


class DriverTraceTests(unittest.TestCase):
    def setUp(self):
        self.paths = sorted((ROOT / name).resolve() for name in host_vulkan_lane('kosmickrisp').identity_artifacts if name.endswith('.dylib'))

    def trace(self, paths, pid=7):
        return ''.join(f'dyld[{pid}]: <01234567-0123-0123-0123-012345678901> {path}\n' for path in paths)

    def test_pinned_process_is_proven(self):
        self.assertTrue(driver_trace_proof(self.trace(self.paths))['verified'])

    def test_selection_log_and_empty_trace_cannot_prove_loading(self):
        self.assertFalse(driver_trace_proof('using explicit Vulkan library: KosmicKrisp\n')['verified'])

    def test_homebrew_dependency_is_rejected(self):
        paths = [Path('/opt/homebrew/lib/libSPIRV-Tools.dylib') if 'SPIRV' in p.name else p for p in self.paths]
        self.assertFalse(driver_trace_proof(self.trace(paths))['verified'])

    def test_dependencies_in_another_process_do_not_fill_the_gap(self):
        driver = [p for p in self.paths if 'kosmickrisp' in p.name]
        dependencies = [p for p in self.paths if p not in driver]
        self.assertFalse(driver_trace_proof(self.trace(driver) + self.trace(dependencies, pid=8))['verified'])

    def test_an_extra_moltenvk_load_is_rejected(self):
        self.assertFalse(driver_trace_proof(self.trace(self.paths + [Path('/opt/homebrew/lib/libMoltenVK.dylib')]))['verified'])


class PresentTraceTests(unittest.TestCase):
    def event(self, stamp, stage, fields='callback=1:listed=1:timeout=0'):
        return f'LIMEN_XWL_PRESENT:{stamp}:{stage}:window=7:{fields}\n'

    def test_long_interval_without_a_request_is_not_a_lost_callback(self):
        trace = (self.event(548.044, 'flip-commit') + self.event(548.045, 'frame-callback')
                 + self.event(549.034, 'flip-commit') + self.event(549.082, 'frame-callback'))
        summary = present_trace_summary(trace)
        self.assertEqual(summary['maximum_callback_interval_us'], 1037000)
        self.assertEqual(summary['maximum_pending_callback_wait_us'], 48000)

    def test_repeated_flips_do_not_reset_the_pending_callback_clock(self):
        trace = (self.event(1, 'flip-commit') + self.event(1.5, 'flip-commit')
                 + self.event(2.01, 'frame-callback'))
        self.assertEqual(present_trace_summary(trace)['maximum_pending_callback_wait_us'], 1010000)

    def test_empty_trace_is_not_zero_latency_and_fallback_is_counted(self):
        self.assertIsNone(present_trace_summary('')['maximum_pending_callback_wait_us'])
        trace = (self.event(1, 'flip-commit')
                 + self.event(1, 'timer-arm', 'callback=1:listed=1:timeout=1000:top=9:surface=35')
                 + self.event(2, 'timer-fire') + self.event(2.1, 'frame-callback'))
        summary = present_trace_summary(trace)
        self.assertEqual(summary['timer_arms_1000ms'], 1)
        self.assertEqual(summary['timer_fires'], 1)
        self.assertEqual(summary['matched_callback_waits'], 0)


if __name__ == '__main__':
    unittest.main()
