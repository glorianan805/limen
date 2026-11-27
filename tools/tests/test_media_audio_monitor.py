from array import array
import math
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
from types import SimpleNamespace
from media_audio_monitor import Signal, desktop_scheduling
import media_audio_monitor as monitor


class AudioMonitorTests(unittest.TestCase):
    def signal(self, hz=1000, seconds=2, silent=False):
        data = array('h', (0 if silent else int(3000 * math.sin(2 * math.pi * hz * n / 44100))
                          for n in range(int(44100 * seconds)))).tobytes()
        signal = Signal()
        for offset in range(0, len(data), 4096):
            signal.feed(data[offset:offset + 4096])
        return signal.report()

    def test_original_tone_passes(self):
        self.assertTrue(self.signal()['passed'])

    def test_silent_completed_playback_fails(self):
        self.assertFalse(self.signal(silent=True)['passed'])

    def test_truncated_tone_fails(self):
        self.assertFalse(self.signal(seconds=1)['passed'])

    def test_wrong_playback_rate_fails(self):
        self.assertFalse(self.signal(hz=1500)['passed'])

    def scheduling(self, limit=(88, 88), policy=1073741825):
        with tempfile.TemporaryDirectory() as directory:
            proc = Path(directory)
            server = proc / '531'
            task = server / 'task/533'
            task.mkdir(parents=True)
            (server / 'comm').write_text('pipewire\n')
            (task / 'comm').write_text('data-loop.0\n')
            data = [{'type': 'PipeWire:Interface:Core',
                     'info': {'props': {'application.process.id': 531}}}]
            with (patch.object(monitor.subprocess, 'check_output', return_value=json.dumps(data)),
                  patch.object(monitor.resource, 'prlimit', create=True, return_value=limit) as limits,
                  patch.object(monitor.resource, 'RLIMIT_RTPRIO', create=True, new=14),
                  patch.object(monitor.os, 'sched_getscheduler', create=True, return_value=policy),
                  patch.object(monitor.os, 'sched_getparam', create=True,
                               return_value=SimpleNamespace(sched_priority=88)),
                  patch.object(monitor.os, 'SCHED_RESET_ON_FORK', create=True, new=1073741824),
                  patch.object(monitor.os, 'SCHED_FIFO', create=True, new=1)):
                result = desktop_scheduling({}, proc=proc)
                limits.assert_called_once_with(531, 14)
                return result

    def test_connected_server_fifo_with_reset_on_fork_passes(self):
        self.assertTrue(self.scheduling()['passed'])

    def test_ssh_limit_cannot_hide_the_desktop_zero_limit(self):
        self.assertFalse(self.scheduling(limit=(0, 0))['passed'])

    def test_realtime_limit_without_realtime_thread_fails(self):
        self.assertFalse(self.scheduling(policy=0)['passed'])


if __name__ == '__main__':
    unittest.main()
