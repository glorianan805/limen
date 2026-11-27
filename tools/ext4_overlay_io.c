/* SPDX-License-Identifier: GPL-2.0-or-later
 * Limen's debugfs-only block overlay. The base is ALWAYS opened O_RDONLY.
 * Preparation may be discarded after a crash; Rust seals both before/after
 * images before publishing intent or writing the base. This is not e2undo.
 * Wire format: LMOV0001, LE64 base length, then {LE64 offset, 4096 bytes}.
 * Existing slots are overwritten; unique offsets are indexed across batches.
 */
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/stat.h>
#include <unistd.h>

#define LM_SECTOR 4096
#define LM_RECORD (8 + LM_SECTOR)
#define LM_LIMIT (16ULL * 1024 * 1024 * 1024)

/* Open-addressed hash of block offset -> record. libc tsearch() is an
 * unbalanced tree on macOS; ascending offsets made every open quadratic. */
struct lm_slot { uint64_t key, slot; }; /* key = offset + 1; 0 is empty */
struct lm_overlay {
    int base, overlay;
    uint64_t size, count, capacity;
    struct lm_slot *index;
};
static struct struct_io_manager lm_manager;

static void lm_die(const char *why)
{
    fprintf(stderr, "Limen overlay: %s: %s\n", why, strerror(errno));
    exit(74); /* debugfs otherwise ignores some individual I/O errors */
}

static void lm_io(int fd, void *bytes, size_t size, uint64_t at, int writing)
{
    unsigned char *p = bytes;
    while (size) {
        ssize_t n = writing ? pwrite(fd, p, size, at) : pread(fd, p, size, at);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) { if (!n) errno = EIO; lm_die("block I/O"); }
        size -= n; p += n; at += n;
    }
}

static uint64_t lm_hash(uint64_t offset)
{
    uint64_t x = offset / LM_SECTOR;
    x ^= x >> 33; x *= 0xff51afd7ed558ccdULL; x ^= x >> 33;
    return x;
}

static struct lm_slot *lm_probe(struct lm_slot *index, uint64_t capacity, uint64_t offset)
{
    uint64_t mask = capacity - 1, i = lm_hash(offset) & mask;
    while (index[i].key && index[i].key != offset + 1) i = (i + 1) & mask;
    return &index[i];
}

static void lm_grow(struct lm_overlay *p)
{
    uint64_t capacity = p->capacity ? p->capacity * 2 : 4096;
    struct lm_slot *index = calloc(capacity, sizeof(*index));
    if (!index) lm_die("allocate index");
    for (uint64_t i = 0; i < p->capacity; i++)
        if (p->index[i].key) *lm_probe(index, capacity, p->index[i].key - 1) = p->index[i];
    free(p->index);
    p->index = index; p->capacity = capacity;
}

static struct lm_slot *lm_find(struct lm_overlay *p, uint64_t offset, int create)
{
    if (p->capacity) {
        struct lm_slot *found = lm_probe(p->index, p->capacity, offset);
        if (found->key) return found;
    }
    if (!create) return NULL;
    if ((p->count + 1) * LM_SECTOR > LM_LIMIT) {
        errno = EFBIG; lm_die("update writes exceed 16 GiB; base is unchanged");
    }
    if ((p->count + 1) * 2 > p->capacity) lm_grow(p);
    struct lm_slot *slot = lm_probe(p->index, p->capacity, offset);
    slot->key = offset + 1; slot->slot = p->count++;
    return slot;
}

static errcode_t lm_open(const char *name, int flags, io_channel *out)
{
    (void)flags;
    /* A pseudo-device makes old/unpatched debugfs fail closed. No env fallback. */
    const char *paths = name + strlen("limen-overlay-v1:");
    char *copy = strdup(paths), *base;
    struct stat st;
    uint64_t header[2];
    io_channel ch = calloc(1, sizeof(*ch));
    struct lm_overlay *p = calloc(1, sizeof(*p));
    if (!copy || !ch || !p) lm_die("allocate channel");
    base = strchr(copy, ':');
    if (!base) { errno = EINVAL; lm_die("invalid pseudo-device"); }
    *base++ = 0;
    p->base = open(base, O_RDONLY | O_NOFOLLOW);
    if (p->base < 0 || fstat(p->base, &st)) lm_die("open read-only base");
    if (!S_ISREG(st.st_mode) || st.st_size <= 0 || st.st_size % LM_SECTOR) {
        errno = EINVAL; lm_die("invalid base geometry");
    }
    p->size = st.st_size;
    p->overlay = open(copy, O_RDWR | O_NOFOLLOW);
    if (p->overlay < 0 || flock(p->overlay, LOCK_EX | LOCK_NB) ||
        fstat(p->overlay, &st)) lm_die("open exclusively owned overlay");
    if (!S_ISREG(st.st_mode) || st.st_size < 16 ||
        (st.st_size - 16) % LM_RECORD ||
        (uint64_t)(st.st_size - 16) / LM_RECORD * LM_SECTOR > LM_LIMIT) {
        errno = EINVAL; lm_die("invalid overlay length");
    }
    lm_io(p->overlay, header, 16, 0, 0);
    if (memcmp(header, "LMOV0001", 8) || ext2fs_le64_to_cpu(header[1]) != p->size) {
        errno = EINVAL; lm_die("overlay belongs to different geometry");
    }
    uint64_t count = (st.st_size - 16) / LM_RECORD;
    for (uint64_t i = 0; i < count; i++) {
        uint64_t offset;
        lm_io(p->overlay, &offset, 8, 16 + i * LM_RECORD, 0);
        offset = ext2fs_le64_to_cpu(offset);
        if (offset % LM_SECTOR || offset > p->size - LM_SECTOR || lm_find(p, offset, 0)) {
            errno = EINVAL; lm_die("invalid or duplicate overlay block");
        }
        lm_find(p, offset, 1);
    }
    free(copy);
    ch->magic = EXT2_ET_MAGIC_IO_CHANNEL;
    ch->manager = &lm_manager;
    ch->name = strdup(name);
    if (!ch->name) lm_die("allocate name");
    ch->block_size = 1024; ch->refcount = 1;
    ch->private_data = p;
    ch->flags = CHANNEL_FLAGS_NODISCARD;
    *out = ch;
    return 0;
}

static errcode_t lm_transfer(io_channel ch, uint64_t at, uint64_t size, void *data, int writing)
{
    struct lm_overlay *p = ch->private_data;
    unsigned char buffer[LM_SECTOR], *bytes = data;
    if (at > p->size || size > p->size - at) {
        errno = EINVAL; lm_die("I/O outside base");
    }
    while (size) {
        uint64_t offset = at / LM_SECTOR * LM_SECTOR;
        size_t start = at % LM_SECTOR, n = LM_SECTOR - start;
        if (n > size) n = size;
        struct lm_slot *slot = lm_find(p, offset, 0);
        if (slot) lm_io(p->overlay, buffer, LM_SECTOR, 24 + slot->slot * LM_RECORD, 0);
        else lm_io(p->base, buffer, LM_SECTOR, offset, 0);
        if (writing) {
            memcpy(buffer + start, bytes, n);
            if (!slot) {
                slot = lm_find(p, offset, 1);
                uint64_t le = ext2fs_cpu_to_le64(offset);
                lm_io(p->overlay, &le, 8, 16 + slot->slot * LM_RECORD, 1);
            }
            lm_io(p->overlay, buffer, LM_SECTOR, 24 + slot->slot * LM_RECORD, 1);
        } else memcpy(bytes, buffer + start, n);
        at += n; bytes += n; size -= n;
    }
    return 0;
}

static errcode_t lm_read64(io_channel ch, unsigned long long block, int count, void *data)
{
    struct lm_overlay *p = ch->private_data;
    if (block > p->size / ch->block_size) { errno = EINVAL; lm_die("block offset overflow"); }
    return lm_transfer(ch, block * ch->block_size,
        count < 0 ? -(int64_t)count : (uint64_t)count * ch->block_size, data, 0);
}
static errcode_t lm_write64(io_channel ch, unsigned long long block, int count, const void *data)
{
    struct lm_overlay *p = ch->private_data;
    if (block > p->size / ch->block_size) { errno = EINVAL; lm_die("block offset overflow"); }
    return lm_transfer(ch, block * ch->block_size,
        count < 0 ? -(int64_t)count : (uint64_t)count * ch->block_size, (void *)data, 1);
}
static errcode_t lm_read(io_channel ch, unsigned long block, int count, void *data)
{ return lm_read64(ch, block, count, data); }
static errcode_t lm_write(io_channel ch, unsigned long block, int count, const void *data)
{ return lm_write64(ch, block, count, data); }
static errcode_t lm_byte(io_channel ch, unsigned long offset, int count, const void *data)
{
    if (count < 0) { errno = EINVAL; lm_die("negative byte count"); }
    return lm_transfer(ch, offset, count, (void *)data, 1);
}
static errcode_t lm_blocksize(io_channel ch, int size)
{
    if (size <= 0 || size > 65536 || (size & (size - 1))) {
        errno = EINVAL; lm_die("invalid block size");
    }
    ch->block_size = size; return 0;
}
static errcode_t lm_flush(io_channel ch)
{
    struct lm_overlay *p = ch->private_data;
    if (fsync(p->overlay)) lm_die("sync overlay");
    return 0;
}
static errcode_t lm_close(io_channel ch)
{
    if (--ch->refcount) return 0;
    lm_flush(ch);
    struct lm_overlay *p = ch->private_data;
    close(p->base); close(p->overlay);
    free(p->index); free(p); free(ch->name); free(ch);
    return 0;
}
static struct struct_io_manager lm_manager = {
    .magic = EXT2_ET_MAGIC_IO_MANAGER, .name = "limen-overlay-v1",
    .open = lm_open, .close = lm_close, .set_blksize = lm_blocksize,
    .read_blk = lm_read, .write_blk = lm_write, .flush = lm_flush,
    .write_byte = lm_byte, .read_blk64 = lm_read64, .write_blk64 = lm_write64,
    /* No discard, zeroout, options or alternate backing device. libext2fs
     * falls back to ordinary intercepted writes for zeroout. */
};
