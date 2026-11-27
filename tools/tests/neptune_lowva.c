#define _GNU_SOURCE
#include "neptune_lowva.h"

#include <errno.h>
#include <limits.h>
#include <sys/mman.h>
#include <unistd.h>

#ifndef MAP_FIXED_NOREPLACE
#error "Linux MAP_FIXED_NOREPLACE is required for the Neptune PE32 low-VA allocator"
#endif

static int is_power_of_two(size_t value)
{
    return value && !(value & (value - 1));
}

static int round_up_size(size_t value, size_t alignment, size_t *out)
{
    if (!value || !is_power_of_two(alignment)) {
        errno = EINVAL;
        return -1;
    }
    if (value > SIZE_MAX - (alignment - 1)) {
        errno = EOVERFLOW;
        return -1;
    }
    *out = (value + alignment - 1) & ~(alignment - 1);
    return 0;
}

static int align_up_uintptr(uintptr_t value, size_t alignment, uintptr_t *out)
{
    uintptr_t mask = (uintptr_t)alignment - 1;
    if (value > UINTPTR_MAX - mask) {
        errno = EOVERFLOW;
        return -1;
    }
    *out = (value + mask) & ~mask;
    return 0;
}

struct npt_lowva_range npt_lowva_default_range(void)
{
    struct npt_lowva_range range = {
        .begin = (uintptr_t)NPT_LOWVA_DEFAULT_BEGIN,
        .end = (uintptr_t)NPT_LOWVA_DEFAULT_END,
    };
    return range;
}

void *npt_lowva_map_fd(struct npt_lowva_range range,
                       size_t size,
                       size_t alignment,
                       int prot,
                       int flags,
                       int fd,
                       off_t offset)
{
    long page_long = sysconf(_SC_PAGESIZE);
    size_t page_size;
    size_t map_size;
    uintptr_t candidate;
    uintptr_t last;

    if (page_long <= 0) {
        errno = ENOSYS;
        return MAP_FAILED;
    }
    page_size = (size_t)page_long;

    if (!is_power_of_two(page_size) ||
        !is_power_of_two(alignment) ||
        alignment < page_size ||
        (alignment % page_size) != 0 ||
        (range.begin % page_size) != 0 ||
        (range.end % page_size) != 0 ||
        range.begin >= range.end ||
        (uint64_t)range.end > UINT64_C(0x100000000) ||
        offset < 0 ||
        ((uint64_t)offset % page_size) != 0 ||
        (flags & (MAP_FIXED | MAP_FIXED_NOREPLACE))) {
        errno = EINVAL;
        return MAP_FAILED;
    }

    if (round_up_size(size, page_size, &map_size) != 0)
        return MAP_FAILED;
    if ((uint64_t)map_size > UINT64_C(0x100000000) ||
        (uintptr_t)map_size > range.end - range.begin) {
        errno = ENOSPC;
        return MAP_FAILED;
    }
    if (align_up_uintptr(range.begin, alignment, &candidate) != 0)
        return MAP_FAILED;

    last = range.end - (uintptr_t)map_size;
    while (candidate <= last) {
        void *requested = (void *)candidate;
        void *mapped = mmap(requested, map_size, prot,
                            flags | MAP_FIXED_NOREPLACE, fd, offset);
        if (mapped != MAP_FAILED) {
            if (mapped != requested) {
                /* An old kernel silently ignoring MAP_FIXED_NOREPLACE is unsafe. */
                munmap(mapped, map_size);
                errno = ENOTSUP;
                return MAP_FAILED;
            }
            return mapped;
        }

        if (errno != EEXIST)
            return MAP_FAILED;

        if (candidate > UINTPTR_MAX - alignment)
            break;
        candidate += alignment;
    }

    errno = ENOSPC;
    return MAP_FAILED;
}

int npt_lowva_unmap(void *addr, size_t size)
{
    long page_long = sysconf(_SC_PAGESIZE);
    size_t map_size;

    if (page_long <= 0) {
        errno = ENOSYS;
        return -1;
    }
    if (round_up_size(size, (size_t)page_long, &map_size) != 0)
        return -1;
    return munmap(addr, map_size);
}
