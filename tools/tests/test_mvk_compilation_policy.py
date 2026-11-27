"""Real policy + typed MoltenVK instance-setting requests; no loader or GPU."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class MoltenVKCompilationPolicy(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temporary = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.temporary.cleanup)
        cls.directory = Path(cls.temporary.name)
        compiler = shutil.which('clang') or shutil.which('cc')
        headers = ROOT / 'build/upstream/vulkan-headers/include'
        if not compiler or not (headers / 'vulkan/vulkan.h').is_file():
            raise unittest.SkipTest('C compiler and pinned Vulkan headers required')
        cls.guest = cls.directory / 'guest'
        source = cls.directory / 'guest.c'
        source.write_text('#define LIMEN_COMPILATION_POLICY_GUEST\n'
                          '#include "limen_compilation_policy.h"\n'
                          'int main(void) { return !limen_publish_compilation_policy("cpu-mvk"); }\n')
        cls.host = cls.directory / 'host'
        flags = ['-std=c11', '-D_POSIX_C_SOURCE=200809L', '-D_DARWIN_C_SOURCE',
                 '-Wall', '-Wextra', '-Werror', '-g', '-fsanitize=address,undefined',
                 '-fno-omit-frame-pointer', '-I' + str(ROOT / 'tools'), '-I' + str(headers)]
        for src, binary in [(source, cls.guest),
                            (ROOT / 'tools/tests/mvk_compilation_policy_cpu.c', cls.host)]:
            run = subprocess.run([compiler, *flags, str(src), '-o', str(binary)],
                                 capture_output=True, text=True)
            if run.returncode:
                raise AssertionError(run.stderr)

    def setUp(self):
        self.case = tempfile.TemporaryDirectory()
        self.addCleanup(self.case.cleanup)
        self.env = {k: v for k, v in os.environ.items()
                    if not k.startswith(('LIMEN_', 'VN_LIMEN_', 'MVK_CONFIG_'))}
        self.env.update(LIMEN_VKR_COMPILATION_POLICY_DIR=self.case.name,
                        VN_LIMEN_COMPILATION_POLICY_DIR=self.case.name)

    def request(self, scenario=0, fast=None):
        if fast is not None:
            self.env.update(LIMEN_FASTER_SHADER_PREPARATION=fast, LIMEN_COLD_DRAW_MODE='off')
            subprocess.run([str(self.guest)], env=self.env, check=True,
                           capture_output=True, text=True)
        run = subprocess.run([str(self.host), str(scenario)], env=self.env,
                             capture_output=True, text=True)
        self.assertEqual(run.returncode, 0, run.stderr)
        return dict(line.split('=', 1) for line in run.stdout.splitlines()), run.stderr

    def test_app_policy_overrides_inherited_global_in_both_directions(self):
        for fast in ('0', '1'):
            with self.subTest(fast=fast):
                self.env['MVK_CONFIG_SHOULD_MAXIMIZE_CONCURRENT_COMPILATION'] = str(1 - int(fast))
                values, log = self.request(fast=fast)
                self.assertEqual(values, {'result': '0', 'requested': fast, 'extensions': '2'})
                self.assertIn('source=instance-settings', log)

    def test_catalogue_and_external_moltenvk_defaults(self):
        values, _ = self.request()
        self.assertEqual(values['requested'], '0')
        self.env['MVK_CONFIG_SHOULD_MAXIMIZE_CONCURRENT_COMPILATION'] = '1'
        values, _ = self.request()
        self.assertEqual(values['requested'], '1')
        self.env['LIMEN_KK_MAXIMIZE_COMPILATION'] = '0'
        values, _ = self.request()
        self.assertEqual(values['requested'], '0')

    def test_other_driver_keeps_instance_and_extensions_unchanged(self):
        self.env['LIMEN_KK_MAXIMIZE_COMPILATION'] = 'invalid'
        values, log = self.request(scenario=1)
        self.assertEqual(values, {'result': '0', 'unchanged': '1'})
        self.assertNotIn('driver=moltenvk', log)

    def test_missing_extension_and_enumeration_failures_are_visible(self):
        for scenario, expected in [(2, '-1'), (3, '-3'), (4, '-3'), (5, '-7')]:
            with self.subTest(scenario=scenario):
                values, _ = self.request(scenario=scenario)
                self.assertEqual(values, {'result': expected})

    def test_duplicate_chain_or_full_extension_array_is_rejected(self):
        for scenario in (6, 8):
            values, _ = self.request(scenario=scenario)
            self.assertEqual(values, {'result': '-3'})

    def test_existing_extension_is_not_duplicated(self):
        values, _ = self.request(scenario=7, fast='0')
        self.assertEqual(values, {'result': '0', 'requested': '0', 'extensions': '1'})

    def test_invalid_flag_is_rejected_without_modifying_instance(self):
        self.env['LIMEN_KK_MAXIMIZE_COMPILATION'] = 'invalid'
        values, _ = self.request()
        self.assertEqual(values, {'result': '-3'})


if __name__ == '__main__':
    unittest.main()
