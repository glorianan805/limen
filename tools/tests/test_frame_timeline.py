import json
import io
from pathlib import Path
import random
import os
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from frame_timeline import (analyze, cycle, read_ring, main as timeline_main, RECORD, HEADER, ROWS,
    SUBMIT_BEGIN, SUBMIT_END, PRESENT_BEGIN, PRESENT_END, WAIT_BEGIN, WAIT_END, WIRE,
    RECEIVE, DISPATCH_END, METAL_SUBMIT, METAL_COMPLETE, CLOCK_BEGIN,
    CLOCK_END, CLOCK_HOST, SIGNAL, SYNC_SUBMIT, QUEUE_ENQUEUE,
    QUEUE_WORK_BEGIN, QUEUE_WORK_END, FENCE_MAP)


def event(kind, ns, *, pid=1, stream='guest', **fields):
    return dict(seq=1, ns=ns, tid=10, event=kind, frame=0, span=0,
                object=0, a=0, b=0, c=0, d=0, commit=1, pid=pid,
                stream=stream, **{}) | fields


class TimelineTests(unittest.TestCase):
    @unittest.skipUnless(shutil.which('cc'), 'native C compiler required')
    def test_native_library_unload_joins_and_flushes_its_writer(self):
        import sys
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = Path(__file__).with_name('frame_timeline_unload.c')
            library = root / ('writer.dylib' if sys.platform == 'darwin' else 'writer.so')
            common = ['cc', '-D_GNU_SOURCE', '-std=c11', '-Wall', '-Wextra', '-Werror', '-pthread']
            subprocess.run(common + ['-DLFT_TEST_LIBRARY', '-fPIC',
                '-dynamiclib' if sys.platform == 'darwin' else '-shared', str(source), '-o', str(library)], check=True)
            subprocess.run(common + [str(source), '-o', str(root / 'unload')] +
                ([] if sys.platform == 'darwin' else ['-ldl']), check=True)
            env = dict(os.environ, LIMEN_FRAME_TIMELINE_DIR=directory,
                LIMEN_FRAME_TIMELINE_SESSION='0123456789abcdef0123456789abcdef')
            subprocess.run([str(root / 'unload'), str(library)], env=env, check=True, timeout=10)
            rows, _ = read_ring(next(root.glob('*.bin')))
            self.assertEqual(len(rows), 1)
            self.assertEqual(rows[0]['event'], SUBMIT_BEGIN)

    @unittest.skipUnless(shutil.which('cc'), 'native C compiler required')
    def test_native_concurrent_writer_wrap_cap_and_disabled_default(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary = root / 'writer'
            subprocess.run(['cc', '-D_GNU_SOURCE', '-std=c11', '-Wall', '-Wextra', '-Werror', '-pthread',
                str(Path(__file__).with_name('frame_timeline_writer.c')), '-o', str(binary)], check=True)
            env = {k: v for k, v in os.environ.items() if not k.startswith('LIMEN_FRAME_TIMELINE')}
            subprocess.run([str(binary)], env=env, check=True)
            self.assertEqual(len(list(root.glob('*.bin'))), 0)
            env.update(LIMEN_FRAME_TIMELINE_DIR=directory,
                       LIMEN_FRAME_TIMELINE_SESSION='0123456789abcdef0123456789abcdef')
            for _ in range(13):
                subprocess.run([str(binary)], env=env, check=True)
            paths = list(root.glob('*.bin'))
            self.assertEqual(len(paths), 12)
            for path in paths:
                rows, meta = read_ring(path)
                self.assertEqual(len(rows), ROWS)
                self.assertEqual(rows[-1]['seq'], 80000)
                self.assertEqual(meta['overwritten'], 80000 - ROWS)
                self.assertEqual(meta['missing'], 0)
                self.assertEqual(meta['rejected'], 0)
                self.assertEqual(path.stat().st_size, HEADER + ROWS * RECORD.size)

    def test_trimodal_period_and_fps(self):
        now, events = 1_000_000_000, []
        for frame in range(121):
            events.append(event(PRESENT_END, now, frame=frame))
            now += (5, 9, 22)[frame % 3] * 1_000_000
        result = analyze(events)
        producer = result['producers'][0]
        self.assertAlmostEqual(producer['fps'], 1000 / 12)
        self.assertEqual(producer['p50_ms'], 9)
        self.assertEqual(producer['p90_ms'], 22)
        self.assertEqual(producer['p99_ms'], 22)
        self.assertEqual(producer['cycle']['period'], 3)
        self.assertEqual(sorted(producer['cycle']['phases_ms']), [5, 9, 22])

    def test_histogram_is_not_a_cycle(self):
        values = [5, 9, 22] * 100
        random.Random(14).shuffle(values)
        self.assertIsNone(cycle(values))
        self.assertIsNone(cycle([9] * 100))
        self.assertIsNone(cycle([5, 9, 22] * 2))

    def trace(self):
        # Host−guest offset 1s, clock RTT 200us. A submit crosses uint32 wrap.
        g, h = 1_000_000_000, 2_000_000_000
        return [event(CLOCK_BEGIN, g - 100_000, span=123, object=40),
            event(CLOCK_END, g + 100_000, span=123, object=40),
            event(CLOCK_HOST, h, pid=2, stream='host-queue', span=123, object=40),
            event(PRESENT_END, g, frame=0),
            event(SUBMIT_BEGIN, g + 1_000_000, frame=1, span=1, object=30),
            event(WIRE, g + 1_010_000, frame=1, span=1, object=50, a=0xfffffff0, b=16),
            event(SUBMIT_END, g + 1_400_000, frame=1, span=1, object=30),
            event(RECEIVE, h + 1_100_000, pid=2, stream='host-queue', object=50, a=0, b=30),
            event(METAL_SUBMIT, h + 1_200_000, pid=2, stream='metal', span=80),
            event(DISPATCH_END, h + 1_300_000, pid=2, stream='host-queue', object=50, a=0, b=30),
            event(SYNC_SUBMIT, h + 1_400_000, pid=2, stream='host-queue', object=30, a=4, b=8, c=9),
            event(METAL_COMPLETE, h + 4_500_000, pid=2, stream='metal', span=80,
                  a=h + 2_000_000, b=h + 4_000_000),
            event(SIGNAL, h + 4_700_000, pid=3, stream='signal', object=9, a=4, b=8),
            event(WAIT_BEGIN, g + 1_500_000, frame=1, span=2),
            event(WAIT_BEGIN, g + 2_000_000, frame=1, span=3, a=2),
            event(WAIT_END, g + 3_000_000, frame=1, span=3),
            event(WAIT_END, g + 5_000_000, frame=1, span=2),
            event(PRESENT_BEGIN, g + 9_000_000, frame=1, span=5),
            event(PRESENT_END, g + 10_000_000, frame=1, span=5)]

    def test_full_join_gpu_clocks_signals_and_nested_wait_union(self):
        result = analyze(self.trace())
        row = result['frames'][-1]
        self.assertEqual(row['interval_ms'], 10)
        self.assertEqual(row['cpu_gap_ms'], 1)
        self.assertEqual(row['submit_api_ms'], .4)
        self.assertEqual(row['present_api_ms'], 1)
        self.assertEqual(row['gpu_ms'], 2)
        self.assertEqual(row['blocked_ms'], {'10': 3.5})
        self.assertAlmostEqual(row['completion_to_signal_ms'], .2)
        self.assertEqual(row['guest_signals'], 1)
        self.assertEqual(result['unmatched_host_submits'], 0)
        self.assertEqual(result['clocks'][2][0]['offset_ns'], 1_000_000_000)
        self.assertEqual(result['clocks'][2][0]['error_ns'], 100_000)

    def test_missing_probe_never_guesses_a_host_join(self):
        events = [e for e in self.trace() if e['event'] != CLOCK_END]
        result = analyze(events)
        self.assertEqual(result['unmatched_host_submits'], 1)
        self.assertIsNone(result['frames'][-1]['gpu_ms'])

    def threaded_trace(self):
        events = self.trace()
        h = 2_000_000_000
        for row in events:
            if row['event'] == METAL_SUBMIT:
                row.update(ns=h + 1_800_000, tid=11)
            elif row['event'] == SIGNAL:
                row['b'] = 105
        events += [event(QUEUE_ENQUEUE, h + 1_250_000, pid=2, stream='metal', object=777),
                   event(QUEUE_WORK_BEGIN, h + 1_700_000, pid=2, stream='metal', tid=11, object=777),
                   event(QUEUE_WORK_END, h + 1_900_000, pid=2, stream='metal', tid=11, object=777),
                   event(FENCE_MAP, h + 1_350_000, pid=2, stream='host-queue', object=9, a=4, b=8, c=105)]
        return events

    def test_threaded_metal_work_and_proxy_fence_identity(self):
        result = analyze(self.threaded_trace())
        row = result['frames'][-1]
        self.assertEqual(row['gpu_ms'], 2)
        self.assertEqual(row['guest_signals'], 1)
        self.assertAlmostEqual(row['completion_to_signal_ms'], .2)
        self.assertEqual(result['unmatched_metal_submits'], 0)

    def test_reused_submit_allocation_without_enclosing_api_stays_unknown(self):
        events = self.threaded_trace()
        events.append(event(QUEUE_ENQUEUE, 2_001_500_000, pid=2, stream='metal', tid=99, object=777))
        self.assertIsNone(analyze(events)['frames'][-1]['gpu_ms'])

    def test_missing_proxy_map_never_uses_the_worker_sequence_as_guest_fence(self):
        events = self.threaded_trace()
        for row in events:
            if row['event'] == FENCE_MAP:
                row['b'] = 999  # Another fence's map isn't evidence for this one.
            elif row['event'] == SIGNAL:
                row['b'] = 8  # Numerically equal to the local seqno by accident.
        self.assertIsNone(analyze(events)['frames'][-1]['completion_to_signal_ms'])

    def with_later_empty_dispatch(self):
        events = self.threaded_trace()
        g, h = 1_000_000_000, 2_000_000_000
        events += [event(SUBMIT_BEGIN, g + 1_310_000, frame=1, span=6, object=30),
            event(WIRE, g + 1_315_000, frame=1, span=6, object=50, a=16, b=32),
            event(RECEIVE, h + 1_320_000, pid=2, stream='host-queue', object=50, a=16, b=30),
            event(QUEUE_ENQUEUE, h + 1_330_000, pid=2, stream='metal', object=778),
            event(DISPATCH_END, h + 1_360_000, pid=2, stream='host-queue', object=50, a=16, b=30),
            event(QUEUE_WORK_BEGIN, h + 2_000_000, pid=2, stream='metal', tid=11, object=778),
            event(QUEUE_WORK_END, h + 2_100_000, pid=2, stream='metal', tid=11, object=778)]
        return events

    def test_known_empty_submit_can_cover_the_preceding_gpu_work(self):
        row = analyze(self.with_later_empty_dispatch())['frames'][-1]
        self.assertEqual(row['gpu_ms'], 2)
        self.assertAlmostEqual(row['completion_to_signal_ms'], .2)

    def test_lagging_metal_flush_never_substitutes_an_older_completion(self):
        events = [e for e in self.with_later_empty_dispatch()
                  if not (e['event'] == QUEUE_WORK_END and e['object'] == 778)]
        row = analyze(events)['frames'][-1]
        self.assertIsNone(row['gpu_ms'])
        self.assertIsNone(row['completion_to_signal_ms'])

    def test_snapshot_holes_do_not_turn_unseen_work_into_empty_work(self):
        row = analyze(self.threaded_trace(), incomplete_producers={(2, 'metal')})['frames'][-1]
        self.assertIsNone(row['gpu_ms'])
        self.assertIsNone(row['completion_to_signal_ms'])

    def test_missing_gpu_timestamps_are_unknown_not_zero(self):
        events = self.trace()
        for row in events:
            if row['event'] == METAL_COMPLETE:
                row.update(a=0, b=0)
        self.assertIsNone(analyze(events)['frames'][-1]['gpu_ms'])

    def test_probe_overlap_is_visible_without_subtracting_parallel_game_work(self):
        events = self.trace()
        events += [event(CLOCK_BEGIN, 1_000_500_000, span=124, object=40),
                   event(CLOCK_END, 1_000_600_000, span=124, object=40)]
        row = analyze(events)['frames'][-1]
        self.assertEqual(row['cpu_gap_ms'], 1)
        # The original clock bracket also crosses the preceding present by .1ms.
        self.assertAlmostEqual(row['clock_probe_ms'], .2)

    def test_later_submit_in_same_epoch_cannot_change_an_earlier_signal_latency(self):
        events = self.trace()
        g, h = 1_000_000_000, 2_000_000_000
        events += [event(SUBMIT_BEGIN, g + 6_000_000, frame=1, span=4, object=30),
            event(WIRE, g + 6_010_000, frame=1, span=4, object=50, a=16, b=32),
            event(RECEIVE, h + 6_100_000, pid=2, stream='host-queue', object=50, a=16, b=30),
            event(METAL_SUBMIT, h + 6_200_000, pid=2, stream='metal', span=81),
            event(DISPATCH_END, h + 6_300_000, pid=2, stream='host-queue', object=50, a=16, b=30),
            event(METAL_COMPLETE, h + 9_500_000, pid=2, stream='metal', span=81,
                  a=h + 7_000_000, b=h + 9_000_000)]
        result = analyze(events)
        self.assertAlmostEqual(result['frames'][-1]['completion_to_signal_ms'], .2)

    def test_other_host_thread_is_not_a_submit_match(self):
        events = self.trace()
        for e in events:
            if e['event'] == METAL_SUBMIT:
                e['tid'] = 99
        result = analyze(events)
        self.assertEqual(result['unmatched_metal_submits'], 1)
        self.assertIsNone(result['frames'][-1]['gpu_ms'])

    def test_processes_do_not_mix_fps(self):
        events = []
        for pid, interval in [(1, 10), (2, 20)]:
            events.extend(event(PRESENT_END, n * interval * 1_000_000,
                                frame=n, pid=pid) for n in range(10))
        self.assertEqual([r['fps'] for r in analyze(events)['producers']], [100, 50])

    def test_missing_present_is_not_a_long_frame(self):
        result = analyze([event(PRESENT_END, 0), event(PRESENT_END, 100000000, frame=10)])
        self.assertEqual(result['producers'][0]['frames'], 0)
        self.assertIsNone(result['producers'][0]['fps'])

    def test_ring_wrap_and_partial_row(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'ring.bin'
            with path.open('wb') as stream:
                header = json.dumps(dict(schema=1, pid=1, stream='guest', clock='monotonic', rows=ROWS)).encode()
                stream.write(header.ljust(HEADER, b'\0'))
                stream.truncate(HEADER + ROWS * RECORD.size)
                stream.seek(HEADER)
                stream.write(RECORD.pack(ROWS + 1, 100, 10, 4, 1, 0, 0, 0, 0, 0, 0, ROWS + 1))
                stream.write(RECORD.pack(2, 200, 10, 4, 2, 0, 0, 0, 0, 0, 0, 999))
            rows, meta = read_ring(path)
            self.assertEqual([r['seq'] for r in rows], [ROWS + 1])
            self.assertEqual(meta['overwritten'], 1)
            self.assertEqual(meta['rejected'], 1)

    def test_cli_resolves_control_session_and_reads_two_digit_slot(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            control = root / 'guest-control/sessions'
            logs = root / 'game-logs/sessions'
            control.mkdir(parents=True)
            logs.mkdir(parents=True)
            session = '0123456789abcdef0123456789abcdef'
            metadata = control / (session + '.json')
            metadata.write_text('{}')
            header = json.dumps(dict(schema=1, pid=1, stream='guest', clock='monotonic', rows=ROWS)).encode()
            (logs / (session + '.ft11.bin')).write_bytes(header.ljust(HEADER, b'\0') +
                RECORD.pack(1, 100, 10, PRESENT_END, 0, 0, 0, 0, 0, 0, 0, 1))
            output = io.StringIO()
            with patch('sys.argv', ['frame_timeline.py', str(metadata)]), patch('sys.stdout', output):
                timeline_main()
            self.assertIn('guest PID 1: retained 1', output.getvalue())

    def test_live_row_changing_during_snapshot_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'live.bin'
            header = json.dumps(dict(schema=1, pid=1, stream='guest', clock='monotonic', rows=ROWS)).encode().ljust(HEADER, b'\0')
            first = RECORD.pack(1, 100, 10, 4, 0, 0, 0, 0, 0, 0, 0, 1)
            changed = RECORD.pack(1, 999, 10, 4, 0, 0, 0, 0, 0, 0, 0, 1)
            path.write_bytes(header + first)
            class LiveFile(io.BytesIO):
                def seek(self, offset, whence=0):
                    if offset == HEADER:
                        self.getbuffer()[HEADER:] = changed
                    return super().seek(offset, whence)
            with patch.object(Path, 'open', return_value=LiveFile(header + first)):
                rows, meta = read_ring(path)
            self.assertEqual(rows, [])
            self.assertEqual(meta['rejected'], 1)


if __name__ == '__main__':
    unittest.main()
