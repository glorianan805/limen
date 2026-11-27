"""Compile pinned Venus function bodies and exercise repaired failure boundaries.

Assisted-by: LLM
Run with BEFORE=1 to demonstrate the regressions without patches 0021/0022.
The harnesses stub transport/allocation boundaries; they do not run a GPU or VM.
"""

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
import re
import resource
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
CHECKOUT = ROOT / "build/upstream/mesa-guest-stable-20261009"
PIN = "7b5c29eef7a7508d368153b5cc187ac9f73e5f7b"
PATCHES = [
    "0003-venus-26.2.3-disable-unreliable-x11-present-wait.patch",
    "0011-upstream-venus-sync-fd-signal-payload.patch",
    "0015-venus-limen-context-lane.patch",
    "0016-venus-context-process-name.patch",
    "0013-venus-pipeline-creation-errors.patch",
    "0017-venus-resource-creation-errors.patch",
    "0018-venus-constructor-errors.patch",
    "0019-venus-acquire-without-blocking-async-present.patch",
    "0007-venus-wsi-renderable-modifiers.patch",
    "0008-venus-wsi-prime-native-linear-pitch.patch",
]
BACKPORTS = [
    "0021-venus-feedback-tls-fixes.patch",
    "0022-venus-ring-wait-fixes.patch",
]
PREFIX = r"""
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#include <errno.h>
#include <limits.h>
typedef int VkResult;
#define VK_SUCCESS 0
#define VK_NOT_READY 1
#define VK_TIMEOUT 2
#define VK_ERROR_OUT_OF_HOST_MEMORY -1
#define VK_ERROR_DEVICE_LOST -4
#define VK_NULL_HANDLE 0
#define VKAPI_ATTR
#define VKAPI_CALL
#define VN_TRACE_FUNC() ((void)0)
#define STACK_ARRAY(type, name, count) type name[(count) ? (count) : 1]
#define STACK_ARRAY_FINISH(name) ((void)0)
#define typed_memcpy(dst, src, count) memcpy(dst, src, sizeof(*(src)) * (count))
#define VK_FROM_HANDLE(type, name, handle) struct type *name = (struct type *)(handle)
"""


def function(text, name):
    for match in re.finditer(r"(?m)^" + re.escape(name) + r"\(", text):
        brace = text.index("{", match.end())
        semicolon = text.find(";", match.end(), brace)
        if semicolon != -1:
            continue
        start = text.rfind("\n\n", 0, match.start()) + 2
        return text[start:text.index("\n}", brace) + 3]
    raise AssertionError("function definition not found: " + name)


class VenusBackports(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not (CHECKOUT / ".git").exists():
            raise unittest.SkipTest("pinned guest Mesa checkout is unavailable")
        cls.temp = tempfile.TemporaryDirectory(prefix="limen-venus-backports-")
        cls.work = Path(cls.temp.name)
        archive = subprocess.check_output([
            "git", "-C", str(CHECKOUT), "archive", PIN,
            "src/virtio/vulkan", "src/vulkan/wsi",
        ])
        subprocess.run(["tar", "-x", "-C", str(cls.work)], input=archive, check=True)
        for name in PATCHES + ([] if os.environ.get("BEFORE") == "1" else BACKPORTS):
            subprocess.run(
                ["git", "apply", str(ROOT / "patches/mesa" / name)],
                cwd=cls.work, check=True,
            )

    @classmethod
    def tearDownClass(cls):
        cls.temp.cleanup()

    def body(self, filename, name):
        return function(
            (self.work / "src/virtio/vulkan" / filename).read_text(), name
        )

    def run_c(self, code):
        source = self.work / (self._testMethodName + ".c")
        binary = source.with_suffix("")
        source.write_text(PREFIX + code)
        subprocess.run([
            "cc", "-std=c11", "-Wall", "-Wextra", "-Werror",
            "-Wno-unused-function", "-Wno-unused-parameter",
            "-Wno-uninitialized", "-I", str(CHECKOUT / "src"),
            str(source), "-o", str(binary),
        ], check=True, capture_output=True, text=True)
        result = subprocess.run(
            [str(binary)], cwd=self.work, capture_output=True, text=True,
            preexec_fn=lambda: resource.setrlimit(resource.RLIMIT_CORE, (0, 0)),
        )
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_semaphore_compaction_keeps_values_paired(self):
        self.run_c(r"""
typedef uintptr_t VkDevice;
typedef unsigned VkSemaphore;
struct vn_relax_state { int unused; };
static uint64_t counters[4] = {0, 10, 20, 30};
static VkResult vn_get_semaphore_counter_value(
    VkDevice d, VkSemaphore s, struct vn_relax_state *r, uint64_t *value)
{ *value = counters[s]; return VK_SUCCESS; }
BODY
int main(void) {
    VkSemaphore semaphores[] = {1, 2, 3};
    uint64_t values[] = {5, 40, 60};
    uint32_t count = 3;
    struct vn_relax_state state = {0};
    assert(vn_remove_signaled_semaphores(0, semaphores, values, &count, &state)
           == VK_NOT_READY);
    assert(count == 2 && semaphores[0] == 2 && semaphores[1] == 3);
    assert(values[0] == 40 && values[1] == 60);
    counters[2] = 50;
    assert(vn_remove_signaled_semaphores(0, semaphores, values, &count, &state)
           == VK_NOT_READY);
    assert(count == 1 && semaphores[0] == 3 && values[0] == 60);
    counters[3] = 60;
    assert(vn_remove_signaled_semaphores(0, semaphores, values, &count, &state)
           == VK_SUCCESS && count == 0);
    return 0;
}
""".replace("BODY", self.body("vn_sync.c", "vn_remove_signaled_semaphores")))

    def test_wait_any_zero_counter_needs_no_renderer_wait(self):
        self.run_c(r"""
#define VK_SEMAPHORE_WAIT_ANY_BIT 1
typedef struct vn_device *VkDevice;
typedef struct vn_semaphore *VkSemaphore;
struct vn_renderer_sync { int unused; };
struct vn_renderer { struct { bool has_timeline_sync; } info; };
struct vn_device { struct vn_renderer *renderer; unsigned queue_count; void *instance; };
struct payload { struct vn_renderer_sync **syncs; };
struct vn_semaphore { struct payload *payload; };
typedef struct {
    unsigned flags, semaphoreCount;
    VkSemaphore *pSemaphores;
    uint64_t *pValues;
} VkSemaphoreWaitInfo;
struct vn_renderer_wait {
    bool wait_any; uint64_t timeout;
    struct vn_renderer_sync **syncs;
    uint64_t *sync_values; unsigned sync_count;
};
static unsigned waits;
static void util_memset64(uint64_t *p, uint64_t v, unsigned n)
{ while (n--) *p++ = v; }
static VkResult vn_wait_semaphores_legacy(
    VkDevice d, const VkSemaphoreWaitInfo *i, uint64_t t)
{ assert(false); return VK_ERROR_DEVICE_LOST; }
static VkResult vn_renderer_wait(struct vn_renderer *r, const struct vn_renderer_wait *w)
{ waits++; assert(w->sync_count); return VK_TIMEOUT; }
static VkResult vn_result(void *i, VkResult r) { return r; }
BODY
int main(void) {
    struct vn_renderer renderer = { .info.has_timeline_sync = true };
    struct vn_device dev = { .renderer = &renderer, .queue_count = 1 };
    struct vn_renderer_sync sync = {0}, *syncs[] = {&sync, &sync};
    struct payload payload = {syncs};
    struct vn_semaphore sem = {&payload};
    VkSemaphore sems[] = {&sem, &sem, &sem};
    uint64_t values[] = {9, 0, 17};
    VkSemaphoreWaitInfo info = {VK_SEMAPHORE_WAIT_ANY_BIT, 3, sems, values};
    assert(vn_WaitSemaphores(&dev, &info, 1000) == VK_SUCCESS);
    assert(waits == 0);
    values[0] = values[1] = values[2] = 0;
    assert(vn_WaitSemaphores(&dev, &info, 1000) == VK_SUCCESS && waits == 0);
    info.flags = 0;
    assert(vn_WaitSemaphores(&dev, &info, 1000) == VK_SUCCESS && waits == 0);
    info.flags = VK_SEMAPHORE_WAIT_ANY_BIT;
    values[0] = values[1] = values[2] = 3;
    assert(vn_WaitSemaphores(&dev, &info, 1000) == VK_TIMEOUT && waits == 1);
    return 0;
}
""".replace("BODY", self.body("vn_sync.c", "vn_WaitSemaphores")))

    def test_feedback_counter_is_initialized_before_publication(self):
        self.run_c(r"""
#include "util/list.h"
typedef uintptr_t VkCommandBuffer;
struct vn_device { unsigned queue_family_count; uint32_t *queue_families; };
struct vn_feedback_slot { uint64_t counter; };
struct vn_sync_feedback_cmd {
    struct list_head head;
    struct vn_feedback_slot *src_slot;
    VkCommandBuffer *cmd_handles;
};
struct vn_sync_feedback {
    int cmd_mtx;
    struct list_head free_cmds, pending_cmds;
    unsigned free_cmd_count;
    struct vn_feedback_slot *slot;
};
static struct vn_sync_feedback *observed;
static uint64_t expected;
static unsigned stale_publications;
static void simple_mtx_lock(int *m) { assert(!*m); *m = 1; }
static void simple_mtx_unlock(int *m) {
    assert(*m); *m = 0;
    if (!list_is_empty(&observed->pending_cmds)) {
        struct vn_sync_feedback_cmd *cmd = list_first_entry(
            &observed->pending_cmds, struct vn_sync_feedback_cmd, head);
        if (cmd->src_slot->counter != expected) stale_publications++;
    }
}
static void vn_feedback_set_counter(struct vn_feedback_slot *s, uint64_t c)
{ s->counter = c; }
static struct vn_feedback_slot fresh_slot;
static VkCommandBuffer handles[] = {42};
static struct vn_sync_feedback_cmd fresh_cmd;
static struct vn_sync_feedback_cmd *vn_sync_feedback_cmd_alloc(
    struct vn_device *dev, struct vn_feedback_slot *dst) {
    fresh_cmd = (struct vn_sync_feedback_cmd){
        .src_slot = &fresh_slot, .cmd_handles = handles,
    };
    return &fresh_cmd;
}
BODY
int main(void) {
    uint32_t family = 7;
    struct vn_device dev = {1, &family};
    for (unsigned reuse = 0; reuse < 2; reuse++) {
        struct vn_sync_feedback sfb = {0};
        struct vn_feedback_slot slot = {.counter = 1};
        struct vn_sync_feedback_cmd cmd = {
            .src_slot = &slot, .cmd_handles = handles,
        };
        list_inithead(&sfb.free_cmds); list_inithead(&sfb.pending_cmds);
        if (reuse) { list_add(&cmd.head, &sfb.free_cmds); sfb.free_cmd_count = 1; }
        observed = &sfb; expected = 99; stale_publications = 0;
        assert(vn_sync_feedback_command(&dev, &sfb, family, expected) == 42);
        assert(!stale_publications);
        assert(!sfb.free_cmd_count && !list_is_empty(&sfb.pending_cmds));
    }
    return 0;
}
""".replace("BODY", self.body("vn_feedback.c", "vn_sync_feedback_command")))

    def test_sim_syncobj_deadline_and_timeout_errno(self):
        self.run_c(r"""
#ifndef ETIME
#define ETIME 62
#endif
#define DRM_SYNCOBJ_WAIT_FLAGS_WAIT_ALL 1
struct util_sync_provider { int unused; };
struct sim_sync_provider { struct util_sync_provider base; };
struct sim_syncobj { int mutex; uint64_t signaled; int pending_fd; };
static struct sim_syncobj object = {.pending_fd = 5};
static int seen_timeout;
static int64_t now = 1000000000000ll;
static int64_t os_time_get_nano(void) { return now; }
static int vn_timeout_to_poll_timeout(uint64_t t) {
    if (t == UINT64_MAX) return -1;
    return t > (uint64_t)INT_MAX * 1000000 ? INT_MAX : (t + 999999) / 1000000;
}
static struct sim_syncobj *sim_syncobj_lookup(struct sim_sync_provider *p, uint32_t h)
{ return &object; }
static void mtx_lock(int *m) { assert(!*m); *m = 1; }
static void mtx_unlock(int *m) { assert(*m); *m = 0; }
static void sim_syncobj_update_locked(struct sim_syncobj *s, int timeout)
{ seen_timeout = timeout; }
BODY
int main(void) {
    struct sim_sync_provider provider = {0};
    uint32_t handle = 1;
    errno = EINVAL;
    assert(sim_syncobj_wait(&provider.base, &handle, 1, now + 5000000, 0, NULL)
           == -ETIME);
    assert(errno == ETIME && seen_timeout == 5 && !object.mutex);
    assert(sim_syncobj_wait(&provider.base, &handle, 1, now - 1, 0, NULL) == -ETIME);
    assert(seen_timeout == 0);
    assert(sim_syncobj_wait(&provider.base, &handle, 1, INT64_MAX, 0, NULL) == -ETIME);
    assert(seen_timeout == -1);
    object.signaled = 1;
    uint32_t first = UINT32_MAX;
    assert(sim_syncobj_wait(&provider.base, &handle, 1, now, 0, &first) == 0);
    assert(first == 0);
    return 0;
}
""".replace("BODY", self.body("vn_renderer_sim_syncobj.c", "sim_syncobj_wait")))

    def test_ring_upload_does_not_reenter_public_locking_path(self):
        text = (self.work / "src/virtio/vulkan/vn_ring.c").read_text()
        helper = ""
        if "vn_ring_roundtrip_locked" in text:
            helper = function(text, "vn_ring_roundtrip_locked")
        self.run_c(r"""
#define VN_CS_ENCODER_STORAGE_POINTER 1
struct vn_cs_encoder {
    int storage_type; unsigned buffer_count;
    struct { const void *base; } buffers[1];
    size_t total_committed_size; bool needs_roundtrip;
};
struct vn_ring { struct vn_cs_encoder upload; bool locked; };
#define VN_CS_ENCODER_INITIALIZER_LOCAL(data, size) \
    { .storage_type = 1, .buffer_count = 1, .buffers = {{ data }}, \
      .total_committed_size = 0 }
static unsigned public_calls, locked_submits, roundtrips;
static bool reserve_ok = true;
static VkResult roundtrip_result = VK_SUCCESS;
static size_t vn_cs_encoder_get_len(const struct vn_cs_encoder *c)
{ return c->total_committed_size; }
static void vn_cs_encoder_reset(struct vn_cs_encoder *c)
{ c->total_committed_size = 0; }
static bool vn_cs_encoder_reserve(struct vn_cs_encoder *c, size_t n)
{ return reserve_ok; }
static void vn_cs_encoder_write(struct vn_cs_encoder *c, size_t n, const void *p, size_t m)
{ c->total_committed_size = n; }
static void vn_cs_encoder_commit(struct vn_cs_encoder *c) {}
static bool vn_cs_encoder_needs_roundtrip(const struct vn_cs_encoder *c)
{ return c->needs_roundtrip; }
static void vn_ring_roundtrip(struct vn_ring *r)
{ assert(r->locked); public_calls++; }
static VkResult vn_ring_submit_roundtrip(struct vn_ring *r, uint64_t *seqno)
{ roundtrips++; *seqno = 123; return roundtrip_result; }
static void vn_encode_vkWaitVirtqueueSeqnoMESA(struct vn_cs_encoder *c, int flags, uint64_t seqno)
{ assert(seqno == 123); c->total_committed_size = 16; }
static VkResult vn_ring_submit_locked(struct vn_ring *r, const struct vn_cs_encoder *c,
                                     void *shmem, uint32_t *seqno)
{ assert(r->locked && c->total_committed_size == 16); locked_submits++; return VK_SUCCESS; }
HELPER
BODY
int main(void) {
    uint32_t data[4] = {0};
    struct vn_cs_encoder cs = {
        .storage_type = VN_CS_ENCODER_STORAGE_POINTER, .buffer_count = 1,
        .buffers = {{data}}, .total_committed_size = sizeof(data),
    };
    struct vn_ring ring = {.locked = true, .upload.needs_roundtrip = true};
    assert(vn_ring_cs_upload_locked(&ring, &cs) == &ring.upload);
    assert(public_calls == 0 && locked_submits == 1 && roundtrips == 1);
    ring.upload.needs_roundtrip = false;
    assert(vn_ring_cs_upload_locked(&ring, &cs) == &ring.upload);
    assert(locked_submits == 1 && roundtrips == 1);
    reserve_ok = false;
    assert(vn_ring_cs_upload_locked(&ring, &cs) == NULL);
    reserve_ok = true; ring.upload.needs_roundtrip = true;
    roundtrip_result = VK_ERROR_OUT_OF_HOST_MEMORY;
    assert(vn_ring_cs_upload_locked(&ring, &cs) == &ring.upload);
    assert(roundtrips == 2 && locked_submits == 1);
    return 0;
}
""".replace("HELPER", helper).replace(
            "BODY", function(text, "vn_ring_cs_upload_locked")
        ))

    def test_imported_semaphore_compaction_keeps_stage_masks_paired(self):
        self.run_c(r"""
#define VK_STRUCTURE_TYPE_SUBMIT_INFO 1
#define VK_STRUCTURE_TYPE_SUBMIT_INFO_2 2
#define VK_STRUCTURE_TYPE_BIND_SPARSE_INFO 3
typedef uintptr_t VkDevice;
typedef unsigned VkSemaphore;
typedef uint32_t VkPipelineStageFlags;
typedef struct {
    uint32_t waitSemaphoreCount;
    const VkSemaphore *pWaitSemaphores;
    const VkPipelineStageFlags *pWaitDstStageMask;
} VkSubmitInfo;
typedef struct { VkSemaphore semaphore; } VkSemaphoreSubmitInfo;
typedef struct {
    uint32_t waitSemaphoreInfoCount; const VkSemaphoreSubmitInfo *pWaitSemaphoreInfos;
} VkSubmitInfo2;
typedef struct {
    uint32_t waitSemaphoreCount; const VkSemaphore *pWaitSemaphores;
} VkBindSparseInfo;
struct vk_queue { struct { void *device; } base; };
struct vn_queue_submission {
    unsigned wait_sem_count, batch_type;
    struct vk_queue *queue_handle;
    const VkSubmitInfo *submit_batch;
    const VkSubmitInfo2 *submit2_batch;
    const VkBindSparseInfo *sparse_batch;
    struct {
        VkSubmitInfo *submit_batch; VkSubmitInfo2 *submit2_batch;
        VkBindSparseInfo *sparse_batch;
        VkSemaphore *wait_sem_handles; VkSemaphoreSubmitInfo *wait_sem_infos;
        VkPipelineStageFlags *wait_stages;
    } temp;
};
static bool wait_ok = true;
static unsigned fd_waits;
static struct vk_queue *vk_queue_from_handle(struct vk_queue *q) { return q; }
static VkDevice vk_device_to_handle(void *d) { return (uintptr_t)d; }
static unsigned vn_get_wait_semaphore_count(struct vn_queue_submission *s)
{ return s->submit_batch->waitSemaphoreCount; }
static VkSemaphore vn_get_wait_semaphore(struct vn_queue_submission *s, unsigned i)
{ return s->submit_batch->pWaitSemaphores[i]; }
static bool vn_wait_semaphore_is_sync_fd(VkSemaphore s) { return s == 10 || s == 30; }
static bool vn_semaphore_wait_sync_fd(VkDevice d, VkSemaphore s)
{ fd_waits++; return wait_ok; }
BODY
int main(void) {
    VkSemaphore sems[] = {10, 20, 30, 40}, out_sems[4] = {0};
    VkPipelineStageFlags stages[] = {1, 2, 4, 8}, out_stages[4] = {0};
    VkSubmitInfo original = {4, sems, stages}, result = original;
    struct vk_queue queue = {0};
    struct vn_queue_submission submit = {
        .wait_sem_count = 4, .batch_type = VK_STRUCTURE_TYPE_SUBMIT_INFO,
        .queue_handle = &queue, .submit_batch = &original,
        .temp = {.submit_batch = &result, .wait_sem_handles = out_sems,
                 .wait_stages = out_stages},
    };
    assert(vn_queue_submission_init_wait_semaphores(&submit) == VK_SUCCESS);
    assert(fd_waits == 2 && result.waitSemaphoreCount == 2);
    assert(result.pWaitSemaphores[0] == 20 && result.pWaitSemaphores[1] == 40);
    assert(result.pWaitDstStageMask[0] == 2 && result.pWaitDstStageMask[1] == 8);
    assert(original.waitSemaphoreCount == 4 && stages[0] == 1);
    wait_ok = false;
    assert(vn_queue_submission_init_wait_semaphores(&submit) == VK_ERROR_DEVICE_LOST);
    return 0;
}
""".replace("BODY", self.body("vn_queue.c", "vn_queue_submission_init_wait_semaphores")))

    def test_failed_memory_import_report_does_not_dereference_missing_bo(self):
        self.run_c(r"""
#define likely(x) (x)
#define VK_DEVICE_MEMORY_REPORT_EVENT_TYPE_ALLOCATION_FAILED_EXT 1
#define VK_DEVICE_MEMORY_REPORT_EVENT_TYPE_IMPORT_EXT 2
#define VK_DEVICE_MEMORY_REPORT_EVENT_TYPE_ALLOCATE_EXT 3
#define VK_DEVICE_MEMORY_REPORT_EVENT_TYPE_UNIMPORT_EXT 4
#define VK_DEVICE_MEMORY_REPORT_EVENT_TYPE_FREE_EXT 5
#define VK_OBJECT_TYPE_DEVICE_MEMORY 8
typedef int VkDeviceMemoryReportEventTypeEXT;
typedef struct { unsigned heapIndex; } VkMemoryType;
struct vk_device { bool memory_reports; };
struct vk_device_memory {
    unsigned import_handle_type, export_handle_types, memory_type_index;
    uint64_t size;
};
struct vn_bo { uint64_t res_id; };
struct vn_device_memory {
    struct { struct vk_device_memory vk; uint64_t id; } base;
    struct vn_bo *base_bo;
};
struct vn_physical_device { struct { VkMemoryType memoryTypes[1]; } memory_properties; };
struct vn_device {
    struct { struct vk_device vk; } base;
    struct vn_physical_device *physical_device;
};
static unsigned reports;
static uint64_t last_id;
static int last_type;
static void vk_emit_device_memory_report(
    struct vk_device *d, int type, uint64_t id, uint64_t size,
    int objtype, uintptr_t object, unsigned heap)
{ reports++; last_id = id; last_type = type; assert(heap == 3); }
BODY
int main(void) {
    struct vn_physical_device physical = {.memory_properties.memoryTypes = {{3}}};
    struct vn_device dev = {.base.vk.memory_reports = true, .physical_device = &physical};
    struct vn_device_memory mem = {.base.vk.import_handle_type = 1, .base.id = 99};
    vn_device_memory_emit_report(&dev, &mem, true, VK_ERROR_OUT_OF_HOST_MEMORY);
    assert(reports == 1 && last_id == 0);
    assert(last_type == VK_DEVICE_MEMORY_REPORT_EVENT_TYPE_ALLOCATION_FAILED_EXT);
    struct vn_bo bo = {77}; mem.base_bo = &bo;
    vn_device_memory_emit_report(&dev, &mem, true, VK_SUCCESS);
    assert(reports == 2 && last_id == 77 && last_type == VK_DEVICE_MEMORY_REPORT_EVENT_TYPE_IMPORT_EXT);
    mem.base.vk.import_handle_type = 0; mem.base_bo = NULL;
    vn_device_memory_emit_report(&dev, &mem, true, VK_SUCCESS);
    assert(reports == 3 && last_id == 99 && last_type == VK_DEVICE_MEMORY_REPORT_EVENT_TYPE_ALLOCATE_EXT);
    return 0;
}
""".replace("BODY", self.body("vn_device_memory.c", "vn_device_memory_emit_report")))


if __name__ == "__main__":
    unittest.main()
