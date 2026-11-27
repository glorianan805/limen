import json
import unittest
from tools.compute_at_load_metrics import analyze


class ComputeMetrics(unittest.TestCase):
    def logs(self):
        dxvk = [f'LIMEN_DXVK_COMPUTE phase={phase} key=cs.abc ns={ns} pipeline={handle} result=0 spec=0'
                for phase, ns, handle in [('register', 1, 0),
                    ('load-begin', 2, 0), ('create-return', 3, 88),
                    ('first-use-begin', 2_000_000_001, 0),
                    ('first-use-return', 2_000_000_002, 88)]]
        guest = ['LIMEN_VN_COMPUTE pipeline=88 object=7 result=0']
        host = []
        def event(tag, **fields):
            host.append(tag+json.dumps(dict(worker=4, **fields)))
        # Deliberately use a different host time origin, and interleave an
        # unrelated thread's creation so adjacency would produce a wrong join.
        event('LIMEN_PIPELINE_EVENT:', operation=11, thread=8, count=1, begin=True)
        event('LIMEN_PIPELINE_EVENT:', operation=12, thread=9, count=1, begin=True)
        event('LIMEN_PIPELINE_FUTURE:', id=21, thread=8, phase='enqueue', timestamp_ns=10**15)
        event('LIMEN_PIPELINE_EVENT:', operation=12, thread=9, count=1, begin=False)
        event('LIMEN_PIPELINE_EVENT:', operation=11, thread=8, count=1, begin=False)
        host.append('LIMEN_VKR_COMPUTE worker=4 context=2 object=7 operation=11 index=0 result=0')
        event('LIMEN_PIPELINE_FUTURE:', id=21, thread=10, phase='begin', timestamp_ns=10**15+1000)
        event('LIMEN_PIPELINE_FUTURE:', id=21, thread=10, phase='end', timestamp_ns=10**15+90_001_000, result=0)
        event('LIMEN_PIPELINE_FUTURE:', id=21, thread=8, phase='wait', timestamp_ns=10**15+90_002_000,
              elapsed_ns=60_000_000, use={'reason': 'compute'})
        return dxvk, guest, host

    def test_cross_thread_identity_join_and_slow_wait_gate(self):
        result = analyze(*self.logs(), 4)
        row = result['shaders'][0]
        self.assertEqual(row['future'], 21)
        self.assertEqual(row['creation_to_first_use_ms'], 2000)
        self.assertEqual(row['host_compile_ms'], 90)
        self.assertEqual(row['max_compute_wait_ms'], 60)
        self.assertEqual(result['failures'], ['cs.abc'])

    def test_reused_handle_is_unresolved_instead_of_green(self):
        dxvk, guest, host = self.logs()
        guest.append('LIMEN_VN_COMPUTE pipeline=88 object=99 result=0')
        result = analyze(dxvk, guest, host, 4)
        self.assertEqual(result['unresolved_used'], ['cs.abc'])
        self.assertNotIn('fails_1s_50ms_gate', result['shaders'][0])


if __name__ == '__main__':
    unittest.main()
