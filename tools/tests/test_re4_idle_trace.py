"""Guard the interval accounting used to decide whether the GPU is idle."""
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import re4_idle_trace
import re4_decode_stats


class TraceAccounting(unittest.TestCase):
    def test_nested_rows_overlap_and_recovered_owner(self):
        def gpu(start, duration, submission, process, depth=0):
            return dict(start=start*1000000, duration=duration*1000000,
                        **{'state': 'Active', 'event-depth': depth,
                           'gpu-submission-id': submission, 'process': process,
                           'channel-name': 'Compute', 'start-latency': 0})
        tables = {
            'metal-gpu-intervals': [gpu(0, 4, 1, 'renderer (7)'),
                                    gpu(0, 4, 1, 'renderer (7)', 1),
                                    gpu(2, 4, 2, 'other (8)'), gpu(8, 2, 3, None)],
            'metal-gpu-submission-to-command-buffer-id': [
                {'gpu-submission-id': 3, 'pid': 7, 'cmdbuffer-id': 42}],
        }
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            for name in tables:
                (root/(name+'.xml')).touch()
            with patch.object(re4_idle_trace, 'table', side_effect=lambda p: tables[p.stem]):
                result = re4_idle_trace.analyze(root, 7)
        self.assertEqual(result['wall_ms'], 10)
        self.assertEqual(result['busy_ms'], 8)
        self.assertEqual(result['busy_percent'], 80)
        self.assertEqual(result['target_busy_ms'], 6)
        self.assertEqual(result['target_busy_percent'], 60)
        self.assertEqual(result['recovered_rows'], {'joined:7': 1})
        self.assertEqual(result['gaps_ms']['total'], 2)

    def test_descriptor_aggregates_keep_modes_and_partial_blocks_separate(self):
        rows = [dict(pid=7, object=9, event=26, frame=1024, a=0,
                     ns=1000000000, b=5120, c=10000000, d=0),
                dict(pid=7, object=9, event=26, frame=1024, a=1000000000,
                     ns=2000000000, b=5120, c=8000000, d=1),
                dict(pid=7, object=9, event=26, frame=0, a=0,
                     ns=2000000000, b=5, c=80, d=0)]
        with patch.object(re4_decode_stats, 'read_ring', return_value=(
                rows, dict(stream='host-decode'))):
            result = re4_decode_stats.summarize([Path('snapshot.bin')])
        off, on = result['rings']
        self.assertEqual((off['commands'], off['locks'], off['decode_ms']), (1024, 5120, 10))
        self.assertEqual((on['commands'], on['locks'], on['decode_ms']), (1024, 1024, 8))


if __name__ == '__main__':
    unittest.main()
