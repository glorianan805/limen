from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class HostPipelineCacheTests(unittest.TestCase):
    def test_production_header_storage_transactions(self):
        with tempfile.TemporaryDirectory() as temporary:
            binary = Path(temporary) / 'cache-test'
            subprocess.run(['cc', '-std=c11', '-Wall', '-Wextra', '-Werror',
                            '-I', str(ROOT / 'tools'), str(ROOT / 'tools/tests/host_pipeline_cache.c'),
                            '-pthread', '-o', str(binary)], check=True)
            result = subprocess.run([str(binary), str(Path(temporary) / 'cache')],
                                    capture_output=True, text=True, check=True)
            self.assertIn('HOST_CACHE_STORAGE_PASS', result.stdout)
            self.assertIn('HOST_CACHE_LARGE_PASS', result.stdout)
            self.assertIn('HOST_CACHE_ASYNC_PASS', result.stdout)
            self.assertIn('HOST_CACHE_UNCAPPED_IMPORT_PASS', result.stdout)
            self.assertIn('HOST_CACHE_REJECTED_GENERATION_PASS', result.stdout)
            self.assertIn('incompatible-or-invalid-header', result.stderr)
            self.assertIn('store-skipped', result.stderr)
