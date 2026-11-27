"""Compile the actual guest context-init body and inspect its ioctl arguments."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class ContextName(unittest.TestCase):
    def test_process_identity_with_and_without_a_lane(self):
        checkout = ROOT / 'build/upstream/mesa-guest-stable-20261009'
        filename = 'src/virtio/vulkan/vn_renderer_virtgpu.c'
        text = subprocess.check_output(['git', '-C', str(checkout), 'show', 'HEAD:' + filename], text=True)
        with tempfile.TemporaryDirectory() as name:
            work = Path(name)
            target = work / filename
            target.parent.mkdir(parents=True)
            target.write_text(text)
            patches = ['0015-venus-limen-context-lane.patch']
            if os.environ.get('BEFORE') != '1':
                patches.append('0016-venus-context-process-name.patch')
            for patch in patches:
                subprocess.run(['git', 'apply', str(ROOT / 'patches/mesa' / patch)], cwd=work, check=True)
            text = target.read_text()
            start = text.index('static int\nvirtgpu_ioctl_context_init(')
            body = text[start:text.index('\n}\n', start) + 3]
            code = r'''
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#define ARRAY_SIZE(a) (sizeof(a)/sizeof((a)[0]))
#define VIRTGPU_CONTEXT_PARAM_CAPSET_ID 1
#define VIRTGPU_CONTEXT_PARAM_NUM_RINGS 2
#define VIRTGPU_CONTEXT_PARAM_POLL_RINGS_MASK 3
#define VIRTGPU_CONTEXT_PARAM_DEBUG_NAME 4
#define DRM_IOCTL_VIRTGPU_CONTEXT_INIT 99
struct virtgpu { int unused; };
struct drm_virtgpu_context_set_param { uint64_t param, value; };
struct drm_virtgpu_context_init { unsigned num_params; uintptr_t ctx_set_params; };
static const char *process_name = "labwc", *expected;
static const char *util_get_process_name(void) __attribute__((unused));
static const char *util_get_process_name(void) { return process_name; }
static int virtgpu_ioctl(struct virtgpu *gpu, int command, void *pointer) {
 (void)gpu; assert(command == 99);
 struct drm_virtgpu_context_init *args = pointer;
 struct drm_virtgpu_context_set_param *params = (void *)args->ctx_set_params;
 assert(params[0].param == 1 && params[0].value == 4);
 assert(params[1].value == 64 && params[2].value == 0);
 assert(args->num_params == (expected ? 4u : 3u));
 if (expected) { assert(params[3].param == 4); assert(!strcmp((char *)params[3].value, expected)); }
 return 0;
}
BODY
int main(void) {
 struct virtgpu gpu = {0};
 unsetenv("VN_LIMEN_HOST_LANE"); expected = "labwc";
 assert(!virtgpu_ioctl_context_init(&gpu, 4));
 setenv("VN_LIMEN_HOST_LANE", "kosmickrisp", 1);
 expected = "limen-lane=kosmickrisp:labwc";
 assert(!virtgpu_ioctl_context_init(&gpu, 4));
 process_name = "GTAIV.exe"; setenv("VN_LIMEN_HOST_LANE", "moltenvk", 1);
 expected = "limen-lane=moltenvk:GTAIV.exe";
 assert(!virtgpu_ioctl_context_init(&gpu, 4));
 setenv("VN_LIMEN_HOST_LANE", "", 1); expected = "GTAIV.exe";
 assert(!virtgpu_ioctl_context_init(&gpu, 4));
 process_name = "DetroitBecomeHuman.exe"; expected = process_name;
 assert(!virtgpu_ioctl_context_init(&gpu, 4));
 process_name = NULL; expected = NULL;
 assert(!virtgpu_ioctl_context_init(&gpu, 4));
 process_name = "";
 assert(!virtgpu_ioctl_context_init(&gpu, 4));
 process_name = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-long";
 expected = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-";
 assert(!virtgpu_ioctl_context_init(&gpu, 4));
 setenv("VN_LIMEN_HOST_LANE", "kosmickrisp", 1);
 expected = "limen-lane=kosmickrisp:abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMN";
 assert(!virtgpu_ioctl_context_init(&gpu, 4));
 return 0;
}
'''.replace('BODY', body)
            source = work / 'check.c'
            source.write_text(code)
            binary = work / 'check'
            subprocess.run(['cc', '-Wall', '-Wextra', '-Werror', str(source), '-o', str(binary)], check=True)
            subprocess.run([str(binary)], check=True)


if __name__ == '__main__':
    unittest.main()
