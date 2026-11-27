import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from async_compile_metrics import distribution, summarize, markdown


def event(operation, begin, at, duration=0, **extra):
    return 'LIMEN_PIPELINE_EVENT:' + json.dumps(dict(
        context=21, worker=42, operation=operation, count=1,
        begin=begin, timestamp_ns=at, host_ns=duration, result=0,
        thread=operation, ring=operation, **extra))


def future(job, phase, at, thread=1, elapsed=0, result=0):
    return 'LIMEN_PIPELINE_FUTURE:' + json.dumps(dict(worker=42, id=job,
        creator_thread=1, thread=thread, phase=phase, count=1,
        result=result, elapsed_ns=elapsed, timestamp_ns=at))


class MetricsTests(unittest.TestCase):
    def test_query_draws_are_scoped_to_worker_and_recording(self):
        def query(worker, recording, admitted=3):
            return 'LIMEN_QUERY_DRAWS:' + json.dumps(dict(worker=worker,
                command_buffer=123, recording=recording, reason='occlusion-precise',
                draw_commands=10, attempted=4, admitted=admitted, skipped=1))
        rows = [query(42, 1), query(42, 2), query(43, 1)]
        self.assertEqual(summarize(rows, worker_id=42)['query_draws'],
                         {'occlusion-precise': dict(attempted=8, admitted=6, skipped=2)})
        self.assertEqual(summarize(rows, context=21)['query_draws'], {})
        self.assertEqual(summarize([query(42, 1, 4)])['incomplete']['invalid_query_draws'], 1)

    def test_wait_reason_and_ready_use_do_not_invent_legacy_reasons(self):
        wait = json.loads(future(1, 'wait', 5, elapsed=60000000).split(':', 1)[1])
        wait['use'] = dict(reason='occlusion-precise', recording=1)
        rows = [future(1, 'enqueue', 1), 'LIMEN_PIPELINE_FUTURE:' + json.dumps(wait),
                future(2, 'enqueue', 1), future(2, 'wait', 6, elapsed=1000),
                future(3, 'enqueue', 1), future(3, 'ready', 7)]
        result = summarize(rows)['pipeline_futures']
        self.assertEqual(result['first_uses_ready'], 1)
        self.assertEqual(result['first_use_wait_by_reason']['occlusion-precise']['total_ms'], 60)
        self.assertEqual(result['first_use_wait_by_reason']['unclassified']['count'], 1)

    def test_skipped_draws_have_completion_windows_not_first_use_waits(self):
        rows = [event(1, True, 0), future(1, 'enqueue', 1),
                event(1, False, 2, 2), future(1, 'begin', 3, thread=10),
                future(1, 'first-skip', 5, result=1),
                future(1, 'end', 20, thread=10, elapsed=17),
                'LIMEN_PIPELINE_SKIP:worker=42 future=1 phase=complete draws=4 first_ns=5 ready_ns=20']
        result = summarize(rows, context=21, worker_id=42)
        f = result['pipeline_futures']
        self.assertEqual((f['skipped_jobs'], f['skipped_draws']), (1, 4))
        self.assertIsNone(f['first_use_wait'])
        self.assertEqual(f['skipped_compile_completion']['max_ms'], 15 / 1e6)
        failed = summarize([line.replace('"result": 0', '"result": -4') if '"phase": "end"' in line else line for line in rows])
        self.assertEqual(failed['pipeline_futures']['unresolved_skipped_jobs'], 1)
    def test_worker_filter_separates_reused_context_ids(self):
        first = [event(1, True, 0), future(1, 'enqueue', 1),
                 future(1, 'begin', 2, thread=10), event(1, False, 3, 3),
                 future(1, 'end', 20, thread=10, elapsed=18),
                 future(1, 'wait', 21, elapsed=17)]
        second = [line.replace('"worker": 42', '"worker": 43') for line in first]
        selected = summarize(first + second, context=21, worker_id=43)
        self.assertEqual(selected['pipeline_futures']['observed_jobs'], 1)
        self.assertEqual(selected['pipeline_futures']['first_use_wait']['count'], 1)
        self.assertEqual(selected['host_create']['count'], 1)
        self.assertTrue(all(g['worker'] == 43 for g in selected['pipeline_groups']))

    def test_diagnostic_barrier_cannot_become_a_first_use_wait(self):
        result = summarize(['LIMEN_REPLAY_DRAIN:diagnostic=1 duration_ns=6000000 result=-4',
                            'LIMEN_REPLAY_DRAIN:diagnostic=0 duration_ns=10 result=0'])
        self.assertEqual(result['diagnostic_completion_barrier']['total_ms'], 6)
        self.assertEqual(result['diagnostic_completion_failures'], 1)
        self.assertEqual(result['incomplete']['invalid_diagnostic_drain'], 1)
        self.assertIsNone(result['pipeline_futures'])
        self.assertIn('not a first-use wait', markdown(result))

    def test_late_upgrade_uses_unique_worker_but_not_filtered_ambiguity(self):
        late = [future(7, 'enqueue', 3), future(7, 'begin', 4, thread=10),
                'LIMEN_SHADER_COMPILE:{"worker":42,"thread":10,"path":"msc","stages":2,"reason":"none","future":7}',
                future(7, 'end', 14, thread=10, elapsed=10)]
        calls = [event(1, True, 0), event(1, False, 2, 2)]
        self.assertEqual(summarize(calls + late, 21)['stage_selections'], {'msc': 2})
        other = [line.replace('"context": 21', '"context": 22') for line in
                 [event(2, True, 1), event(2, False, 2, 1)]]
        self.assertEqual(summarize(calls + other + late, 21)['stage_selections'], {})
        self.assertEqual(summarize(calls + other + late)['pipeline_futures']['unknown_context_jobs'], 1)

    def test_background_paths_keep_context_after_create_returns(self):
        lines = [event(1, True, 0), future(7, 'enqueue', 1),
                 event(1, False, 2, 2), future(7, 'begin', 3, thread=10),
                 'LIMEN_SHADER_COMPILE:{"worker":42,"thread":10,"path":"msc","stages":2,"reason":"none","future":7}',
                 future(7, 'end', 13, thread=10, elapsed=10)]
        r = summarize(lines, context=21)
        self.assertEqual(r['stage_selections'], dict(msc=2))
        self.assertEqual(r['pipeline_futures']['completed_jobs'], 1)
        self.assertEqual(r['pipeline_futures']['unknown_context_jobs'], 0)
        self.assertEqual(r['pipeline_futures']['running']['max'], 1)

    def test_pending_running_and_waiting_are_distinct(self):
        r = summarize([event(1, True, 0), future(1, 'enqueue', 1),
            future(2, 'enqueue', 2), event(1, False, 3, 3),
            future(1, 'begin', 4, thread=10), future(2, 'begin', 5, thread=11),
            future(1, 'end', 14, thread=10, elapsed=10, result=-13),
            future(2, 'end', 25, thread=11, elapsed=20),
            future(1, 'wait', 26, elapsed=7), future(2, 'wait', 27, elapsed=11)])
        f = r['pipeline_futures']
        self.assertEqual((f['pending']['max'], f['running']['max']), (2, 2))
        self.assertEqual(f['failed_jobs'], 1)
        self.assertAlmostEqual(f['pending']['mean'], 1.5)
        self.assertAlmostEqual(f['running']['mean'], 30 / 21)
        self.assertAlmostEqual(f['compilation']['total_ms'], 30 / 1e6)
        self.assertAlmostEqual(f['first_use_wait']['total_ms'], 18 / 1e6)
        self.assertEqual(f['compiles_on_waiting_thread'], 0)
        self.assertIn('Max pending / running: 2 / 2', markdown(r))

    def test_unfinished_or_invalid_future_cannot_be_completed(self):
        r = summarize([event(1, True, 0), future(1, 'enqueue', 1),
                       future(1, 'begin', 2), future(2, 'begin', -1)])
        self.assertEqual(r['pipeline_futures']['completed_jobs'], 0)
        self.assertEqual(r['incomplete']['unfinished_future'], 1)
        self.assertEqual(r['incomplete']['unmatched_future_execution'], 1)
        self.assertEqual(r['incomplete']['invalid_future_event'], 1)
    def test_overlapping_rings_have_weighted_context_concurrency(self):
        r = summarize([event(1, True, 0), event(2, True, 10),
                       event(1, False, 20, 20), event(2, False, 30, 20)])
        context = next(g for g in r['pipeline_groups'] if g['scope'] == 'context')
        self.assertEqual(context['max_inflight'], 2)
        self.assertEqual(context['threads'], [1, 2])
        self.assertAlmostEqual(context['mean_inflight'], 4 / 3)
        self.assertEqual(r['incomplete'], {'unmatched_begin': 0})

    def test_duplicate_and_incomplete_events_cannot_invent_completions(self):
        r = summarize([event(1, True, 0), event(1, True, 0),
                       event(2, False, 20, 20)])
        self.assertIsNone(r['host_create'])
        self.assertEqual(r['incomplete'], dict(duplicate_begin=1, unmatched_end=1, unmatched_begin=1))

    def test_delayed_end_write_cannot_invent_concurrency(self):
        r = summarize([event(1, True, 0), event(2, True, 20),
                       event(1, False, 10, 10), event(2, False, 30, 10)])
        context = next(g for g in r['pipeline_groups'] if g['scope'] == 'context')
        self.assertEqual(context['max_inflight'], 1)
        self.assertAlmostEqual(context['mean_inflight'], 2 / 3)

    def test_old_logs_leave_mean_and_frames_unknown(self):
        a = dict(context=21, worker=42, operation=1, count=1, begin=True, host_ns=0, result=0)
        b = dict(a, begin=False, host_ns=65_000_000)
        r = summarize(['LIMEN_PIPELINE_EVENT:' + json.dumps(v) for v in (a, b)])
        self.assertIsNone(r['pipeline_groups'][0]['mean_inflight'])
        self.assertEqual(r['host_create']['p50_ms'], 65)
        self.assertEqual(r['frame_intervals'], {})

    def test_structured_path_does_not_double_count_legacy_line(self):
        r = summarize(['LIMEN_KK_SHADER_COMPILER path=msc stages=2',
                       'LIMEN_SHADER_COMPILE:{"worker":42,"thread":1,"path":"msc","stages":2,"reason":"none"}'])
        self.assertEqual(r['stage_selections'], dict(msc=2))

    def test_guest_stdout_is_not_host_evidence(self):
        r = summarize(['[stdout] ' + event(1, True, 0),
                       '[00:01] [stdout] ' + event(1, True, 0)])
        self.assertEqual(r['pipeline_groups'], [])

    def test_thresholds_are_strict_and_percentiles_nearest_rank(self):
        r = distribution([50, 100, 101])
        self.assertEqual(r['over_50ms_share'], 2 / 3)
        self.assertEqual(r['over_100ms_share'], 1 / 3)
        self.assertEqual(r['p90_ms'], 101)

    def test_guest_create_is_reported_separately_from_host_time(self):
        r = summarize(['LIMEN_REPLAY_PIPELINE:{"duration_ns":70000000,"result":0}',
                       'LIMEN_REPLAY_PIPELINE:{"duration_ns":-1,"result":0}'])
        self.assertEqual(r['guest_create']['p50_ms'], 70)
        self.assertIsNone(r['host_create'])
        self.assertEqual(r['incomplete']['invalid_guest_pipeline_event'], 1)

    def test_invalid_compiler_fields_cannot_poison_counts(self):
        r = summarize(['LIMEN_SHADER_COMPILE:42',
                       'LIMEN_SHADER_COMPILE:{"worker":42,"thread":1,"path":"msc","stages":-1,"reason":"none"}'])
        self.assertEqual(r['stage_selections'], {})
        self.assertEqual(r['incomplete']['invalid_compiler_event'], 2)

    def test_truncated_timing_does_not_hide_later_pipeline_results(self):
        r = summarize(['LIMEN_METAL_CACHE_TIMING:kind=render:worker=',
                       event(1, True, 0), event(1, False, 20, 20)])
        self.assertEqual(r['host_create']['count'], 1)
        self.assertEqual(r['incomplete']['invalid_auxiliary_record'], 1)

    def test_markdown_includes_phases_and_present_interval_limits(self):
        r = summarize(['LIMEN_KK_MSC_CONVERSION pid=42 thread=1 stage=0 elapsed_ns=2000000 success=1'])
        r['present_call_intervals'] = [dict(app='game.exe',pid=7,samples=2,p99_ms=50,max_ms=100,completed=True)]
        text = markdown(r)
        self.assertIn('| msc:converter:success-1 | 1 | 2.000 |', text)
        self.assertIn('| game.exe / 7 | 2 | 50.000 | 100.000 | True |', text)
        self.assertIn('not displayed frames', text)


if __name__ == '__main__':
    unittest.main()
