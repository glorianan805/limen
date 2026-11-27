"""Exercise the actual guest/host policy bridge without a VM or GPU."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class CompilationPolicy(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temporary = tempfile.TemporaryDirectory()
        cls.directory = Path(cls.temporary.name)
        compiler = shutil.which('clang') or shutil.which('cc')
        if not compiler:
            raise unittest.SkipTest('C compiler required')
        for side in ('guest', 'host'):
            source = cls.directory / (side + '.c')
            body = ('return !limen_publish_compilation_policy(argv[1]);' if side == 'guest' else '''
                if (!limen_apply_host_compilation_policy(argv[1])) return 1;
                if (!limen_apply_host_compilation_policy(argv[1])) return 2;
                const char *keys[] = {"LIMEN_KK_PIPELINE_FUTURES", "LIMEN_KK_MSC_OBSERVED",
                    "LIMEN_KK_DRAW_SKIP", "MESA_SHADER_CACHE_DIR", "LIMEN_KK_GPL",
                    "LIMEN_KK_METAL_ASYNC", "LIMEN_KK_PREWARM_REPLAY"};
                for (unsigned i=0; i<7; i++) puts(getenv(keys[i]) ? getenv(keys[i]) : "unset");
                return 0;''')
            source.write_text(('#define LIMEN_COMPILATION_POLICY_GUEST\n' if side == 'guest' else '') +
                              '#include "' + ('limen_compilation_policy.h' if side == 'guest' else
                                             'limen_host_compilation_policy.h') + '"\n' +
                              'int main(int argc, char **argv) { if(argc != 2) return 3; ' + body + '}\n')
            compiled = subprocess.run([compiler, '-std=c11', '-D_POSIX_C_SOURCE=200809L', '-D_DARWIN_C_SOURCE', '-Wall', '-Wextra',
                            '-Werror', '-I' + str(ROOT / 'tools'), str(source),
                            '-o', str(cls.directory / side)], capture_output=True, text=True)
            if compiled.returncode:
                raise AssertionError(compiled.stderr)

    @classmethod
    def tearDownClass(cls):
        cls.temporary.cleanup()

    def setUp(self):
        self.case = tempfile.TemporaryDirectory()
        self.addCleanup(self.case.cleanup)
        self.path = Path(self.case.name)
        self.env = dict(os.environ, VN_LIMEN_COMPILATION_POLICY_DIR=str(self.path),
                        LIMEN_VKR_COMPILATION_POLICY_DIR=str(self.path),
                        MESA_SHADER_CACHE_DIR=str(self.path / 'cache'))

    def publish(self, fast='1', draw='skip-until-ready'):
        self.env.update(LIMEN_FASTER_SHADER_PREPARATION=fast, LIMEN_COLD_DRAW_MODE=draw)
        subprocess.run([str(self.directory / 'guest'), 'Revelations'], env=self.env, check=True)
        return next(self.path.glob('*.policy'))

    def host(self):
        return subprocess.run([str(self.directory / 'host'), 'Revelations'], env=self.env,
                              capture_output=True, text=True)

    def test_independent_choices_keep_one_idempotent_cache(self):
        arms = set()
        for fast in ('0', '1'):
            for draw in ('off', 'skip-until-ready'):
                self.publish(fast, draw)
                run = self.host()
                self.assertEqual(run.returncode, 0, run.stderr)
                flags = run.stdout.splitlines()
                self.assertEqual(flags[:3], [fast, fast, draw])
                self.assertEqual(flags[3].count('/app-'), 1)
                arms.add(flags[3])
        self.assertEqual(len(arms), 1)

    def test_measurement_isolation_crosses_guest_host_bridge(self):
        self.env['LIMEN_COMPILE_CACHE_ISOLATED'] = '1'
        arms = set()
        for fast in ('0', '1'):
            for draw in ('off', 'skip-until-ready'):
                policy = self.publish(fast, draw)
                self.assertTrue(policy.read_text().startswith('limen-compile-v4 '))
                run = self.host()
                self.assertEqual(run.returncode, 0, run.stderr)
                arms.add(run.stdout.splitlines()[3])
        self.assertEqual(len(arms), 4)

    def test_normal_launch_reuses_warmest_whole_legacy_directory(self):
        self.publish()
        shared = Path(self.host().stdout.splitlines()[3])
        cold = Path(str(shared) + '-fast-0-draw-0-gpl-0')
        warm = Path(str(shared) + '-fast-1-draw-1-gpl-0')
        other = shared.parent / 'app-0000000000000000-fast-1-draw-1-gpl-0'
        for path, size in [(cold, 10), (warm, 100), (other, 1000)]:
            path.mkdir(parents=True)
            (path / 'archive').write_bytes(b'x' * size)
        for fast, draw in [('1', 'off'), ('0', 'skip-until-ready')]:
            self.publish(fast, draw)
            run = self.host()
            self.assertEqual(run.returncode, 0, run.stderr)
            self.assertEqual(run.stdout.splitlines()[3], str(warm))
        self.assertEqual((cold / 'archive').stat().st_size, 10)
        self.env['LIMEN_COMPILE_CACHE_ISOLATED'] = '1'
        self.publish('1', 'skip-until-ready')
        measurement = self.host()
        self.assertIn('/measure-app-', measurement.stdout.splitlines()[3])
        self.assertNotEqual(measurement.stdout.splitlines()[3], str(warm))
        self.env.pop('LIMEN_COMPILE_CACHE_ISOLATED')
        self.publish()
        # A symlink to a larger unrelated cache cannot win the scan.
        warm.rename(self.path / 'outside')
        warm.symlink_to(self.path / 'outside', target_is_directory=True)
        self.assertEqual(self.host().stdout.splitlines()[3], str(cold))

    def test_desktop_compositor_never_skips_cold_draws(self):
        self.env.update(LIMEN_FASTER_SHADER_PREPARATION='1', LIMEN_COLD_DRAW_MODE='skip-until-ready')
        for name, expected in [('labwc', 'off'), ('Xwayland', 'off'), ('Revelations', 'skip-until-ready')]:
            subprocess.run([str(self.directory / 'guest'), name], env=self.env, check=True)
            run = subprocess.run([str(self.directory / 'host'), name], env=self.env,
                                 capture_output=True, text=True)
            self.assertEqual(run.returncode, 0, run.stderr)
            self.assertEqual(run.stdout.splitlines()[2], expected, name)

    def test_rejects_malformed_or_out_of_range_policy(self):
        policy = self.publish()
        for content in ('limen-compile-v2 1 1 101 0 0 0 0\n',
                        'limen-compile-v2 1 1 10 0 0 0 0 EXTRA\n',
                        'limen-compile-v2 1 1 10 0 0 0 3\n', 'arbitrary text\n'):
            policy.write_text(content)
            self.assertNotEqual(self.host().returncode, 0)

    def test_faster_preparation_respects_host_metal_api_ceiling(self):
        for allowed in ('0', '1'):
            for fast in ('0', '1'):
                self.env['LIMEN_KK_METAL_ASYNC'] = allowed
                self.publish(fast)
                run = self.host()
                self.assertEqual(run.returncode, 0, run.stderr)
                self.assertEqual(run.stdout.splitlines()[5],
                                 '1' if allowed == fast == '1' else '0')

    def test_gpl_is_independent_and_defaults_off_for_every_application(self):
        arms = set()
        for mode in ('off', 'on', 'auto'):
            self.env['LIMEN_BACKGROUND_SHADER_MODE'] = mode
            self.publish('0', 'off')
            run = self.host()
            self.assertEqual(run.returncode, 0, run.stderr)
            self.assertEqual(run.stdout.splitlines()[4], '0' if mode == 'off' else '1')
            arms.add(run.stdout.splitlines()[3])
        self.assertEqual(len(arms), 1)

    def test_private_replay_role_preserves_game_options_and_cache_arm(self):
        self.publish()
        baseline = self.host()
        self.assertEqual(baseline.returncode, 0, baseline.stderr)
        self.assertEqual(baseline.stdout.splitlines()[6], '0')
        self.env['LIMEN_FOSSILIZE_PREWARM'] = '2'
        policy = self.publish()
        self.assertTrue(policy.read_text().startswith('limen-compile-v3 '))
        replay = self.host()
        self.assertEqual(replay.returncode, 0, replay.stderr)
        self.assertEqual(replay.stdout.splitlines()[:6], baseline.stdout.splitlines()[:6])
        self.assertEqual(replay.stdout.splitlines()[6], '1')
        self.assertIn('prewarm=1', replay.stderr)
        # Inherited host state cannot turn an ordinary game into a replay.
        self.env.pop('LIMEN_FOSSILIZE_PREWARM')
        self.env['LIMEN_KK_PREWARM_REPLAY'] = '1'
        policy = self.publish()
        self.assertTrue(policy.read_text().startswith('limen-compile-v2 '))
        game = self.host()
        self.assertEqual(game.returncode, 0, game.stderr)
        self.assertEqual(game.stdout.splitlines()[6], '0')
        policy.unlink()
        missing = self.host()
        self.assertEqual(missing.returncode, 0, missing.stderr)
        self.assertEqual(missing.stdout.splitlines()[6], '0')

    def test_rejects_invalid_replay_role_and_unknown_policy_version(self):
        policy = self.publish()
        for content in ('limen-compile-v3 1 1 10 0 0 0 0\n',
                        'limen-compile-v3 1 1 10 0 0 0 0 0\n',
                        'limen-compile-v3 1 1 10 0 0 0 0 2\n',
                        'limen-compile-v3 1 1 10 0 0 0 0 1 extra\n',
                        'limen-compile-v4 1 1 10 0 0 0 0 1\n'):
            with self.subTest(content=content):
                policy.write_text(content)
                self.assertNotEqual(self.host().returncode, 0)

    def test_rejects_symlink_and_shared_permissions(self):
        policy = self.publish()
        policy.chmod(0o644)
        self.assertNotEqual(self.host().returncode, 0)
        policy.chmod(0o600)
        target = self.path / 'target'
        policy.rename(target)
        policy.symlink_to(target)
        self.assertNotEqual(self.host().returncode, 0)


if __name__ == '__main__':
    unittest.main()
