import json
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from async_compile_waits import analyze


def event(phase, at, thread=10, elapsed=0):
    return 'LIMEN_PIPELINE_FUTURE:' + json.dumps(dict(worker=42, id=7,
        creator_thread=1, thread=thread, phase=phase, count=1,
        result=0, elapsed_ns=elapsed, timestamp_ns=at))


class WaitTests(unittest.TestCase):
    def test_explicit_stage_policy_and_child_lowering_stay_with_the_job(self):
        lines = [event('enqueue', 0), event('begin', 100),
            'LIMEN_MSC_AUDIT:worker=42:thread=10:future=7:stage=4:key=abc:emulation=3:uab=1',
            'LIMEN_MSC_AUDIT:worker=99:thread=10:future=7:stage=4:key=wrong',
            'LIMEN_MSC_LOWERING:worker=50:timestamp-ns=170:stage=4:phase=before:instructions=8:textures=1',
            'LIMEN_MSC_LOWERING:worker=51:timestamp-ns=170:stage=4:phase=wrong:instructions=99:textures=9',
            'LIMEN_KK_MSC_WORKER_PROFILE phase=child pid=50 stage=4 sequence=2 start_ns=160 compile_ns=10',
            'LIMEN_KK_MSC_WORKER_PROFILE phase=parent pid=42 worker=50 thread=10 stage=4 start_ns=110 total_ns=100 serialize_ns=1 acquire_ns=1 roundtrip_ns=80',
            event('end', 300), event('wait', 310, thread=1, elapsed=260)]
        row = analyze(lines, 42)['worst'][0]
        self.assertEqual([p['key'] for p in row['stage_policy']], ['abc'])
        self.assertEqual([p['phase'] for p in row['parents'][0]['lowerings']], ['before'])

    def test_nested_child_and_unrelated_metal_do_not_mix(self):
        lines = [event('enqueue', 0), event('begin', 100),
            'LIMEN_KK_MSC_WORKER_PROFILE phase=startup pid=50 helper_ns=20',
            'LIMEN_KK_MSC_WORKER_PROFILE phase=ready pid=50 converter_load_ns=30',
            'LIMEN_KK_MSC_CONVERSION pid=50 elapsed_ns=5',
            'LIMEN_KK_MSC_WORKER_PROFILE phase=child pid=50 stage=4 sequence=1 start_ns=170 compile_ns=10',
            'LIMEN_KK_MSC_WORKER_PROFILE phase=parent pid=42 worker=50 thread=10 stage=4 start_ns=110 total_ns=100 serialize_ns=1 acquire_ns=1 roundtrip_ns=80',
            'LIMEN_METAL_CACHE_TIMING:worker=99:thread=10:create-ms=999:total-ms=999',
            'LIMEN_METAL_CACHE_TIMING:worker=42:thread=10:create-ms=2:total-ms=3',
            event('end', 300), event('wait', 310, thread=1, elapsed=260)]
        row = analyze(lines, 42)['worst'][0]
        self.assertEqual(row['queue_during_wait_ms'], 50 / 1e6)
        self.assertEqual(row['converter_api_ms'], 5 / 1e6)
        self.assertEqual(row['converter_compile_ms'], 10 / 1e6)
        self.assertEqual(row['worker_startup_ms'], 20 / 1e6)
        self.assertEqual(row['converter_load_ms'], 30 / 1e6)
        self.assertEqual(row['metal_compile_ms'], 2)

    def test_unmatched_child_is_unknown(self):
        row = analyze([event('enqueue', 0), event('begin', 1),
            'LIMEN_KK_MSC_WORKER_PROFILE phase=parent pid=42 worker=50 thread=10 stage=4 start_ns=2 total_ns=5 serialize_ns=0 acquire_ns=0 roundtrip_ns=4',
            event('end', 10), event('wait', 11, elapsed=7)], 42)['worst'][0]
        self.assertIsNone(row['converter_compile_ms'])

    def test_missing_begin_cannot_attribute_metal(self):
        with self.assertRaises(ValueError):
            analyze([event('end', 10)], 42)


if __name__ == '__main__':
    unittest.main()
