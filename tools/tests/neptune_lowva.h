#ifndef LIMEN_NEPTUNE_LOWVA_H
#define LIMEN_NEPTUNE_LOWVA_H

#include <stddef.h>
#include <stdint.h>
#include <sys/types.h>

#ifdef __cplusplus
extern "C" {
#endif

/*
 * PE32-visible mappings must fit entirely below 4 GiB.  Pinned AArch64 Wine
 * reserves [0x00010000, 0x68000000) and [0x7f000000, 0x7fff0000) with
 * PROT_NONE, so a non-destructive unixlib allocator must not target those
 * ranges.  The interval below is the live low-VA window between those Wine
 * reservations.  MAP_FIXED_NOREPLACE treats current PE DLLs/native views as
 * authoritative and skips occupied slots.
 */
#define NPT_LOWVA_DEFAULT_BEGIN UINT64_C(0x68000000)
#define NPT_LOWVA_DEFAULT_END   UINT64_C(0x7f000000)
#define NPT_LOWVA_DEFAULT_ALIGNMENT ((size_t)65536)

struct npt_lowva_range {
    uintptr_t begin;
    uintptr_t end; /* exclusive */
};

struct npt_lowva_range npt_lowva_default_range(void);

/*
 * First-fit, non-destructive fixed-address mapping inside range.
 *
 * flags must contain the intended ordinary mmap sharing flags (for Neptune,
 * MAP_SHARED) but must not contain MAP_FIXED or MAP_FIXED_NOREPLACE.
 * size is rounded up to the native page size.  alignment must be a power of
 * two, page aligned, and non-zero.  offset must be page aligned.
 *
 * Returns the exact low address on success.  Returns MAP_FAILED on failure and
 * sets errno (ENOSPC means the managed aperture contains no suitable hole).
 */
void *npt_lowva_map_fd(struct npt_lowva_range range,
                       size_t size,
                       size_t alignment,
                       int prot,
                       int flags,
                       int fd,
                       off_t offset);

int npt_lowva_unmap(void *addr, size_t size);

#ifdef __cplusplus
}
#endif

#endif
