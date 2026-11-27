"""Compile the actual generated replay barrier against a CPU Vulkan boundary.

No loader or GPU is used. Check the valid semaphore create information, feature
queries and failure propagation independently of driver scheduling.
"""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'tools'))
import msc_runtime_profile as runtime


class PrewarmCompletion(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        compiler = shutil.which('clang++') or shutil.which('c++')
        headers = ROOT / 'build/upstream/vulkan-headers/include'
        source = ROOT / 'build/upstream/fossilize/cli/device.cpp'
        if not compiler or not headers.is_dir() or not source.is_file():
            raise unittest.SkipTest('Pinned Fossilize/Vulkan headers and C++ compiler required')
        transformed = runtime.transform_device(source.read_text())
        start = transformed.index('void limen_runtime_profile_prewarm_wait(')
        end = transformed.index('\n}\n}\n', start) + 2
        barrier = transformed[start:end]
        cls.temporary = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.temporary.cleanup)
        path = Path(cls.temporary.name)
        cpp = path / 'barrier.cpp'
        cpp.write_text(r'''
#include <vulkan/vulkan_core.h>
#include <cassert>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#define LOGE(...) fprintf(stderr, __VA_ARGS__)
static unsigned created, destroyed, queried;
struct Profile {
    bool enabled(const char *name) {
        assert(!strcmp(name, "timelineSemaphore"));
        ++queried;
        return getenv("CAPTURE_TIMELINE") != nullptr;
    }
};
static Profile &limen_runtime_profile() { static Profile p; return p; }
extern "C" VkResult vkCreateSemaphore(VkDevice device,
    const VkSemaphoreCreateInfo *info, const VkAllocationCallbacks *alloc,
    VkSemaphore *out) {
    assert(device != VK_NULL_HANDLE && !alloc);
    assert(info->sType == VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO && !info->flags);
    const char *mode = getenv("LIMEN_FOSSILIZE_PREWARM");
    if (!strcmp(mode, "2")) {
        assert(!info->pNext && !queried);
    } else {
        const auto *type = static_cast<const VkSemaphoreTypeCreateInfo *>(info->pNext);
        assert(type && type->semaphoreType == VK_SEMAPHORE_TYPE_TIMELINE);
        assert(type->initialValue == UINT64_C(0x4c494d5000000000));
        assert(queried == 1);
    }
    ++created;
    *out = reinterpret_cast<VkSemaphore>(uintptr_t(2));
    return getenv("CREATE_FAIL") ? VK_ERROR_DEVICE_LOST : VK_SUCCESS;
}
extern "C" void vkDestroySemaphore(VkDevice, VkSemaphore semaphore,
    const VkAllocationCallbacks *alloc) {
    assert(!alloc && semaphore == reinterpret_cast<VkSemaphore>(uintptr_t(2)));
    ++destroyed;
}
''' + barrier + r'''
int main() {
    limen_runtime_profile_prewarm_wait(reinterpret_cast<VkDevice>(uintptr_t(1)));
    printf("%u %u %u\n", created, destroyed, queried);
}
''')
        cls.binary = path / 'barrier'
        subprocess.run([compiler, '-std=c++14', '-Wall', '-Wextra', '-Werror',
                        '-Wno-missing-field-initializers', '-I' + str(headers),
                        str(cpp), '-o', str(cls.binary)], check=True)

    def run_barrier(self, mode, timeline=False, fail=False):
        env = {key: value for key, value in os.environ.items()
               if key not in ('LIMEN_FOSSILIZE_PREWARM', 'CAPTURE_TIMELINE', 'CREATE_FAIL')}
        if mode is not None:
            env['LIMEN_FOSSILIZE_PREWARM'] = mode
        if timeline:
            env['CAPTURE_TIMELINE'] = '1'
        if fail:
            env['CREATE_FAIL'] = '1'
        return subprocess.run([str(self.binary)], env=env, capture_output=True, text=True)

    def test_binary_barrier_needs_no_feature_and_keeps_legacy_control(self):
        for mode, timeline, expected in ((None, False, '0 0 0'), ('0', False, '0 0 0'),
                ('2', False, '1 1 0'), ('2', True, '1 1 0'), ('1', True, '1 1 1')):
            with self.subTest(mode=mode, timeline=timeline):
                result = self.run_barrier(mode, timeline)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.strip(), expected)

    def test_unsupported_legacy_and_driver_failure_stop_replay(self):
        legacy = self.run_barrier('1')
        self.assertNotEqual(legacy.returncode, 0)
        self.assertIn('timelineSemaphore is disabled', legacy.stderr)
        failed = self.run_barrier('2', fail=True)
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn('pipeline completion failed', failed.stderr)


if __name__ == '__main__':
    unittest.main()
