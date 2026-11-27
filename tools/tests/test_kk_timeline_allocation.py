"""Fault-inject Metal allocation into the patched upstream timeline initializer."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
SOURCE = ROOT / 'build/upstream/mesa-kosmickrisp-main/src/kosmickrisp/vulkan/kk_sync.c'


@unittest.skipUnless(SOURCE.exists(), 'requires pinned Mesa source checkout')
class TimelineAllocationTests(unittest.TestCase):
    def test_null_event_fails_before_signaling(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            source = directory / 'src/kosmickrisp/vulkan/kk_sync.c'
            source.parent.mkdir(parents=True)
            source.write_bytes(SOURCE.read_bytes())
            patch = ROOT / 'patches/kosmickrisp/0074-reject-unallocated-timeline-events.patch'
            subprocess.run(['git', 'apply', str(patch)], cwd=directory, check=True)
            text = source.read_text()
            initializer = text[text.index('static VkResult\nkk_timeline_init'):text.index('static void\nkk_timeline_finish')]
            harness = directory / 'test.c'
            harness.write_text('''
#include <assert.h>
#include <stddef.h>
#include <stdint.h>
typedef int VkResult;
#define VK_SUCCESS 0
#define VK_ERROR_OUT_OF_HOST_MEMORY -1
#define container_of(p, type, member) ((type *)((char *)(p) - offsetof(type, member)))
#define vk_error(dev, result) ((void)(dev), (result))
struct vk_device { int unused; };
struct vk_sync { int unused; };
struct kk_device { struct vk_device vk; void *mtl_handle; };
struct kk_sync_timeline { struct vk_sync base; void *mtl_handle; };
static void *allocated;
static unsigned signals;
static uint64_t signaled_value;
static void *mtl_new_shared_event(void *device) { (void)device; return allocated; }
static void mtl_shared_event_set_signaled_value(void *event, uint64_t value) {
   assert(event); signals++; signaled_value = value;
}
''' + initializer + '''
int main(void) {
   struct kk_device dev = {0};
   struct kk_sync_timeline timeline = {0};
   assert(kk_timeline_init(&dev.vk, &timeline.base, 17) == VK_ERROR_OUT_OF_HOST_MEMORY);
   assert(!signals && !timeline.mtl_handle);
   allocated = &dev;
   assert(kk_timeline_init(&dev.vk, &timeline.base, 42) == VK_SUCCESS);
   assert(signals == 1 && signaled_value == 42 && timeline.mtl_handle == allocated);
   return 0;
}
''')
            binary = directory / 'test'
            subprocess.run(['cc', '-Wall', '-Wextra', '-Werror', str(harness), '-o', str(binary)], check=True)
            subprocess.run([str(binary)], check=True)
