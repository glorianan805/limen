import unittest
from re4_wait_trace import analyze, wait_kind


class WaitTraceTests(unittest.TestCase):
    def test_elapsed_syscall_does_not_charge_running_or_runnable_time(self):
        states = [dict(thread='ring', start=s, duration=d, state=k) for s,d,k in
                  [(0,10,'Running'), (10,20,'Blocked'), (30,10,'Runnable'), (40,10,'Blocked')]]
        calls = [dict(thread='ring',start=0,duration=50,
                      backtrace=['nanosleep','vkr_ring_thread'])]
        result = analyze(states,calls,2)['threads']['ring']
        self.assertEqual(result['blocked_by_ms']['empty guest ring: backoff'],30/1e6)
        self.assertEqual(result['unknown_blocked_ms'],0)

    def test_uncaptured_block_is_unknown(self):
        states = [dict(thread='ring',start=0,duration=100,state='Blocked')]
        calls = [dict(thread='other',start=0,duration=100,backtrace=[])]
        self.assertEqual(analyze(states,calls)['threads']['ring']['unknown_blocked_ms'],100/1e6)

    def test_virtqueue_condition_is_not_guest_ring_empty(self):
        self.assertEqual(wait_kind(['_pthread_cond_wait','vkr_ring_wait_virtqueue_seqno','vkr_ring_thread']),
                         'VMM virtqueue sequence')

    def test_overlapping_syscalls_are_rejected(self):
        states=[dict(thread='ring',start=0,duration=100,state='Blocked')]
        calls=[dict(thread='ring',start=0,duration=100,backtrace=[])]*2
        with self.assertRaisesRegex(ValueError,'double-count'):
            analyze(states,calls)


if __name__ == '__main__':
    unittest.main()
