#!/usr/bin/env python3
"""Link ordered replay against the pinned, already-built exact-profile tools.

No game, GPU or VM is started. The existing native ARM64 Linux container is
isolated from the network; source/build inputs are mounted read-only.
"""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]
REVISION = '556da9ff7d7616704dda515756219ab1dab693ec'


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--prewarm', type=Path, required=True)
    p.add_argument('--output', type=Path, required=True)
    p.add_argument('--image', help='Explicit immutable replacement builder ID (sha256:...)')
    a = p.parse_args()
    prewarm, output = a.prewarm.resolve(), a.output.resolve()
    metadata = json.loads((prewarm / 'build.json').read_text())
    if metadata['fossilize_revision'] != REVISION or metadata['runtime_profile'] != 'runtime-json':
        raise ValueError('requires the reviewed runtime exact-profile prewarm build')
    image = a.image or metadata['builder']['local_id']
    if not image.startswith('sha256:') or len(image) != 71:
        raise ValueError('builder identity must be immutable')
    if not output.is_relative_to(ROOT / 'build/results'):
        raise ValueError('output must be inside build/results')
    output.mkdir(parents=True, exist_ok=False)
    source = ROOT / 'tools/ordered_pipeline_replay.cpp'
    command = ['docker', 'run', '--rm', '--network=none', '--platform=linux/arm64',
               '-v', f'{prewarm}:/prewarm:ro', '-v', f'{source}:/input/replay.cpp:ro',
               '-v', f'{output}:/output', image, 'sh', '-ec',
               'test "$(uname -m)" = aarch64\n'
               'c++ -std=c++14 -O2 -DNDEBUG -I/prewarm/source -I/prewarm/source/cli '
               '-I/prewarm/source/khronos -I/prewarm/source/cli/volk /input/replay.cpp '
               '/prewarm/build/cmake/libfossilize.a /prewarm/build/cmake/cli/libcli-utils.a '
               '/prewarm/build/cmake/cli/libvolk.a /prewarm/build/cmake/libminiz.a '
               '-pthread -ldl -lrt -o /output/limen-ordered-replay\n'
               'readelf -h /output/limen-ordered-replay\n']
    run = subprocess.run(command, capture_output=True, text=True)
    (output / 'build.log').write_text(run.stdout + run.stderr)
    if run.returncode:
        raise SystemExit(run.stderr)
    binary = output / 'limen-ordered-replay'
    result = dict(schema=1, fossilize_revision=REVISION, builder=image,
                  source_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
                  prewarm_build_sha256=hashlib.sha256((prewarm / 'build.json').read_bytes()).hexdigest(),
                  binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),
                  architecture='aarch64-linux-gnu', replay_run=False)
    (output / 'build.json').write_text(json.dumps(result, indent=2) + '\n')
    print(json.dumps(result, indent=2))


if __name__ == '__main__':
    main()
