/* SPDX-License-Identifier: MIT OR Apache-2.0 */
#include "pacer.h"
#include <assert.h>
#include <stdio.h>

int main(void)
{
    uint64_t next = 0;
    assert(limen_pace(&next, 100, 10) == 100 && next == 110);
    assert(limen_pace(&next, 103, 10) == 110 && next == 120);
    assert(limen_pace(&next, 114, 10) == 120 && next == 130);
    assert(limen_pace(&next, 130, 10) == 130 && next == 140);
    assert(limen_pace(&next, 141, 10) == 141 && next == 151);
    assert(limen_pace(&next, 10000, 10) == 10000 && next == 10010);
    assert(limen_pace(&next, 10001, 10) == 10010 && next == 10020);
    assert(limen_pace(&next, 10002, 0) == 10002 && next == 0);
    assert(limen_pace(&next, 10003, 10) == 10003 && next == 10013);
    puts("pacer: 9 arithmetic cases passed");
}
