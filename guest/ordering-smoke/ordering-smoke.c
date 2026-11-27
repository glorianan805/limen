/*
 * x86-TSO ordering checks for the x86-64 game-code path.
 *
 * Build both PE32 and PE32+: native AArch64 Proton/Wine runs the former
 * through WoW64/FEX and the latter through ARM64EC/FEX.
 *
 * Four cases are exercised:
 *   1. Relaxed store buffering (SB) is an allowed-outcome control. Both loads
 *      seeing zero is permitted by x86 TSO and is recorded, never treated as
 *      a failure.
 *   2. Message passing (MP) checks x86's preserved store order. If thread B
 *      observes A's second store, it may not then miss A's first store.
 *   3. Fenced SB inserts a real full memory barrier between each store/load.
 *      Both loads seeing zero is then forbidden.
 *   4. IRIW checks that two readers cannot disagree about the order of two
 *      independent stores (x86 TSO preserves load/load ordering).
 *
 * Interlocked operations coordinate independent trials only; no coordinator
 * operation appears between the memory accesses under test.
 */

#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <windows.h>

enum {
    ITERATIONS = 500000,
    TEST_SB_RELAXED = 0,
    TEST_MESSAGE_PASSING = 1,
    TEST_SB_FENCED = 2,
    TEST_IRIW = 3,
    TEST_COUNT = 4,
    WORKER_COUNT = 4,
};

static _Atomic LONG left_word;
static _Atomic LONG right_word;
static _Atomic LONG left_result;
static _Atomic LONG right_result;
static _Atomic LONG iriw_results[4];
static volatile LONG phase;
static volatile LONG completed;
static volatile LONG test_kind;

static LONG current_phase(void) {
    return InterlockedCompareExchange(&phase, 0, 0);
}

static LONG current_test(void) {
    return InterlockedCompareExchange(&test_kind, 0, 0);
}

static DWORD WINAPI worker(void *parameter) {
    const intptr_t side = (intptr_t)parameter;
    const LONG total_iterations = ITERATIONS * TEST_COUNT;

    for (LONG trial = 1; trial <= total_iterations; ++trial) {
        while (current_phase() < trial) {
            SwitchToThread();
        }

        const LONG kind = current_test();
        switch (kind) {
        case TEST_SB_RELAXED:
            if (side >= 2) break;
            if (side == 0) {
                atomic_store_explicit(&left_word, 1, memory_order_relaxed);
                atomic_store_explicit(
                    &left_result,
                    atomic_load_explicit(&right_word, memory_order_relaxed),
                    memory_order_relaxed);
            } else {
                atomic_store_explicit(&right_word, 1, memory_order_relaxed);
                atomic_store_explicit(
                    &right_result,
                    atomic_load_explicit(&left_word, memory_order_relaxed),
                    memory_order_relaxed);
            }
            break;

        case TEST_MESSAGE_PASSING:
            if (side >= 2) break;
            if (side == 0) {
                atomic_store_explicit(&left_word, 1, memory_order_relaxed);
                atomic_store_explicit(&right_word, 1, memory_order_relaxed);
            } else {
                const LONG observed_second =
                    atomic_load_explicit(&right_word, memory_order_relaxed);
                const LONG observed_first =
                    atomic_load_explicit(&left_word, memory_order_relaxed);
                atomic_store_explicit(
                    &right_result, observed_second, memory_order_relaxed);
                atomic_store_explicit(
                    &left_result, observed_first, memory_order_relaxed);
            }
            break;

        case TEST_SB_FENCED:
            if (side >= 2) break;
            if (side == 0) {
                atomic_store_explicit(&left_word, 1, memory_order_relaxed);
                MemoryBarrier();
                atomic_store_explicit(
                    &left_result,
                    atomic_load_explicit(&right_word, memory_order_relaxed),
                    memory_order_relaxed);
            } else {
                atomic_store_explicit(&right_word, 1, memory_order_relaxed);
                MemoryBarrier();
                atomic_store_explicit(
                    &right_result,
                    atomic_load_explicit(&left_word, memory_order_relaxed),
                    memory_order_relaxed);
            }
            break;

        case TEST_IRIW:
            if (side == 0) {
                atomic_store_explicit(&left_word, 1, memory_order_relaxed);
            } else if (side == 1) {
                atomic_store_explicit(&right_word, 1, memory_order_relaxed);
            } else {
                const LONG first = atomic_load_explicit(
                    side == 2 ? &left_word : &right_word, memory_order_relaxed);
                const LONG second = atomic_load_explicit(
                    side == 2 ? &right_word : &left_word, memory_order_relaxed);
                atomic_store_explicit(
                    &iriw_results[(side - 2) * 2], first, memory_order_relaxed);
                atomic_store_explicit(
                    &iriw_results[(side - 2) * 2 + 1], second, memory_order_relaxed);
            }
            break;

        default:
            return 3;
        }

        InterlockedIncrement(&completed);
        while (current_phase() == trial) {
            SwitchToThread();
        }
    }
    return 0;
}

static void begin_trial(LONG trial, LONG kind) {
    atomic_store_explicit(&left_word, 0, memory_order_relaxed);
    atomic_store_explicit(&right_word, 0, memory_order_relaxed);
    atomic_store_explicit(&left_result, -1, memory_order_relaxed);
    atomic_store_explicit(&right_result, -1, memory_order_relaxed);
    InterlockedExchange(&completed, 0);
    InterlockedExchange(&test_kind, kind);
    InterlockedExchange(&phase, trial);
}

static void wait_for_trial(void) {
    while (InterlockedCompareExchange(&completed, 0, 0) != WORKER_COUNT) {
        SwitchToThread();
    }
}

int main(void) {
    HANDLE workers[WORKER_COUNT];
    for (intptr_t side = 0; side < WORKER_COUNT; ++side) {
        workers[side] = CreateThread(NULL, 0, worker, (void *)side, 0, NULL);
        if (workers[side] == NULL) {
            fputs("LIMEN_FEX_ORDERING_FAILED:create-thread\n", stderr);
            return 2;
        }
    }
    printf("LIMEN_FEX_ORDERING_ABI:%s\n", sizeof(void *) == 4 ? "i386" : "x86_64");

    LONG trial = 0;
    LONG sb_allowed_both_zero = 0;
    LONG mp_forbidden = 0;
    LONG fenced_sb_forbidden = 0;
    LONG iriw_forbidden = 0;

    for (LONG iteration = 0; iteration < ITERATIONS; ++iteration) {
        ++trial;
        begin_trial(trial, TEST_SB_RELAXED);
        wait_for_trial();
        if (atomic_load_explicit(&left_result, memory_order_relaxed) == 0
            && atomic_load_explicit(&right_result, memory_order_relaxed) == 0) {
            ++sb_allowed_both_zero;
        }
    }

    for (LONG iteration = 0; iteration < ITERATIONS; ++iteration) {
        ++trial;
        begin_trial(trial, TEST_MESSAGE_PASSING);
        wait_for_trial();
        if (atomic_load_explicit(&right_result, memory_order_relaxed) == 1
            && atomic_load_explicit(&left_result, memory_order_relaxed) == 0) {
            ++mp_forbidden;
        }
    }

    for (LONG iteration = 0; iteration < ITERATIONS; ++iteration) {
        ++trial;
        begin_trial(trial, TEST_SB_FENCED);
        wait_for_trial();
        if (atomic_load_explicit(&left_result, memory_order_relaxed) == 0
            && atomic_load_explicit(&right_result, memory_order_relaxed) == 0) {
            ++fenced_sb_forbidden;
        }
    }

    for (LONG iteration = 0; iteration < ITERATIONS; ++iteration) {
        ++trial;
        begin_trial(trial, TEST_IRIW);
        wait_for_trial();
        if (atomic_load_explicit(&iriw_results[0], memory_order_relaxed) == 1
            && atomic_load_explicit(&iriw_results[1], memory_order_relaxed) == 0
            && atomic_load_explicit(&iriw_results[2], memory_order_relaxed) == 1
            && atomic_load_explicit(&iriw_results[3], memory_order_relaxed) == 0) {
            ++iriw_forbidden;
        }
    }

    InterlockedExchange(&phase, trial + 1);
    const DWORD wait_status = WaitForMultipleObjects(WORKER_COUNT, workers, TRUE, 10000);
    for (unsigned side = 0; side < WORKER_COUNT; ++side) {
        CloseHandle(workers[side]);
    }

    if (wait_status != WAIT_OBJECT_0) {
        printf("LIMEN_FEX_ORDERING_FAILED:worker-wait=%lu\n",
               (unsigned long)wait_status);
        return 2;
    }
    if (mp_forbidden != 0 || fenced_sb_forbidden != 0 || iriw_forbidden != 0) {
        printf(
            "LIMEN_FEX_ORDERING_FAILED:iterations=%d "
            "mp_forbidden=%ld fenced_sb_forbidden=%ld "
            "sb_allowed_both_zero=%ld iriw_forbidden=%ld\n",
            ITERATIONS,
            mp_forbidden,
            fenced_sb_forbidden,
            sb_allowed_both_zero, iriw_forbidden);
        return 1;
    }

    printf(
        "LIMEN_FEX_ORDERING_OK:iterations=%d "
        "mp_forbidden=0 fenced_sb_forbidden=0 "
        "sb_allowed_both_zero=%ld iriw_forbidden=0\n",
        ITERATIONS,
        sb_allowed_both_zero);
    return 0;
}
