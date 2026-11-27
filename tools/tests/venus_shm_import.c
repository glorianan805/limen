#include <assert.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/mman.h>
#include <unistd.h>

#define MAX2(a, b) ((a) > (b) ? (a) : (b))
int os_dupfd_cloexec(int fd)
{
    return fcntl(fd, F_DUPFD_CLOEXEC, 0);
}
#include "venus/vkr_host_memory.h"

int main(void)
{
    FILE *file = tmpfile();
    assert(file);
    int fd = fileno(file);
    const size_t size = 65536;
    assert(ftruncate(fd, size) == 0);
    uint32_t *resource = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    assert(resource != MAP_FAILED);
    resource[3] = 0x12345678;
    struct vkr_shm *imported = vkr_shm_import(fd, size, size);
    assert(imported);
    assert((uintptr_t)imported->ptr % size == 0);
    assert(imported->ptr != resource);
    assert(((uint32_t *)imported->ptr)[3] == resource[3]);
    ((uint32_t *)imported->ptr)[5] = 0xabcdef12;
    assert(resource[5] == 0xabcdef12);
    assert(vkr_shm_import(fd, 0, size) == NULL);
    assert(vkr_shm_import(fd, size + 1, size) == NULL);
    assert(vkr_shm_import(fd, UINT64_MAX, size) == NULL);
    assert(vkr_shm_import(fd, size, 65537) == NULL);
    assert(vkr_shm_import(-1, size, size) == NULL);
    struct vkr_shm *second = vkr_shm_import(imported->fd, size, size);
    assert(second);
    munmap(resource, size);
    fclose(file);
    vkr_shm_free(imported);
    assert(((uint32_t *)second->ptr)[3] == 0x12345678);
    assert(((uint32_t *)second->ptr)[5] == 0xabcdef12);
    vkr_shm_free(second);
    puts("SHM import: shared writes, independent lifetime, alignment and rejection tests passed");
    return 0;
}
