#define _GNU_SOURCE
#include "neptune_lowva.h"

#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/types.h>
#include <unistd.h>

#define TEST_SIZE ((size_t)65536)
#define TEST_OFFSET ((off_t)65536)
#define MAGIC "NPTLOWVA-FD-OFFSET"
#define ACK "PE32-ACK"

static void *low_mapping;

static int cmdline_has_target(void)
{
    const char *target = getenv("LIMEN_LOWVA_PRELOAD_TARGET");
    char buf[4096];
    int fd;
    ssize_t n;

    if (!target || !*target)
        return 0;
    fd = open("/proc/self/cmdline", O_RDONLY | O_CLOEXEC);
    if (fd < 0)
        return 0;
    n = read(fd, buf, sizeof(buf) - 1);
    close(fd);
    if (n <= 0)
        return 0;
    for (ssize_t i = 0; i < n; ++i)
        if (!buf[i]) buf[i] = ' ';
    buf[n] = 0;
    return strstr(buf, target) != NULL;
}

static void *map_worker(void *unused)
{
    (void)unused;
    usleep(1000 * 1000);

    int fd = memfd_create("neptune-lowva-live-proof", MFD_CLOEXEC);
    if (fd < 0) {
        dprintf(2, "LOWVA_PRELOAD_FAIL:memfd:%s\n", strerror(errno));
        return NULL;
    }
    if (ftruncate(fd, TEST_OFFSET + (off_t)TEST_SIZE) != 0) {
        dprintf(2, "LOWVA_PRELOAD_FAIL:ftruncate:%s\n", strerror(errno));
        close(fd);
        return NULL;
    }

    low_mapping = npt_lowva_map_fd(npt_lowva_default_range(),
                                   TEST_SIZE,
                                   NPT_LOWVA_DEFAULT_ALIGNMENT,
                                   PROT_READ | PROT_WRITE,
                                   MAP_SHARED,
                                   fd,
                                   TEST_OFFSET);
    if (low_mapping == MAP_FAILED) {
        dprintf(2, "LOWVA_PRELOAD_FAIL:mmap:%s\n", strerror(errno));
        low_mapping = NULL;
        close(fd);
        return NULL;
    }

    memcpy(low_mapping, MAGIC, sizeof(MAGIC));
    dprintf(2, "LOWVA_PRELOAD_MAP_OK:addr=%p size=%zu offset=%lld\n",
            low_mapping, TEST_SIZE, (long long)TEST_OFFSET);
    close(fd);
    return NULL;
}

__attribute__((constructor))
static void start_live_lowva_proof(void)
{
    pthread_t thread;

    if (!cmdline_has_target())
        return;
    if (pthread_create(&thread, NULL, map_worker, NULL) != 0) {
        dprintf(2, "LOWVA_PRELOAD_FAIL:pthread_create\n");
        return;
    }
    pthread_detach(thread);
}

__attribute__((destructor))
static void finish_live_lowva_proof(void)
{
    if (!low_mapping)
        return;
    if (!memcmp((char *)low_mapping + 32, ACK, sizeof(ACK)))
        dprintf(2, "LOWVA_PRELOAD_PE32_ACK_OK:addr=%p\n", low_mapping);
    else
        dprintf(2, "LOWVA_PRELOAD_PE32_ACK_MISSING:addr=%p\n", low_mapping);
    npt_lowva_unmap(low_mapping, TEST_SIZE);
}
