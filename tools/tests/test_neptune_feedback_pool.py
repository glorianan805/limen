#!/usr/bin/env python3
"""Compile upstream feedback reuse and downstream destructors against CPU mocks."""
import argparse
from pathlib import Path
import subprocess
import tempfile


def function(source, name):
    """Extract an unchanged production function for the transport-only harness."""
    at = source.index("\n" + name + "(")
    start = source.rfind("\n\n", 0, at) + 2
    body = source.index("{", at)
    depth = 1
    end = body + 1
    while depth:
        depth += (source[end] == "{") - (source[end] == "}")
        end += 1
    return source[start:end]


HARNESS = r'''
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <stdatomic.h>
#include <pthread.h>
#include <stdio.h>
#include <inttypes.h>
#include "util/list.h"
#define NPT_COMMON_H
#define NPT_RENDERER_H
#define NPT_RING_H
#define NPT_FEEDBACK_SLOT_ALIGN 64u
#define NPT_FEEDBACK_POOL_INITIAL_SIZE 16384u
#define NPT_QUERY_FEEDBACK_SLOT_SIZE 128u
#define NPT_FENCE_FEEDBACK_SLOT_SIZE 16u
struct npt_renderer { int unused; };
struct npt_renderer_shmem { unsigned refs; void *mmap_ptr; };
struct npt_ring { _Atomic uint32_t *head; };
typedef pthread_mutex_t mtx_t;
#define mtx_plain 0
static int mtx_init(mtx_t *m, int type) { (void)type; return pthread_mutex_init(m, NULL); }
#define mtx_lock pthread_mutex_lock
#define mtx_unlock pthread_mutex_unlock
#define mtx_destroy pthread_mutex_destroy
static unsigned creates, live;
#define npt_log(...) ((void)0)
#define NPT_DEBUG(flag) false
static struct npt_renderer_shmem *npt_renderer_shmem_create(struct npt_renderer *r, size_t size) {
   (void)r;
   struct npt_renderer_shmem *s = calloc(1, sizeof(*s));
   assert(s); s->refs = 1; s->mmap_ptr = calloc(1, size);
   assert(s->mmap_ptr); creates++; live++; return s;
}
static struct npt_renderer_shmem *npt_renderer_shmem_ref(struct npt_renderer *r, struct npt_renderer_shmem *s) {
   (void)r; s->refs++; return s;
}
static void npt_renderer_shmem_unref(struct npt_renderer *r, struct npt_renderer_shmem *s) {
   (void)r; if (!--s->refs) { free(s->mmap_ptr); free(s); live--; }
}
static bool npt_ring_seqno_passed(const struct npt_ring *ring, uint32_t seqno) {
   return (int32_t)(atomic_load(ring->head) - seqno) >= 0;
}
PRODUCTION_POOL
struct npt_device {
   struct npt_renderer *renderer;
   struct npt_ring *ring;
   _Atomic bool shutting_down;
   mtx_t feedback_pool_init_mutex;
   _Atomic bool feedback_pool_inited;
   struct npt_shmem_pool feedback_pool;
   mtx_t feedback_free_mutex;
   struct list_head feedback_free;
   uint32_t feedback_free_count;
};
PRODUCTION_SLOT
PRODUCTION_REUSE
static void setup(struct npt_device *dev) {
PRODUCTION_SETUP
}
static void cleanup(struct npt_device *dev) {
PRODUCTION_CLEANUP
}
struct npt_com_base { struct { struct npt_device *device; uint64_t id; } base; };
struct feedback_aux {
   bool registered;
   struct npt_com_base *com;
   struct npt_renderer_shmem *fb_shmem;
   uint32_t fb_offset;
};
struct npt_d3d11_query_aux { struct feedback_aux base; };
struct npt_d3d11_fence_aux { struct feedback_aux base; };
struct npt_d3d12_fence_aux { struct feedback_aux base; };
static bool unregister_ok = true;
static unsigned unregister_calls;
static bool npt_dispatch_feedback_unregister_query(struct npt_ring *r, uint64_t id, uint32_t *seqno) {
   (void)r; assert(id == 42); unregister_calls++;
   if (unregister_ok) *seqno = 64;
   return unregister_ok;
}
static _Atomic uint64_t feedback_queries_created, feedback_queries_destroyed;
PRODUCTION_STATS
PRODUCTION_DESTRUCTORS
int main(void) {
   struct npt_renderer renderer = {0};
   _Atomic uint32_t head = 0;
   struct npt_ring ring = { .head = &head };
   struct npt_device dev = { .renderer = &renderer, .ring = &ring };
   struct npt_renderer_shmem *slots[256]; uint32_t offsets[256];
   setup(&dev);
   for (unsigned i = 0; i < 256; i++) {
      slots[i] = npt_device_alloc_feedback_slot(&dev, 128, &offsets[i], NULL);
      assert(slots[i]); memset((char *)slots[i]->mmap_ptr + offsets[i], 0xff, 128);
   }
   assert(creates == 2);
   for (unsigned i = 0; i < 256; i++)
      npt_device_free_feedback_slot(&dev, slots[i], offsets[i], 128, 64);
   uint32_t off; bool fresh;
   struct npt_renderer_shmem *s = npt_device_alloc_feedback_slot(&dev, 128, &off, &fresh);
   assert(creates == 3 && dev.feedback_free_count == 256 && fresh);
   npt_device_free_feedback_slot(&dev, s, off, 128, 64);
   atomic_store(&head, 64);
   for (unsigned i = 0; i < 10000; i++) {
      s = npt_device_alloc_feedback_slot(&dev, 128, &off, &fresh);
      assert(!fresh);
      for (unsigned j = 0; j < 128; j++) assert(!((unsigned char *)s->mmap_ptr)[off+j]);
      memset((char *)s->mmap_ptr + off, 0xff, 128);
      npt_device_free_feedback_slot(&dev, s, off, 128, 64);
   }
   assert(creates == 3 && dev.feedback_free_count == 257);
   s = npt_device_alloc_feedback_slot(&dev, 16, &off, &fresh);
   struct npt_renderer_shmem *fence = s; uint32_t fence_offset = off;
   npt_device_free_feedback_slot(&dev, s, off, 16, 0xfffffff0u);
   atomic_store(&head, 0x10);
   s = npt_device_alloc_feedback_slot(&dev, 16, &off, &fresh);
   assert(s == fence && off == fence_offset && !fresh);
   npt_device_free_feedback_slot(&dev, s, off, 16, 0x10);
   cleanup(&dev);
   assert(live == 0);

   // Actual query/D3D11-fence/D3D12-fence destructors retain until unregister.
   void (*destroy[])(void *) = { query_aux_destroy, npt_d3d11_fence_aux_destroy,
                                npt_d3d12_fence_aux_destroy };
   for (unsigned kind = 0; kind < 3; kind++) {
      memset(&dev, 0, sizeof(dev)); dev.renderer = &renderer; dev.ring = &ring;
      setup(&dev); atomic_store(&head, 0); unregister_ok = true;
      struct npt_com_base com = { .base = { .device = &dev, .id = 42 } };
      unsigned size = kind == 0 ? 128 : 16;
      struct feedback_aux *aux = calloc(1, sizeof(*aux)); assert(aux);
      aux->registered = true; aux->com = &com;
      aux->fb_shmem = npt_device_alloc_feedback_slot(&dev, size, &aux->fb_offset, NULL);
      s = aux->fb_shmem; off = aux->fb_offset;
      destroy[kind](aux);
      assert(dev.feedback_free_count == 1);
      uint32_t busy_offset;
      struct npt_renderer_shmem *busy = npt_device_alloc_feedback_slot(&dev, size, &busy_offset, NULL);
      assert(busy != s || busy_offset != off);
      npt_renderer_shmem_unref(&renderer, busy);
      atomic_store(&head, 64);
      uint32_t reused_offset;
      struct npt_renderer_shmem *reused = npt_device_alloc_feedback_slot(&dev, size, &reused_offset, NULL);
      assert(reused == s && reused_offset == off && dev.feedback_free_count == 0);
      // Failed unregister drops the reference; it must never make a reusable slot.
      aux = calloc(1, sizeof(*aux)); assert(aux);
      aux->registered = true; aux->com = &com; aux->fb_shmem = reused; aux->fb_offset = reused_offset;
      unregister_ok = false; destroy[kind](aux);
      assert(dev.feedback_free_count == 0);
      cleanup(&dev); assert(live == 0);
   }
   assert(unregister_calls == 6 && atomic_load(&feedback_queries_destroyed) == 2);

   // Upstream bounds retained references, and shutdown bypasses retention.
   memset(&dev, 0, sizeof(dev)); dev.renderer = &renderer; dev.ring = &ring;
   setup(&dev); atomic_store(&head, 0);
   for (unsigned i = 0; i < NPT_FEEDBACK_FREE_MAX + 1; i++) {
      s = npt_device_alloc_feedback_slot(&dev, 128, &off, NULL);
      npt_device_free_feedback_slot(&dev, s, off, 128, 64);
   }
   assert(dev.feedback_free_count == NPT_FEEDBACK_FREE_MAX);
   atomic_store(&dev.shutting_down, true);
   s = npt_device_alloc_feedback_slot(&dev, 128, &off, NULL);
   unsigned refs = s->refs;
   npt_device_free_feedback_slot(&dev, s, off, 128, 64);
   assert(s->refs == refs - 1 && dev.feedback_free_count == NPT_FEEDBACK_FREE_MAX);
   cleanup(&dev); assert(live == 0);
   puts("PASS 10000 reuses, consumed-sequence wait, zeroing, aligned fences, wrap, actual destructors, unregister failure, retention cap, teardown");
}
'''


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--source-dir", type=Path, required=True)
    args = parser.parse_args()
    root = args.source_dir.resolve()
    neptune = root / "src/virtio/neptune"
    device = (neptune / "npt_device.c").read_text()
    query = (neptune / "npt_overrides_d3d11_query.c").read_text()
    slot_start = device.index("struct npt_feedback_free_slot {")
    slot = device[slot_start:device.index("};", slot_start) + 2]
    reuse_start = device.index("#define NPT_FEEDBACK_FREE_MAX")
    reuse_end = device.index("\nstruct npt_ring *\nnpt_device_method_ring", reuse_start)
    setup_start = device.index("   mtx_init(&dev->feedback_pool_init_mutex, mtx_plain);")
    setup = device[setup_start:device.index("   npt_event_init(dev);", setup_start)]
    cleanup_start = device.index("   list_for_each_entry_safe(struct npt_feedback_free_slot, f,")
    cleanup_end = device.index("   mtx_destroy(&dev->feedback_pool_init_mutex);", cleanup_start)
    cleanup = device[cleanup_start:cleanup_end] + "   mtx_destroy(&dev->feedback_pool_init_mutex);"
    destructors = function(query, "query_aux_destroy")
    for api in ("d3d11", "d3d12"):
        destructors += "\n" + function(
            (neptune / ("npt_overrides_" + api + "_fence.c")).read_text(),
            "npt_" + api + "_fence_aux_destroy",
        )
    harness = HARNESS
    parts = {
        "PRODUCTION_POOL": '#include "' + str(neptune / "npt_shmem_pool.c") + '"',
        "PRODUCTION_SLOT": slot,
        "PRODUCTION_REUSE": device[reuse_start:reuse_end],
        "PRODUCTION_SETUP": setup,
        "PRODUCTION_CLEANUP": cleanup,
        "PRODUCTION_STATS": function(query, "query_feedback_stats"),
        "PRODUCTION_DESTRUCTORS": destructors,
    }
    for marker, source in parts.items():
        harness = harness.replace(marker, source)
    with tempfile.TemporaryDirectory(prefix="limen-feedback-pool-") as directory:
        test = Path(directory)
        (test / "test.c").write_text(harness)
        subprocess.run(
            ["cc", "-std=c11", "-Wall", "-Wextra", "-Werror", "-pthread",
             "-I" + str(root / "src"), str(test / "test.c"), "-o", str(test / "test")],
            check=True,
        )
        subprocess.run([str(test / "test")], check=True)


if __name__ == "__main__":
    main()
