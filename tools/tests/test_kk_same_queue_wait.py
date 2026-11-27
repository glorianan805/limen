#!/usr/bin/env python3
"""Exercise the queue wait policy from a patched KK tree without a GPU or VM."""
import argparse
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[2]

HARNESS = r'''
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#define ARRAY_SIZE(x) (sizeof(x) / sizeof((x)[0]))
#define MAX2(x,y) ((x) > (y) ? (x) : (y))
#define OS_TIMEOUT_INFINITE UINT64_MAX
struct event { uint64_t completed; unsigned refs; };
typedef struct event mtl_shared_event;
struct kk_queue {
   void *mtl_handle;
   struct { mtl_shared_event *event; uint64_t value; } submitted_signals[64];
   unsigned next_submitted_signal;
};
static unsigned gpu_waits, cpu_waits;
static uint64_t last_timeout;
static void mtl_retain(mtl_shared_event *e) { if (e) ++e->refs; }
static void mtl_release(mtl_shared_event *e) { if (e) { assert(e->refs); --e->refs; } }
static uint64_t mtl_shared_event_get_signaled_value(mtl_shared_event *e) { return e->completed; }
static void mtl_wait_for_event(void *q, mtl_shared_event *e, uint64_t value) {
   (void)q; (void)e; (void)value; ++gpu_waits;
}
static void mtl_shared_event_wait_until_signaled_value(mtl_shared_event *e, uint64_t value, uint64_t timeout) {
   (void)e; (void)value; ++cpu_waits; last_timeout = timeout;
}
'''
CASES = r'''
static void expect(struct kk_queue *q, struct event *e, uint64_t value, unsigned gpu, unsigned cpu) {
   gpu_waits = cpu_waits = 0; last_timeout = 0;
   kk_queue_wait_sync(q, e, value);
   assert(gpu_waits == gpu && cpu_waits == cpu);
   if (cpu) assert(last_timeout == UINT64_MAX);
}
int main(void) {
   struct kk_queue q = {0}, other = {0};
   struct event events[130] = {0};
   for (unsigned i=0;i<ARRAY_SIZE(events);i++) events[i].refs=1;
   expect(&q, &events[0], 0, 0, 0);
   expect(&q, &events[0], 1, 0, 1);
   kk_queue_note_signal(&q, &events[0], 1);
   assert(events[0].refs == 2);
   expect(&q, &events[0], 1, 1, 0);
   expect(&q, &events[0], 2, 0, 1);
   expect(&other, &events[0], 1, 0, 1);
   kk_queue_note_signal(&q, &events[0], 3);
   kk_queue_note_signal(&q, &events[0], 2);
   assert(events[0].refs == 2);
   expect(&q, &events[0], 3, 1, 0);
   expect(&q, &events[0], 4, 0, 1);
   events[0].completed=4;
   expect(&q, &events[0], 4, 0, 0);
   events[0].completed=0;
   /* A moved binary payload keeps its event; its replacement has no history. */
   struct event *moved=&events[0], *replacement=&events[1];
   expect(&q, moved, 1, 1, 0);
   expect(&q, replacement, 1, 0, 1);
   for (unsigned i=1;i<65;i++) kk_queue_note_signal(&q, &events[i], i);
   assert(events[0].refs == 1);
   expect(&q, &events[0], 1, 0, 1);
   for (unsigned i=1;i<65;i++) expect(&q, &events[i], i, 1, 0);
   for (unsigned i=65;i<130;i++) kk_queue_note_signal(&q, &events[i], i);
   for (unsigned i=0;i<66;i++) { assert(events[i].refs == 1); expect(&q,&events[i],i+1,0,1); }
   for (unsigned i=66;i<130;i++) { assert(events[i].refs == 2); expect(&q,&events[i],i,1,0); }
   kk_queue_finish_signal_history(&q);
   for (unsigned i=0;i<130;i++) assert(events[i].refs==1);
   kk_queue_finish_signal_history(&q);
   puts("same-queue policy: completion, prior signal, future signal, cross-queue, binary move, eviction and lifetime PASS");
   return 0;
}
'''

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    out = args.out.resolve()
    out.relative_to((ROOT / "build/results").resolve())
    out.mkdir(parents=True, exist_ok=True)
    source = (args.source / "src/kosmickrisp/vulkan/kk_queue.c").read_text()
    start = source.index("static void\nkk_queue_note_signal(")
    end = source.index("static VkResult\nkk_queue_submit(", start)
    functions = source[start:end]
    submit = source[end:source.index("VkResult\nkk_queue_init(", end)]
    assert submit.index("mtl_signal_event(") < submit.index("kk_queue_note_signal(") < submit.index("kk_sync_timeline_note_submitted(")
    assert "kk_queue_wait_sync(queue, sync->mtl_handle, wait->wait_value)" in submit
    c = out / "policy.c"
    c.write_text(HARNESS + functions + CASES)
    binary = out / "policy"
    subprocess.run(["cc", "-std=c11", "-Wall", "-Wextra", "-Werror", "-fsanitize=address,undefined", str(c), "-o", str(binary)], check=True)
    subprocess.run([str(binary)], check=True)

if __name__ == "__main__":
    main()
