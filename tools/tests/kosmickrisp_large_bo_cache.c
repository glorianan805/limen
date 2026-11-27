#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

typedef int VkResult;
#define VK_SUCCESS 0
#define VK_ERROR_OUT_OF_DEVICE_MEMORY -2

struct kk_bo {
    uint64_t size_B;
    uint64_t gpu;
    void *cpu;
};

struct util_dynarray {
    struct kk_bo *entries[128];
    unsigned count;
};

struct kk_cmd_pool {
    struct { int base; } vk;
    struct util_dynarray free_large_bos;
    uint64_t free_large_bo_bytes;
    bool large_bo_cache_enabled;
    bool large_bo_cache_stats;
    uint64_t large_bo_cache_hits;
    uint64_t large_bo_cache_misses;
    uint64_t large_bo_cache_discards;
    uint64_t large_bo_cache_peak_bytes;
};

#define util_dynarray_foreach(a, type, it) \
    for (type *it = (a)->entries; it < (a)->entries + (a)->count; ++it)
#define util_dynarray_clear(a) ((a)->count = 0)
#define util_dynarray_pop(a, type) ((a)->entries[--(a)->count])
#define util_dynarray_num_elements(a, type) ((a)->count)
#define util_dynarray_append(a, value) ((a)->entries[(a)->count++] = (value))
#define MAX2(a, b) ((a) > (b) ? (a) : (b))

static unsigned allocations;
static unsigned destructions;
static bool fail_next_allocation;

static void *
kk_cmd_pool_device(struct kk_cmd_pool *pool)
{
    return pool;
}

static VkResult
kk_alloc_bo(void *device, void *log, uint64_t size, uint64_t alignment,
            struct kk_bo **out)
{
    (void)device;
    (void)log;
    (void)alignment;
    allocations++;
    if (fail_next_allocation) {
        fail_next_allocation = false;
        return VK_ERROR_OUT_OF_DEVICE_MEMORY;
    }
    *out = calloc(1, sizeof(**out));
    assert(*out);
    **out = (struct kk_bo){size, 0x10000000, (void *)0x20000000};
    return VK_SUCCESS;
}

static void
kk_destroy_bo(void *device, struct kk_bo *bo)
{
    (void)device;
    destructions++;
    free(bo);
}

#include "cache-under-test.h"

static struct kk_bo *
allocate(struct kk_cmd_pool *pool, uint32_t size, uint32_t alignment)
{
    struct kk_bo *bo = NULL;
    assert(kk_cmd_pool_alloc_large_bo(pool, size, alignment, &bo) == VK_SUCCESS);
    assert(bo);
    return bo;
}

static void
test_active_buffers_are_not_reused(void)
{
    struct kk_cmd_pool pool = {
        .large_bo_cache_enabled = true,
        .large_bo_cache_stats = true,
    };
    struct kk_bo *first = allocate(&pool, 256 * 1024, 4);
    struct kk_bo *second = allocate(&pool, 256 * 1024, 4);
    assert(first != second);
    kk_cmd_pool_free_large_bo(&pool, first);
    assert(allocate(&pool, 256 * 1024, 4) == first);
    assert(pool.large_bo_cache_hits == 1);
    assert(pool.large_bo_cache_misses == 2);
    kk_cmd_pool_free_large_bo(&pool, first);
    kk_cmd_pool_free_large_bo(&pool, second);
    kk_cmd_pool_destroy_large_bos(&pool);
}

static void
test_best_fit_and_last_slot_removal(void)
{
    struct kk_cmd_pool pool = {.large_bo_cache_enabled = true};
    struct kk_bo *large = allocate(&pool, 512 * 1024, 4);
    struct kk_bo *small = allocate(&pool, 256 * 1024, 4);
    kk_cmd_pool_free_large_bo(&pool, large);
    kk_cmd_pool_free_large_bo(&pool, small);
    assert(allocate(&pool, 256 * 1024, 4) == small);
    assert(pool.free_large_bo_bytes == large->size_B);
    assert(allocate(&pool, 256 * 1024, 4) == large);
    assert(pool.free_large_bo_bytes == 0);
    assert(pool.free_large_bos.count == 0);
    kk_destroy_bo(&pool, small);
    kk_destroy_bo(&pool, large);
}

static void
test_size_and_alignment_mismatches_remain_cached(void)
{
    struct kk_cmd_pool pool = {.large_bo_cache_enabled = true};
    struct kk_bo *huge = allocate(&pool, 2 * 1024 * 1024, 4);
    struct kk_bo *unaligned = allocate(&pool, 256 * 1024, 4);
    unaligned->gpu += 4;
    kk_cmd_pool_free_large_bo(&pool, huge);
    kk_cmd_pool_free_large_bo(&pool, unaligned);
    struct kk_bo *fresh = allocate(&pool, 256 * 1024, 16);
    assert(fresh != huge && fresh != unaligned);
    assert(pool.free_large_bos.count == 2);
    kk_destroy_bo(&pool, fresh);
    kk_cmd_pool_destroy_large_bos(&pool);
}

static void
test_byte_budget_releases_excess(void)
{
    struct kk_cmd_pool pool = {.large_bo_cache_enabled = true};
    struct kk_bo *first = allocate(&pool, 64 * 1024 * 1024, 4);
    struct kk_bo *excess = allocate(&pool, 256 * 1024, 4);
    unsigned before = destructions;
    kk_cmd_pool_free_large_bo(&pool, first);
    kk_cmd_pool_free_large_bo(&pool, excess);
    assert(destructions == before + 1);
    assert(pool.free_large_bo_bytes == 64 * 1024 * 1024);
    kk_cmd_pool_destroy_large_bos(&pool);
    assert(pool.free_large_bo_bytes == 0);
}

static void
test_object_budget_releases_excess(void)
{
    struct kk_cmd_pool pool = {.large_bo_cache_enabled = true};
    struct kk_bo *buffers[129];
    for (unsigned i = 0; i < 129; i++)
        buffers[i] = allocate(&pool, 256 * 1024, 4);
    unsigned before = destructions;
    for (unsigned i = 0; i < 129; i++)
        kk_cmd_pool_free_large_bo(&pool, buffers[i]);
    assert(pool.free_large_bos.count == 128);
    assert(destructions == before + 1);
    kk_cmd_pool_destroy_large_bos(&pool);
}

static void
test_oom_trims_before_one_retry(void)
{
    struct kk_cmd_pool pool = {.large_bo_cache_enabled = true};
    kk_cmd_pool_free_large_bo(&pool, allocate(&pool, 256 * 1024, 4));
    unsigned before = allocations;
    fail_next_allocation = true;
    struct kk_bo *bo = allocate(&pool, 1024 * 1024, 4);
    assert(allocations == before + 2);
    assert(pool.free_large_bo_bytes == 0);
    assert(pool.free_large_bos.count == 0);
    kk_destroy_bo(&pool, bo);
}

static void
test_disabled_cache_keeps_original_release_behavior(void)
{
    struct kk_cmd_pool pool = {0};
    struct kk_bo *bo = allocate(&pool, 256 * 1024, 4);
    unsigned before = destructions;
    kk_cmd_pool_free_large_bo(&pool, bo);
    assert(destructions == before + 1);
    assert(pool.free_large_bo_bytes == 0);
}

int
main(void)
{
    test_active_buffers_are_not_reused();
    test_best_fit_and_last_slot_removal();
    test_size_and_alignment_mismatches_remain_cached();
    test_byte_budget_releases_excess();
    test_object_budget_releases_excess();
    test_oom_trims_before_one_retry();
    test_disabled_cache_keeps_original_release_behavior();
    puts("KOSMICKRISP_LARGE_BO_CACHE_OK: seven allocator ownership/budget tests");
}
