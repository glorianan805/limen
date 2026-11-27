/* SPDX-License-Identifier: MIT OR Apache-2.0 */
#ifndef LIMEN_FRAME_PACER_H
#define LIMEN_FRAME_PACER_H
#include <stdint.h>

/* Nanoseconds on CLOCK_MONOTONIC. No catch-up bursts after a late frame.
 * Zero is unlimited. The first frame is free; subsequent frames keep the
 * absolute cadence, including render/present time and sleep overshoot. */
static inline uint64_t limen_pace(uint64_t *next, uint64_t now, uint64_t period)
{
    if (!period) {
        *next = 0;
        return now;
    }
    uint64_t target = *next;
    if (!target || now >= target)
        target = now;
    *next = target + period;
    return target;
}
#endif
