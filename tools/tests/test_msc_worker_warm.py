#!/usr/bin/env python3
"""Run the real worker pool/spawn prefix with a CPU-only readiness child."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--headers', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[2]
    out = args.output.resolve()
    out.relative_to(root / 'build/results')
    out.mkdir(parents=True, exist_ok=False)
    for sub in ('lib', 'bin'):
        (out / sub).mkdir()
    header = (args.headers / 'kk_msc_worker.h').read_text()
    boundary = '\nstatic uint32_t\nmsc_worker_fault_requested(void)\n'
    assert header.count(boundary) == 1
    (out / 'msc_worker_spawn_prefix.h').write_text(header.split(boundary)[0] + '\n#endif\n')
    (out / 'kk_msc_worker_transport.h').write_text((args.headers / 'kk_msc_worker_transport.h').read_text())
    source = root / 'tools/tests/msc_worker_warm_probe.m'
    common = ['/usr/bin/clang', '-arch', 'arm64', '-O2', '-Wall', '-Wextra', '-Werror',
              '-Wno-missing-field-initializers']
    driver = out / 'lib/libwarm_probe.dylib'
    commands = [common + ['-DPROBE_LAUNCHER', str(source), '-o', str(out / 'launcher')],
        common + ['-DMSC_WORKER_IDLE_NS=100000000ll', '-fblocks', '-dynamiclib', '-framework', 'Foundation', '-I' + str(out), str(source), '-o', str(driver)],
        common + [str(root / 'tools/msc_compile_worker.c'), '-o', str(out / 'bin/limen-msc-compile-worker')]]
    for command in commands:
        r = subprocess.run(command, capture_output=True, text=True, timeout=60)
        if r.returncode:
            raise RuntimeError(r.stderr)
    env = {k: v for k, v in os.environ.items() if not k.startswith(('DYLD_', 'VK_', 'MESA_', 'LIMEN_', 'PROBE_'))}
    env['LIMEN_KK_MSC_WORKERS'] = '4'
    rows = []
    for warm, bad, reserve in [(False, False, False), (True, False, False),
                               (True, True, False), (True, False, True)]:
        e = dict(env, LIMEN_KK_MSC_WARM_WORKERS=str(int(warm)))
        if bad:
            e['PROBE_BAD_READY'] = '1'
        if reserve:
            e.update(PROBE_RESERVED='1', LIMEN_KK_COMPILE_QOS='1')
        if warm and not bad and not reserve:
            e['PROBE_IDLE'] = '1'
        r = subprocess.run([str(out / 'launcher'), str(driver)], env=e, capture_output=True, text=True, timeout=15)
        rows.append(dict(warm=warm, bad=bad, reserved=reserve, exit=r.returncode, stdout=r.stdout, stderr=r.stderr))
        print(r.stdout.strip())
        if r.returncode:
            raise RuntimeError(r.stderr)
    inputs = [source, Path(__file__), args.headers / 'kk_msc_worker.h', args.headers / 'kk_msc_worker_transport.h']
    result = dict(cpu_only=True, commands=commands, rows=rows,
                  sha256={str(p): hashlib.sha256(p.read_bytes()).hexdigest() for p in inputs})
    (out / 'results.json').write_text(json.dumps(result, indent=2) + '\n')


if __name__ == '__main__':
    main()
