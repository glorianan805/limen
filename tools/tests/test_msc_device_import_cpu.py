#!/usr/bin/env python3
"""Exercise the packaged parser and device-set importer without loading Vulkan.

The positive association receipt/database is explicitly a CPU contract fixture
around a read-only historical native profile, not a new game recording. Real
producer outputs have synthetic profiles and must be rejected by production.
"""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import argparse
import json
import os
from pathlib import Path
import platform
import shutil
import struct
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--replayer', type=Path, required=True)
    p.add_argument('--capture', type=Path, required=True)
    p.add_argument('--producer-output', type=Path, required=True)
    p.add_argument('--output', type=Path, required=True)
    a = p.parse_args()
    if platform.system() != 'Linux' or platform.machine() not in ('aarch64', 'arm64'):
        raise SystemExit('requires native AArch64 Linux; never runs a VM/game/GPU')
    out = a.output.resolve()
    if not out.is_relative_to((ROOT / 'build/results').resolve()):
        raise SystemExit('output must be under build/results')
    out.mkdir(parents=True, exist_ok=False)
    tool = out / 'tool'
    tool.mkdir()
    binary = tool / 'limen-fossilize-replay-exact'
    shutil.copyfile(a.replayer, binary)
    binary.chmod(0o755)
    source = out / 'device-fixture'
    source.mkdir()
    profile = json.loads(a.capture.read_text())
    profile_path = source / 'profile.json'
    profile_path.write_text(json.dumps(profile))
    synthetic = out / 'synthetic.json'
    synthetic.write_text(json.dumps(profile | {'synthetic': True}))
    malformed = out / 'malformed.json'
    malformed.write_text('{"schema":1,"schema":1}')
    results = []
    for name, path, code in [('valid-native-profile', profile_path, 0),
                             ('synthetic-profile', synthetic, 1),
                             ('malformed-profile', malformed, 1),
                             ('missing-profile', None, 1)]:
        env = dict(os.environ, LD_DEBUG='libs', FOSSILIZE_REPLAY_WRAPPER='/must-not-execute')
        env.pop('LIMEN_FOSSILIZE_DEVICE_PROFILE', None)
        if path:
            env['LIMEN_FOSSILIZE_DEVICE_PROFILE'] = str(path)
        run = subprocess.run([str(binary), '--limen-profile-check'], env=env,
                             capture_output=True, text=True, timeout=10)
        (out / (name + '.log')).write_text(run.stdout + run.stderr)
        observed = dict(name=name, exit=run.returncode, vulkan_loader_seen='libvulkan' in run.stderr.lower(),
                        device_success_marker='LIMEN_FOSSILIZE_RUNTIME_PROFILE ' in run.stderr)
        if code == 0:
            value = json.loads(run.stdout)
            assert value['validated'] is True and value['capture_process'] == profile['process']
        assert run.returncode == code and not observed['vulkan_loader_seen'] and not observed['device_success_marker']
        results.append(observed)

    app = profile['application']
    payload = json.dumps(dict(version=6, applicationInfo=dict(
        applicationName=app['name'], engineName=app['engine'], applicationVersion=app['version'],
        engineVersion=app['engine_version'], apiVersion=app['api_version']),
        physicalDeviceFeatures=dict(robustBufferAccess=profile['device']['core_features']['robustBufferAccess']))).encode()
    database = source / 'recording.foz'
    database.write_bytes(b'\x81FOSSILIZEDB\0\0\0\x06' + b'0' * 39 + b'1' +
                         struct.pack('<4I', len(payload), 1, 0, len(payload)) + payload)
    receipt = dict(schema=1, origin='limen-fossilize-device-capture-v1',
                   source_revision='556da9ff7d7616704dda515756219ab1dab693ec',
                   association='successful-vkCreateDevice', closed=True, coverage='unverified',
                   profile='profile.json', database='recording.foz',
                   device_token='device-' + str(profile['process']['pid']) + '-1',
                   pid=profile['process']['pid'], profile_bytes=profile_path.stat().st_size,
                   database_bytes=database.stat().st_size, database_entries=1)
    (source / 'complete.json').write_text(json.dumps(receipt))
    policy_log = out / 'policy.jsonl'
    (tool / 'limen-steam-policy').write_text(
        'import json,os,sys\n'
        'with open(os.environ["POLICY_LOG"],"a") as out: out.write(json.dumps(dict('
        'args=sys.argv[1:],profile=os.environ.get("LIMEN_FOSSILIZE_DEVICE_PROFILE")))+"\\n")\n')
    env = dict(os.environ, HOME=str(out / 'home'), LIMEN_STEAM_TOOL_ROOT=str(tool),
               VN_LIMEN_HOST_LANE='kosmickrisp', STEAM_COMPAT_CLIENT_INSTALL_PATH=str(out / 'Steam'),
               LIMEN_SHADER_PRECOMPILE='recorded', POLICY_LOG=str(policy_log))
    env.pop('XDG_CACHE_HOME', None)
    helper = ROOT / 'guest/runtime/limen-shader-cache'
    def invoke(name, command, code):
        run = subprocess.run([sys.executable, '-I', str(helper), *command], env=env,
                             capture_output=True, text=True, timeout=20)
        (out / (name + '.log')).write_text(run.stdout + run.stderr)
        assert run.returncode == code, run.stderr
        return run

    imported = invoke('import-contract-fixture', ['import-device', '230410', 'kosmickrisp', str(source)], 0)
    retained = Path(imported.stdout.strip())
    shutil.rmtree(source)
    invoke('dispatch-after-source-removal', ['precompile', '230410'], 0)
    dispatch = json.loads(policy_log.read_text())
    assert dispatch['profile'] == str(retained / 'profile.json')
    assert dispatch['args'] == ['replay', '230410', str(binary), str(retained / 'recording.foz')]
    assert not (out / 'Steam/steamrtarm64/fossilize_replay').exists()
    producer_receipt = next(a.producer_output.glob('two-devices/bound/*/complete.json'))
    rejected = invoke('reject-real-producer-synthetic-control',
                      ['import-device', '230410', 'kosmickrisp', str(producer_receipt.parent)], 2)
    assert 'CalledProcessError' not in rejected.stderr  # user-facing helper failure, no traceback
    assert len(list(retained.parent.glob('capture-*'))) == 1
    receipt['database_entries'] += 1
    (retained / 'complete.json').write_text(json.dumps(receipt))
    invoke('reject-retained-corruption', ['precompile', '230410'], 2)
    assert len(policy_log.read_text().splitlines()) == 1
    result = dict(schema=1, architecture=platform.machine(), gpu_run=False,
                  production_replayer=True, profile_checks=results,
                  positive_receipt='constructed CPU contract fixture; not a game association claim',
                  retained_import=True, replay_boundary='policy dispatch double; no Vulkan',
                  dispatch_exact_profile=True, no_steam_replayer_required=True,
                  real_producer_synthetic_capture_rejected=True, retained_corruption_rejected=True)
    (out / 'results.json').write_text(json.dumps(result, indent=2) + '\n')
    print(json.dumps(result))


if __name__ == '__main__':
    main()
