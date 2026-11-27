#!/usr/bin/env python3
"""Build a native AArch64 Vulkan descriptor/submit reproducer from Venus smoke.

The existing smoke owns setup and validates all 4096 output words. This variant
reuses its command buffer only after queue idle and updates a non-pending set
between submissions. The deliberately small GPU workload isolates CPU decode;
its GPU busy union must come from a separately attached Metal System Trace.
"""
import argparse
from pathlib import Path
import subprocess


def replace_once(source, old, new):
    if source.count(old) != 1:
        raise ValueError(f'probe source anchor changed: {old[:60]}')
    return source.replace(old, new)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    source = (root / 'guest/venus-smoke/venus-smoke.c').read_text()
    source = replace_once(source, '#include <string.h>',
                          '#include <string.h>\n#include <time.h>\n#include <unistd.h>')
    source = replace_once(source, '"limen-venus-smoke"', '"limen-descriptor-probe"')
    source = replace_once(source, '.flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,',
                          '.flags = 0,')
    source = replace_once(source,
        '    CHECK_VK(vkQueueSubmit(queue, 1, &submit_info, VK_NULL_HANDLE));\n'
        '    CHECK_VK(vkQueueWaitIdle(queue));', r'''
    const unsigned frames = 5000, updates = 16384;
    printf("LIMEN_DESCRIPTOR_PROBE_READY:frames=%u:updates_per_frame=%u\n", frames, updates);
    fflush(stdout);
    /* A host Darwin tracing-start notification releases this gate over SSH.
     * Timeout loudly rather than reporting an idle trace as a result. */
    const char *gate = getenv("LIMEN_DESCRIPTOR_PROBE_GATE");
    if (gate) {
        unsigned attempt;
        for (attempt = 0; attempt < 1200 && access(gate, F_OK); attempt++)
            usleep(100000);
        if (attempt == 1200) {
            fprintf(stderr, "descriptor probe start gate timed out\n");
            goto fail;
        }
    }
    struct timespec start, end;
    clock_gettime(CLOCK_MONOTONIC, &start);
    for (unsigned frame = 0; frame < frames; frame++) {
        for (unsigned update = 0; update < updates; update++)
            vkUpdateDescriptorSets(device, 1, &descriptor_write, 0, NULL);
        CHECK_VK(vkQueueSubmit(queue, 1, &submit_info, VK_NULL_HANDLE));
        CHECK_VK(vkQueueWaitIdle(queue));
    }
    clock_gettime(CLOCK_MONOTONIC, &end);
    double elapsed = (end.tv_sec-start.tv_sec)+(end.tv_nsec-start.tv_nsec)/1e9;
    printf("LIMEN_DESCRIPTOR_PROBE:frames=%u:updates=%u:seconds=%.9f:frame_ms=%.6f:fps=%.6f\n",
           frames, frames*updates, elapsed, elapsed*1000/frames, frames/elapsed);
''')
    (out / 'descriptor-probe.c').write_text(source)
    subprocess.run(['docker', 'run', '--rm', '--platform', 'linux/arm64',
        '--volume', f'{root}:/workspace', '--workdir', '/workspace',
        'limen-venus-builder:debian-trixie-arm64', 'sh', '-c',
        'cc -std=gnu11 -O2 -Wall -Wextra -Werror -Ibuild/upstream/vulkan-headers/include '
        f'{out.relative_to(root)}/descriptor-probe.c -ldl '
        f'-o {out.relative_to(root)}/descriptor-probe'], check=True)


if __name__ == '__main__':
    main()
