/* SPDX-License-Identifier: MIT
 * Native AArch64 MP litmus. Relaxed C atomics avoid data races without adding
 * ordering to the accesses under test. Release/acquire trial coordination
 * happens outside the writer's store/store and reader's load/load sequences.
 * A positive weak control is required: zero outcomes alone cannot prove TSO.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <time.h>
#include <unistd.h>

typedef struct {
    _Alignas(128) _Atomic unsigned value;
} word;

static word data_word, flag_word, phase, done[2], results[2];
static unsigned iterations, cpu_count;

static void pin(unsigned cpu) {
    cpu_set_t mask;
    CPU_ZERO(&mask);
    CPU_SET(cpu, &mask);
    int error = pthread_setaffinity_np(pthread_self(), sizeof(mask), &mask);
    if (error != 0) {
        fprintf(stderr, "affinity cpu=%u: %s\n", cpu, strerror(error));
        exit(2);
    }
}

static void *worker(void *argument) {
    unsigned side = (unsigned)(uintptr_t)argument;
    unsigned total = iterations * cpu_count * 2;
    for (unsigned trial = 1; trial <= total; ++trial) {
        unsigned epoch = (trial - 1) / iterations;
        if ((trial - 1) % iterations == 0) {
            unsigned cpu = (epoch + side) % cpu_count;
            pin(cpu);
            printf("affinity side=%u epoch=%u requested=%u observed=%d\n",
                   side, epoch, cpu, sched_getcpu());
        }
        while (atomic_load_explicit(&phase.value, memory_order_acquire) < trial) {
            __asm__ volatile("yield");
        }
        if (side == 0) {
            atomic_store_explicit(&data_word.value, 1, memory_order_relaxed);
            atomic_store_explicit(&flag_word.value, 1, memory_order_relaxed);
        } else {
            unsigned flag = atomic_load_explicit(&flag_word.value, memory_order_relaxed);
            unsigned data = atomic_load_explicit(&data_word.value, memory_order_relaxed);
            atomic_store_explicit(&results[0].value, flag, memory_order_relaxed);
            atomic_store_explicit(&results[1].value, data, memory_order_relaxed);
        }
        atomic_store_explicit(&done[side].value, trial, memory_order_release);
    }
    return NULL;
}

int main(int argc, char **argv) {
    iterations = argc > 1 ? (unsigned)strtoul(argv[1], NULL, 10) : 1000000;
    cpu_count = (unsigned)sysconf(_SC_NPROCESSORS_ONLN);
    if (iterations == 0 || iterations > 100000000 || cpu_count < 2 || cpu_count > 64
        || (uint64_t)iterations * cpu_count * 2 > UINT32_MAX) {
        fputs("need 2..64 CPUs and 1..100000000 trials per epoch\n", stderr);
        return 2;
    }
    setvbuf(stdout, NULL, _IOLBF, 0);
    errno = 0;
    int model = prctl(0x6d4d444c, 0, 0, 0, 0);
    printf("PR_GET_MEM_MODEL=%d errno=%d cpus=%u iterations=%u\n",
           model, errno, cpu_count, iterations);
    if (model == 1) {
        errno = 0;
        int enabled = prctl(0x4d4d444c, 1, 0, 0, 0);
        int disabled = prctl(0x4d4d444c, 0, 0, 0, 0);
        int disable_errno = errno;
        int invalid = prctl(0x6d4d444c, 1, 0, 0, 0);
        int invalid_errno = errno;
        printf("fixed ABI set_tso=%d set_default=%d errno=%d invalid_get=%d errno=%d\n",
               enabled, disabled, disable_errno, invalid, invalid_errno);
        if (enabled != 0 || disabled != -1 || disable_errno != EINVAL
            || invalid != -1 || invalid_errno != EINVAL) {
            return 2;
        }
    }
    pthread_t threads[2];
    for (unsigned side = 0; side < 2; ++side) {
        int error = pthread_create(&threads[side], NULL, worker, (void *)(uintptr_t)side);
        if (error != 0) {
            fprintf(stderr, "create: %s\n", strerror(error));
            return 2;
        }
    }
    unsigned weak = 0;
    struct timespec start, end;
    clock_gettime(CLOCK_MONOTONIC, &start);
    for (unsigned trial = 1; trial <= iterations * cpu_count * 2; ++trial) {
        if (trial == iterations * cpu_count + 1) {
            puts("idle before second affinity cycle (guest continues running)");
            sleep(2);
        }
        atomic_store_explicit(&data_word.value, 0, memory_order_relaxed);
        atomic_store_explicit(&flag_word.value, 0, memory_order_relaxed);
        atomic_store_explicit(&phase.value, trial, memory_order_release);
        for (unsigned side = 0; side < 2; ++side) {
            while (atomic_load_explicit(&done[side].value, memory_order_acquire) != trial) {
                __asm__ volatile("yield");
            }
        }
        weak += atomic_load_explicit(&results[0].value, memory_order_relaxed) == 1
             && atomic_load_explicit(&results[1].value, memory_order_relaxed) == 0;
        if (trial % iterations == 0) {
            printf("MP epoch=%u trials=%u weak_cumulative=%u\n",
                   trial / iterations - 1, iterations, weak);
        }
    }
    for (unsigned side = 0; side < 2; ++side) {
        pthread_join(threads[side], NULL);
    }
    clock_gettime(CLOCK_MONOTONIC, &end);
    double seconds = (double)(end.tv_sec - start.tv_sec)
                   + (double)(end.tv_nsec - start.tv_nsec) / 1e9;
    printf("LIMEN_NATIVE_MP:trials=%u weak=%u seconds=%.6f\n",
           iterations * cpu_count * 2, weak, seconds);
    puts("LIMEN_MEMORY_MODEL_PROBE_DONE");
    return 0;
}
