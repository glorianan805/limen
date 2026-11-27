"""Exercise the runtime's prewarm toolchain handoff with fake commands only."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
IMAGE = 'sha256:' + 'a' * 64


class PrewarmToolchainTests(unittest.TestCase):
    def setUp(self):
        results = ROOT / 'build/results/prerelease-prewarm-capture-20261023/builder-tests'
        results.mkdir(parents=True, exist_ok=True)
        self.temporary = tempfile.TemporaryDirectory(dir=results)
        self.addCleanup(self.temporary.cleanup)
        self.base = Path(self.temporary.name).resolve()
        self.project = self.base / 'project'
        (self.project / 'tools').mkdir(parents=True)
        for name in ('fex-builder.Dockerfile', 'debian-trixie.sources'):
            shutil.copyfile(ROOT / 'tools' / name, self.project / 'tools' / name)
        self.events = self.base / 'events.jsonl'
        self.commands = self.base / 'bin'
        self.commands.mkdir()
        self.command('docker', r"""
args = sys.argv[1:]
if args[0] == 'build':
    if os.environ.get('FAKE_DOCKER_FAILURE'):
        raise SystemExit(19)
    iid = Path(args[args.index('--iidfile') + 1])
    iid.write_text(os.environ['FAKE_IMAGE'] + '\n')
elif args[0] == 'create':
    assert args[1:3] == ['--platform', 'linux/arm64']
    assert args[3:] == [os.environ['FAKE_IMAGE'], '/bin/true']
    print('prewarm-fixture-container')
elif args[0] == 'rm':
    assert args[1:] == ['prewarm-fixture-container']
else:
    raise AssertionError('unexpected Docker command: ' + repr(args))
""")
        self.command('python3', r"""
args = sys.argv[1:]
assert args[0] == '-B'
assert args[1].endswith('/tools/build_prewarm_guest.py')
if '--output' in args:
    if os.environ.get('FAKE_NATIVE_FAILURE'):
        raise SystemExit(27)
    output = Path(args[args.index('--output') + 1])
    output.mkdir(parents=True, exist_ok=False)
    (output / 'build.json').write_text('mocked component; not a native artifact\n')
else:
    assert '--validate-package' in args
    assert Path(args[args.index('--validate-package') + 1]).is_dir()
""")
        source = (ROOT / 'scripts/build-runtime-guest').read_text()
        start = source.index('prewarm_component_root=${LIMEN_RUNTIME_PREWARM_ROOT:-}')
        end = source.index('\nif test "$runtime_variant" = vkd3d-3.0.1;', start)
        self.block = 'set -eu\n' + source[start:end]

    def command(self, name, body):
        path = self.commands / name
        path.write_text('#!' + sys.executable + '\n' + """import json
import os
from pathlib import Path
import sys
with open(os.environ['FAKE_EVENTS'], 'a') as stream:
    stream.write(json.dumps([Path(sys.argv[0]).name] + sys.argv[1:]) + '\\n')
""" + body)
        path.chmod(0o755)

    def run_block(self, **extra):
        environment = dict(os.environ, project_dir=str(self.project),
                           PATH=str(self.commands) + os.pathsep + os.environ['PATH'],
                           LIMEN_RUNTIME_PREWARM_ROOT='', LIMEN_BUILD_JOBS='3',
                           FAKE_IMAGE=IMAGE, FAKE_EVENTS=str(self.events))
        environment.update(extra)
        result = subprocess.run(['sh', '-c', self.block], env=environment,
                                capture_output=True, text=True, timeout=10)
        events = [json.loads(line) for line in self.events.read_text().splitlines()]
        return result, events

    def test_fresh_build_passes_exact_iid_and_preserves_pinned_inputs(self):
        result, events = self.run_block()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([(row[0], row[1]) for row in events],
                         [('docker', 'build'), ('docker', 'create'), ('python3', '-B'),
                          ('docker', 'rm'), ('python3', '-B')])
        build, create, native, _, admission = events
        self.assertEqual(build[build.index('--platform') + 1], 'linux/arm64')
        context = Path(build[-1])
        self.assertTrue(context.is_relative_to(self.project / 'build/results'))
        self.assertEqual(Path(build[build.index('--file') + 1]), context / 'Dockerfile')
        self.assertEqual(Path(build[build.index('--iidfile') + 1]), context / 'image.id')
        self.assertEqual((context / 'image.id').read_text().strip(), IMAGE)
        self.assertEqual(native[native.index('--image') + 1], IMAGE)
        self.assertEqual(native[native.index('--jobs') + 1], '3')
        self.assertEqual(create[-2], IMAGE)
        output = Path(native[native.index('--output') + 1])
        self.assertEqual(admission[admission.index('--validate-package') + 1], str(output))
        for original, copied in [('fex-builder.Dockerfile', 'Dockerfile'),
                                 ('debian-trixie.sources', 'debian-trixie.sources')]:
            expected = (ROOT / 'tools' / original).read_bytes()
            self.assertEqual((context / copied).read_bytes(), expected)
            self.assertEqual((output / 'toolchain' / copied).read_bytes(), expected)
        self.assertEqual((output / 'toolchain/image.id').read_text().strip(), IMAGE)

    def test_frozen_component_does_not_build_or_select_a_toolchain(self):
        frozen = self.base / 'frozen'
        frozen.mkdir()
        result, events = self.run_block(LIMEN_RUNTIME_PREWARM_ROOT=str(frozen))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(events, [['python3', '-B', str(self.project / 'tools/build_prewarm_guest.py'),
                                   '--validate-package', str(frozen)]])
        self.assertEqual(list(frozen.iterdir()), [])

    def test_native_failure_releases_image_reference(self):
        result, events = self.run_block(FAKE_NATIVE_FAILURE='1')
        self.assertEqual(result.returncode, 27, result.stderr)
        self.assertEqual(events[-1], ['docker', 'rm', 'prewarm-fixture-container'])
        self.assertFalse(any('--validate-package' in row for row in events))

    def test_invalid_iid_rejected_before_container_or_native_build(self):
        result, events = self.run_block(FAKE_IMAGE='floating:tag')
        self.assertEqual(result.returncode, 2)
        self.assertIn('invalid prewarm compiler image ID', result.stderr)
        self.assertEqual(len(events), 1)
        self.assertEqual(events[0][:2], ['docker', 'build'])

    def test_toolchain_build_failure_stops_component_build(self):
        result, events = self.run_block(FAKE_DOCKER_FAILURE='1')
        self.assertEqual(result.returncode, 19, result.stderr)
        self.assertEqual(len(events), 1)
        self.assertEqual(events[0][:2], ['docker', 'build'])


if __name__ == '__main__':
    unittest.main()
