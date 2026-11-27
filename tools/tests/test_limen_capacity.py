"""Standalone recorder integration checks; takes an explicitly built native tool.

LIMEN_CAPACITY_BINARY=/absolute/path/limen-capacity python3 -m unittest ...
No VM, GUI, privileges, network or product build required.
"""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


@unittest.skipUnless(os.environ.get('LIMEN_CAPACITY_BINARY'), 'set LIMEN_CAPACITY_BINARY')
class Capacity(unittest.TestCase):
    def run_tool(self, *args, check=True):
        return subprocess.run([os.environ['LIMEN_CAPACITY_BINARY'], *map(str, args)],
                              capture_output=True, text=True, check=check)

    def test_counter_units_and_pid_reuse(self):
        self.assertIn('8 tests passed', self.run_tool('test').stdout)

    def test_probe_is_one_json_document_without_paths_or_serials(self):
        inventory = json.loads(self.run_tool('probe').stdout)
        self.assertGreater(inventory['memory_bytes'], 0)
        self.assertGreater(inventory['physical_cores'], 0)
        self.assertEqual(len(inventory['perflevels']), inventory['perflevels_reported'])
        self.assertTrue(inventory['gpu'])
        self.assertNotIn('/Users/', json.dumps(inventory))
        self.assertNotIn('serial', json.dumps(inventory).lower())

    def test_record_deltas_and_refuse_overwrite(self):
        with tempfile.TemporaryDirectory() as folder:
            file = Path(folder) / 'samples.jsonl'
            self.run_tool('record', file, 1, .25)
            original = file.read_bytes()
            rows = [json.loads(line) for line in original.splitlines()]
            self.assertEqual(rows[0]['kind'], 'inventory')
            samples = rows[1:]
            self.assertGreaterEqual(len(samples), 4)
            self.assertIsNone(samples[0]['interval_seconds'])
            for row in samples[1:]:
                self.assertGreater(row['interval_seconds'], 0)
                recorder = next(p for p in row['processes'] if p['role'] == 'recorder')
                self.assertGreaterEqual(recorder['user_cpu_percent'], 0)
                # Cross-check independent task-info counter deltas, including kernel CPU.
                old = next(p for p in samples[samples.index(row)-1]['processes']
                           if p['pid'] == recorder['pid'])
                for kind in ('user', 'kernel'):
                    ticks = recorder[f'task_{kind}_ticks'] - old[f'task_{kind}_ticks']
                    cpu = 100 * ticks * row['ns_per_tick'] / (row['interval_seconds'] * 1e9)
                    self.assertLess(abs(cpu - recorder[f'{kind}_cpu_percent']), .5)
            self.assertNotEqual(self.run_tool('record', file, 1, check=False).returncode, 0)
            self.assertEqual(file.read_bytes(), original)

    def test_invalid_intervals_and_duration_do_not_create_files(self):
        with tempfile.TemporaryDirectory() as folder:
            file = Path(folder) / 'no-file'
            for seconds, interval in [('nan', '2'), ('0', '2'), ('1x', '2'),
                                      ('1', 'nan'), ('1', '.01'), ('1', '61')]:
                self.assertEqual(self.run_tool('record', file, seconds, interval,
                                              check=False).returncode, 2)
                self.assertFalse(file.exists())


if __name__ == '__main__':
    unittest.main()
