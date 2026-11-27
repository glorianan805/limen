import unittest
from tools.re4_present_trace import analyze, completion_bound


class PresentTrace(unittest.TestCase):
    def test_completion_bound_uses_clocks_and_exposes_missing_pairs(self):
        returns = {1: {'enqueue': 10}, 2: {'enqueue': 20}, 3: {'enqueue': 40}}
        completions = {2: {'end': 50}, 1: {'end': 30}, 4: {'end': 60}}
        result = completion_bound(returns, completions)
        self.assertEqual(result, dict(complete_pairs=2, maximum_paired_outstanding=2,
                                     unpaired_returns=1, unpaired_completions=1))
        with self.assertRaisesRegex(ValueError, 'precedes enqueue'):
            completion_bound({1: {'enqueue': 10}}, {1: {'end': 9}})

    def test_disjoint_callback_phases_and_prior_queue_wait(self):
        text = '''LIMEN_PRESENT_RETURN count=1 entry=100 enqueue=110 return=410 overlap=0
LIMEN_PRESENT_CALLBACK count=1 enqueue=110 start=310 end=400 acquire=10 present=20 iteration_end=360 signal_end=380 acquire_end=390
LIMEN_SWAPCHAIN mode=2 images=4 min=4 requested=4 max=16 wait=0 overlap=0'''
        result = analyze(text)
        phases = result['phases_ms']
        self.assertAlmostEqual(phases['enqueue_to_callback']['mean'], 200 / 1e6)
        self.assertAlmostEqual(sum(phases[k]['mean'] for k in (
            'vk_present', 'acquire_with_semaphore_reuse', 'completion_signal_submit',
            'delay_and_event_signal', 'callback_other')), phases['callback']['mean'])
        self.assertEqual(result['swapchains'][0]['images'], 4)

    def test_present_may_return_before_its_callback_in_overlap_mode(self):
        text = '''LIMEN_PRESENT_RETURN count=1 entry=100 enqueue=110 return=120 overlap=1
LIMEN_PRESENT_CALLBACK count=1 enqueue=110 start=310 end=400 acquire=0 present=20 iteration_end=360 signal_end=380 acquire_end=380'''
        self.assertEqual(analyze(text)['frames'], 1)
        with self.assertRaisesRegex(ValueError, 'Repeated frame'):
            analyze(text + '\n' + text)
        with self.assertRaisesRegex(ValueError, 'selected window'):
            analyze(text, start_ns=200, end_ns=300)

    def test_rejects_backwards_phase_clocks(self):
        text = '''LIMEN_PRESENT_RETURN count=1 entry=100 enqueue=110 return=410 overlap=0
LIMEN_PRESENT_CALLBACK count=1 enqueue=110 start=310 end=300 acquire=10 present=20 iteration_end=360 signal_end=380 acquire_end=390'''
        with self.assertRaises(AssertionError):
            analyze(text)
