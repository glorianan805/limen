import sys
import unittest
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from msc_fossilize_host import corpus_pipeline_classes, parse_result, verify_strict_path


class FossilizeCountersTest(unittest.TestCase):
    expected = {'compute': 1, 'graphics': 2}
    summary = '''Fossilize INFO: Playing back 1 compute pipelines took 0.01 s
Fossilize INFO: Playing back 1 graphics pipelines took 0.01 s
Fossilize INFO:   compute pipelines: 1
Fossilize INFO:   graphics pipelines: 2
'''

    def test_exit_zero_can_still_mean_pipeline_failure(self):
        text = self.summary+'Fossilize ERROR: Failed to create graphics pipeline for hash 0x0000000000000042.\n'
        result = parse_result(text, self.expected)
        self.assertTrue(result['counters_complete'])
        self.assertFalse(result['creation_success'])
        self.assertEqual(result['failed_hashes']['graphics'], ['0000000000000042'])

    def test_unaccounted_record_is_incomplete(self):
        self.assertFalse(parse_result(self.summary, self.expected)['counters_complete'])

    def test_strict_success_cannot_be_a_silent_fallback(self):
        row = {'created': {'compute': 1, 'graphics': 2}, 'compiler_paths': {'msc': 2, 'msl': 1}}
        self.assertFalse(verify_strict_path(row))
        row['compiler_paths'] = {}
        self.assertFalse(verify_strict_path(row))
        row['compiler_paths'] = {'msc': 3}
        self.assertTrue(verify_strict_path(row))

    def test_strict_all_rejections_need_no_msc_success(self):
        row = {'created': {'compute': 0, 'graphics': 0}, 'compiler_paths': {'failed': 3}}
        self.assertTrue(verify_strict_path(row))

    def test_all_recorded_creations_required_for_success(self):
        text = self.summary.replace('back 1 graphics', 'back 2 graphics')
        self.assertTrue(parse_result(text, self.expected)['creation_success'])

    def test_creation_latency_uses_created_count_not_processed_count(self):
        text = self.summary + 'Fossilize ERROR: Failed to create graphics pipeline for hash 0x42.\n'
        result = parse_result(text, self.expected)
        self.assertEqual(result['mean_creation_ms_per_pipeline']['graphics'], 10.0)
        text = text.replace('back 1 graphics', 'back 0 graphics')
        self.assertIsNone(parse_result(text, self.expected)['mean_creation_ms_per_pipeline']['graphics'])

    def test_cache_events_do_not_conflate_air_hits_and_metal_compilation(self):
        import json
        text = self.summary + (
            'LIMEN_KK_MSC_CACHE kind=air result=hit key=abc\n'
            'LIMEN_METAL_CACHE:kind=render:archive-hit=0:pipeline-compile-required=1\n'
            'LIMEN_METAL_CACHE:kind=compute:archive-hit=1:pipeline-compile-required=0\n'
            'LIMEN_METAL_SOURCE_REQUEST:phase=begin:worker=1\n')
        result = parse_result(text, self.expected)
        self.assertEqual(result['msc_cache_events'], {'air:hit': 1})
        self.assertEqual(result['metal_pso_events'], {'render:0:1': 1, 'compute:1:0': 1})
        self.assertEqual(result['source_compile_requests'], 1)
        json.dumps(result)

    def test_actual_corpus_counts_and_library_safe_coverage(self):
        import json
        import struct
        import tempfile

        def record(tag, key, obj):
            section = {4: 'shaderModules', 6: 'graphicsPipelines', 7: 'computePipelines'}[tag]
            payload = json.dumps({'version': 6, section: {f'{key:016x}': obj}}).encode()
            return (f'{tag:024x}{key:016x}'.encode() +
                    struct.pack('<IIII', len(payload), 1, 0, len(payload)) + payload)

        # Twenty libraries, two executable graphics objects (one GPL join),
        # one compute object, an irrelevant shader and an identical duplicate.
        library = {'flags': 0x800}
        records = [record(6, key, library) for key in range(1, 20)]
        records += [
            record(6, 20, {'flags': 0, 'pNext': [{'sType': 1000470005, 'flags': 0x800}]}),
            record(6, 21, {'flags': 0, 'pNext': [{'libraries': ['0000000000000001']}]}),
            record(6, 22, {'flags': 0x800, 'pNext': [{'sType': 1000470005, 'flags': 0}]}),
            record(7, 23, {'flags': 0}),
            record(4, 24, {'codeSize': 4000000}),
            record(6, 1, library),
        ]
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'selected.foz'
            path.write_bytes(b'\x81FOSSILIZEDB\0\0\0\x06' + b''.join(records))
            classes = corpus_pipeline_classes(path)
            expected = {kind: len(values) for kind, values in classes.items()}
            self.assertEqual(expected, {'graphics': 22, 'compute': 1})

            def summary(graphics, compute, total_graphics=22, total_compute=1):
                return (f'Fossilize INFO: Playing back {graphics} graphics pipelines took 1.0 s\n'
                        f'Fossilize INFO: Playing back {compute} compute pipelines took 0.1 s\n'
                        f'Fossilize INFO:   graphics pipelines: {total_graphics}\n'
                        f'Fossilize INFO:   compute pipelines: {total_compute}\n'
                        'Fossilize INFO: Playing back 99999 shader modules took 2.0 s\n'
                        'LIMEN_KK_SHADER_COMPILER path=msc\n')

            complete = parse_result(summary(22, 1), expected, classes)
            self.assertTrue(complete['creation_success'])
            self.assertEqual(complete['minimum_class_creation_fraction'], 1.0)
            self.assertEqual(
                {name: row['expected'] for name, row in complete['coverage_by_pipeline_class'].items()},
                {'graphics_library': 20, 'graphics_pipeline': 2, 'compute_pipeline': 1})
            self.assertIsNone(complete['native_shader_conversion_coverage'])

            failed_join = 'Fossilize ERROR: Failed to create graphics pipeline for hash 0x15.\n'
            partial = parse_result(summary(21, 1) + failed_join, expected, classes)
            self.assertTrue(partial['counters_complete'])
            self.assertGreater(partial['creation_object_fraction'], 0.95)
            self.assertEqual(partial['minimum_class_creation_fraction'], 0.5)

            for label, text in {
                'old corpus totals': summary(5546, 79, 5546, 79),
                'duplicate failure': summary(20, 1) + failed_join * 2,
                'unknown failure hash': summary(21, 1) + failed_join.replace('0x15', '0xdead'),
                'duplicate summaries': summary(22, 1) * 2,
                'shader counters only': 'Fossilize INFO: Playing back 23 shader modules took 1.0 s\n',
            }.items():
                with self.subTest(label):
                    result = parse_result(text, expected, classes)
                    self.assertFalse(result['counters_complete'])
                    self.assertIsNone(result['creation_object_fraction'])
                    self.assertIsNone(result['minimum_class_creation_fraction'])


if __name__ == '__main__':
    unittest.main()
