#define _GNU_SOURCE
#include "neptune_lowva.h"

#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

#define CHECK(cond, ...) do { \
    if (!(cond)) { \
        fprintf(stderr, "LOWVA_FAIL:"); \
        fprintf(stderr, __VA_ARGS__); \
        fputc('\n', stderr); \
        return 1; \
    } \
} while (0)

struct allocation {
    void *ptr;
    size_t size;
};

static int below_4g(void *ptr, size_t size)
{
    uint64_t begin = (uint64_t)(uintptr_t)ptr;
    uint64_t end = begin + (uint64_t)size;
    return begin < UINT64_C(0x100000000) &&
           end >= begin && end <= UINT64_C(0x100000000);
}

static void *map_anon(struct npt_lowva_range range, size_t size)
{
    return npt_lowva_map_fd(range, size, NPT_LOWVA_DEFAULT_ALIGNMENT,
                            PROT_READ | PROT_WRITE,
                            MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE,
                            -1, 0);
}

static int test_collision_and_reuse(void)
{
    struct npt_lowva_range range = npt_lowva_default_range();
    const size_t size = NPT_LOWVA_DEFAULT_ALIGNMENT;
    void *a = map_anon(range, size);
    CHECK(a != MAP_FAILED, "collision setup mmap: %s", strerror(errno));
    void *b = map_anon(range, size);
    CHECK(b != MAP_FAILED, "collision second mmap: %s", strerror(errno));
    CHECK(a != b, "MAP_FIXED_NOREPLACE collision was not skipped");
    CHECK((uintptr_t)b > (uintptr_t)a, "first-fit order not monotonic");
    CHECK(npt_lowva_unmap(a, size) == 0, "unmap first: %s", strerror(errno));

    void *reuse = map_anon(range, size);
    CHECK(reuse == a, "released first-fit slot was not reused: old=%p new=%p", a, reuse);

    CHECK(npt_lowva_unmap(reuse, size) == 0, "unmap reuse: %s", strerror(errno));
    CHECK(npt_lowva_unmap(b, size) == 0, "unmap second: %s", strerror(errno));
    printf("LOWVA_COLLISION_REUSE_OK:first=%p second=%p\n", a, b);
    return 0;
}

static int test_mixed_and_fragmentation(void)
{
    struct npt_lowva_range range = npt_lowva_default_range();
    enum { COUNT = 384 };
    struct allocation allocations[COUNT];
    static const size_t sizes[] = {
        4096, 65536, 131072, 262144, 1048576, 196608, 32768, 524288,
    };

    memset(allocations, 0, sizeof(allocations));
    for (size_t i = 0; i < COUNT; ++i) {
        allocations[i].size = sizes[i % (sizeof(sizes) / sizeof(sizes[0]))];
        allocations[i].ptr = map_anon(range, allocations[i].size);
        CHECK(allocations[i].ptr != MAP_FAILED,
              "mixed allocation %zu size=%zu: %s", i, allocations[i].size, strerror(errno));
        CHECK(below_4g(allocations[i].ptr, allocations[i].size),
              "mixed allocation escaped PE32: %p + %zu", allocations[i].ptr, allocations[i].size);
        ((volatile unsigned char *)allocations[i].ptr)[0] = (unsigned char)i;
        ((volatile unsigned char *)allocations[i].ptr)[allocations[i].size - 1] =
            (unsigned char)(i ^ 0xa5);
    }

    for (size_t i = 1; i < COUNT; i += 2) {
        CHECK(npt_lowva_unmap(allocations[i].ptr, allocations[i].size) == 0,
              "fragmentation unmap %zu: %s", i, strerror(errno));
        allocations[i].ptr = NULL;
    }

    struct allocation refill[COUNT / 2];
    memset(refill, 0, sizeof(refill));
    for (size_t i = 0; i < COUNT / 2; ++i) {
        refill[i].size = 65536;
        refill[i].ptr = map_anon(range, refill[i].size);
        CHECK(refill[i].ptr != MAP_FAILED,
              "fragmentation refill %zu: %s", i, strerror(errno));
        CHECK(below_4g(refill[i].ptr, refill[i].size),
              "refill escaped PE32: %p", refill[i].ptr);
    }

    for (size_t i = 0; i < COUNT; i += 2)
        CHECK(npt_lowva_unmap(allocations[i].ptr, allocations[i].size) == 0,
              "mixed cleanup %zu: %s", i, strerror(errno));
    for (size_t i = 0; i < COUNT / 2; ++i)
        CHECK(npt_lowva_unmap(refill[i].ptr, refill[i].size) == 0,
              "refill cleanup %zu: %s", i, strerror(errno));

    printf("LOWVA_MIXED_FRAGMENTATION_OK:allocations=%d refill=%d\n",
           COUNT, COUNT / 2);
    return 0;
}

static int test_exhaustion(void)
{
    struct npt_lowva_range range = {
        .begin = UINT64_C(0x50000000),
        .end = UINT64_C(0x50400000),
    };
    enum { MAX = 64 };
    void *ptrs[MAX];
    const size_t chunk = 65536;
    size_t count = 0;

    memset(ptrs, 0, sizeof(ptrs));
    while (count < MAX) {
        void *ptr = map_anon(range, chunk);
        if (ptr == MAP_FAILED)
            break;
        ptrs[count++] = ptr;
    }
    CHECK(count > 0, "exhaustion arena could not allocate first slot: %s", strerror(errno));

    errno = 0;
    void *extra = map_anon(range, chunk);
    CHECK(extra == MAP_FAILED && errno == ENOSPC,
          "exhaustion did not fail closed: ptr=%p errno=%d", extra, errno);

    for (size_t i = 0; i < count; ++i)
        CHECK(npt_lowva_unmap(ptrs[i], chunk) == 0,
              "exhaustion cleanup %zu: %s", i, strerror(errno));

    printf("LOWVA_EXHAUSTION_OK:slots=%zu bytes=%zu\n", count, count * chunk);
    return 0;
}

static int test_overflow_guards(void)
{
    struct npt_lowva_range range = npt_lowva_default_range();

    errno = 0;
    void *ptr = npt_lowva_map_fd(range, SIZE_MAX, NPT_LOWVA_DEFAULT_ALIGNMENT,
                                  PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(ptr == MAP_FAILED && (errno == EOVERFLOW || errno == ENOSPC),
          "SIZE_MAX was not rejected safely: ptr=%p errno=%d", ptr, errno);

    struct npt_lowva_range bad = { .begin = UINT64_C(0x60000000), .end = UINT64_C(0x10000000) };
    errno = 0;
    ptr = map_anon(bad, 4096);
    CHECK(ptr == MAP_FAILED && errno == EINVAL,
          "reversed range was not rejected: ptr=%p errno=%d", ptr, errno);

    errno = 0;
    ptr = npt_lowva_map_fd(range, 4096, 61440,
                            PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(ptr == MAP_FAILED && errno == EINVAL,
          "non-power-of-two alignment was not rejected: ptr=%p errno=%d", ptr, errno);

    printf("LOWVA_OVERFLOW_GUARDS_OK\n");
    return 0;
}

static int test_fd_shared_roundtrip(void)
{
    struct npt_lowva_range range = npt_lowva_default_range();
    const size_t size = 131072;
    const char initial[] = "neptune-lowva-fd-roundtrip";
    const char alias_update[] = "shared-alias-update";
    int fd = memfd_create("npt-lowva-proof", MFD_CLOEXEC);
    CHECK(fd >= 0, "memfd_create: %s", strerror(errno));
    CHECK(ftruncate(fd, (off_t)size) == 0, "ftruncate: %s", strerror(errno));

    void *low = npt_lowva_map_fd(range, size, NPT_LOWVA_DEFAULT_ALIGNMENT,
                                  PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    CHECK(low != MAP_FAILED, "fd low mmap: %s", strerror(errno));
    CHECK(below_4g(low, size), "fd map escaped PE32: %p + %zu", low, size);

    memcpy(low, initial, sizeof(initial));
    CHECK(msync(low, size, MS_SYNC) == 0, "msync: %s", strerror(errno));

    char buf[64] = {0};
    CHECK(pread(fd, buf, sizeof(initial), 0) == (ssize_t)sizeof(initial),
          "pread initial: %s", strerror(errno));
    CHECK(!memcmp(buf, initial, sizeof(initial)), "fd did not observe low-map write");

    void *alias = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    CHECK(alias != MAP_FAILED, "normal shared alias mmap: %s", strerror(errno));
    CHECK(!memcmp(alias, initial, sizeof(initial)), "alias did not observe low-map write");

    memcpy(alias, alias_update, sizeof(alias_update));
    CHECK(!memcmp(low, alias_update, sizeof(alias_update)),
          "low map did not observe alias write");

    CHECK(munmap(alias, size) == 0, "alias munmap: %s", strerror(errno));
    CHECK(npt_lowva_unmap(low, size) == 0, "low fd munmap: %s", strerror(errno));
    close(fd);

    printf("LOWVA_FD_SHARED_OK:address=%p size=%zu\n", low, size);
    return 0;
}

int main(void)
{
    long page_size = sysconf(_SC_PAGESIZE);
    struct npt_lowva_range range = npt_lowva_default_range();

    CHECK(sizeof(void *) == 8, "native helper is not 64-bit");
    CHECK(page_size > 0, "sysconf page size failed");
    printf("LOWVA_ENV:arch_pointer_bits=%zu page_size=%ld aperture=0x%08" PRIxPTR "-0x%08" PRIxPTR "\n",
           sizeof(void *) * 8, page_size, range.begin, range.end);
#ifdef MAP_32BIT
    printf("LOWVA_MAP32BIT_DEFINED:1:value=0x%x\n", MAP_32BIT);
#else
    printf("LOWVA_MAP32BIT_DEFINED:0\n");
#endif
    printf("LOWVA_FIXED_NOREPLACE_DEFINED:1:value=0x%x\n", MAP_FIXED_NOREPLACE);

    if (test_collision_and_reuse()) return 1;
    if (test_mixed_and_fragmentation()) return 1;
    if (test_exhaustion()) return 1;
    if (test_overflow_guards()) return 1;
    if (test_fd_shared_roundtrip()) return 1;

    printf("LIMEN_NEPTUNE_LOWVA_OK\n");
    return 0;
}
