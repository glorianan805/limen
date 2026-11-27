"""Exercise the exact C producer shipped by Mesa patch 0024; no Vulkan/VM/game.

Temporary sources, binaries and handoffs live under the caller's TMPDIR.
Set LIMEN_TELEMETRY_MICROBENCH=1 for baseline/enabled measurements as well.
"""
import json
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
PATCH = ROOT / 'patches/mesa/0024-venus-off-thread-present-telemetry.patch'
IDENTITY = '0123456789abcdef0123456789abcdef'
FIXTURE = r'''
#include <assert.h>
#include <fcntl.h>
#include <inttypes.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static pthread_t main_thread;
static atomic_uint clock_calls, worker_creates, file_opens;
#ifdef TELEMETRY_TEST_HOOKS
static int tracked_clock(clockid_t clock, struct timespec *value) {
   atomic_fetch_add(&clock_calls, 1);
   return clock_gettime(clock, value);
}
static int tracked_create(pthread_t *thread, const pthread_attr_t *attrs,
                          void *(*entry)(void *), void *arg) {
   atomic_fetch_add(&worker_creates, 1);
   return pthread_create(thread, attrs, entry, arg);
}
static int tracked_open(const char *path, int flags, mode_t mode) {
   /* A present caller is never allowed to perform file I/O. */
   assert(!pthread_equal(pthread_self(), main_thread));
   atomic_fetch_add(&file_opens, 1);
   return open(path, flags, mode);
}
#define clock_gettime tracked_clock
#define pthread_create tracked_create
#define open tracked_open
#endif
#ifdef BENCHMARK_PRODUCTION_LINK
#include "vn_present_telemetry.h"
#else
#include "vn_present_telemetry.c"
#endif
#ifdef TELEMETRY_TEST_HOOKS
#undef clock_gettime
#undef pthread_create
#undef open
#endif

static uint64_t now_ns(clockid_t clock) {
   struct timespec now;
   assert(!clock_gettime(clock, &now));
   return (uint64_t)now.tv_sec * 1000000000u + now.tv_nsec;
}
static void *present_many(void *ptr) {
   struct vn_present_telemetry *stats = ptr;
   for (unsigned i = 0; i < 10000; i++) {
      const uint64_t begin = vn_present_telemetry_begin(stats);
      vn_present_telemetry_end(stats, begin, i % 20 != 0);
   }
   return NULL;
}
int main(int argc, char **argv) {
   assert(argc >= 2);
   main_thread = pthread_self();
   const bool disabled = !strcmp(argv[1], "disabled") || !strcmp(argv[1], "baseline");
   if (disabled) unsetenv("LIMEN_VN_TELEMETRY_PREFIX");
   struct vn_present_telemetry *stats = vn_present_telemetry_create("Warframe.exe");
   assert(disabled ? stats == NULL : stats != NULL);
   vn_present_telemetry_swapchain_create(stats, 2, false); /* FIFO */
   vn_present_telemetry_swapchain_create(stats, 0, true);  /* IMMEDIATE replacement */
   vn_present_telemetry_present_mode(stats, 1);            /* MAILBOX dynamic override */
   vn_present_telemetry_swapchain_destroy(stats);
   bool before_destroy = false;
   uint64_t elapsed = 0, cpu = 0, calls = 10000;
   if (!strcmp(argv[1], "parallel")) {
      pthread_t threads[4];
      for (unsigned i = 0; i < 4; i++) assert(!pthread_create(&threads[i], NULL, present_many, stats));
      for (unsigned i = 0; i < 4; i++) assert(!pthread_join(threads[i], NULL));
      calls = 40000;
   } else if (!strcmp(argv[1], "heartbeat")) {
      present_many(stats);
      const struct timespec wait = { .tv_sec = 2, .tv_nsec = 200000000 };
      nanosleep(&wait, NULL);
      before_destroy = atomic_load(&file_opens) > 0;
      assert(before_destroy);
   } else {
      calls = argc > 2 ? strtoull(argv[2], NULL, 10) : 10000;
      cpu = now_ns(CLOCK_PROCESS_CPUTIME_ID);
      elapsed = now_ns(CLOCK_MONOTONIC);
      for (uint64_t i = 0; i < calls; i++) {
         const uint64_t begin = vn_present_telemetry_begin(stats);
         vn_present_telemetry_end(stats, begin, true);
      }
      elapsed = now_ns(CLOCK_MONOTONIC) - elapsed;
      cpu = now_ns(CLOCK_PROCESS_CPUTIME_ID) - cpu;
   }
   vn_present_telemetry_swapchain_destroy(stats);
   vn_present_telemetry_destroy(stats);
   if (disabled) {
      assert(!atomic_load(&clock_calls));
      assert(!atomic_load(&worker_creates));
      assert(!atomic_load(&file_opens));
   }
   printf("{\"calls\":%" PRIu64 ",\"wall_ns\":%" PRIu64 ",\"process_cpu_ns\":%" PRIu64
          ",\"clock_reads\":%u,\"worker_creates\":%u,\"file_opens\":%u,"
          "\"published_before_destroy\":%s}\n",
          calls, elapsed, cpu, atomic_load(&clock_calls), atomic_load(&worker_creates),
          atomic_load(&file_opens), before_destroy ? "true" : "false");
   return 0;
}
'''


def added_file(name):
    wanted = 'b/src/virtio/vulkan/' + name
    selected = False
    result = []
    for line in PATCH.read_text().splitlines(keepends=True):
        if line.startswith('diff --git '):
            selected = line.rstrip().endswith(' ' + wanted)
        elif selected and line.startswith('+') and not line.startswith('+++'):
            result.append(line[1:])
    if not result:
        raise AssertionError('new source missing from local Mesa patch: ' + name)
    return ''.join(result)


class VenusPresentTests(unittest.TestCase):
    def test_wsi_hook_counts_fixed_modes_and_retains_each_swapchains_override(self):
        # Compile the actual patch hook, rather than calling the counter by
        # hand. The old override-only hook passes the counter tests but fails
        # a fixed-mode game such as Wolfenstein on MoltenVK.
        patch = PATCH.read_text()
        section = patch.split('diff --git a/src/virtio/vulkan/vn_wsi.c', 1)[1]
        hook = section.split('+   const uint64_t telemetry_begin =', 1)[1].split('+   VkResult result;', 1)[0]
        hook = '   const uint64_t telemetry_begin =' + ''.join(
            line[1:] if line.startswith('+') else line for line in hook.splitlines(keepends=True))
        source = r'''
#include <assert.h>
#include "vn_present_telemetry.c"
typedef struct { unsigned swapchainCount; const uint32_t *pPresentModes; } VkSwapchainPresentModeInfoKHR;
struct vn_swapchain { atomic_uint_fast32_t telemetry_present_mode; };
struct device { struct vn_present_telemetry *present_telemetry; struct vn_swapchain chains[2]; };
struct info { unsigned swapchainCount; const unsigned *pSwapchains; const void *pNext; };
#define SWAPCHAIN_PRESENT_MODE_INFO_KHR 1
#define vk_find_struct_const(next, kind) ((const VkSwapchainPresentModeInfoKHR *)(next))
static struct vn_swapchain *vn_wsi_chain_lookup(struct device *dev, unsigned chain) { return &dev->chains[chain]; }
static void present(struct device *dev, const struct info *pPresentInfo) {
HOOK
   vn_present_telemetry_end(dev->present_telemetry, telemetry_begin, true);
}
int main(void) {
   struct device dev = { .present_telemetry = vn_present_telemetry_create("Wolfenstein.exe") };
   assert(dev.present_telemetry);
   atomic_init(&dev.chains[0].telemetry_present_mode, 2);
   atomic_init(&dev.chains[1].telemetry_present_mode, 0);
   const unsigned chains[] = {0, 1};
   struct info info = { .swapchainCount = 2, .pSwapchains = chains };
   present(&dev, &info); /* two fixed-mode swapchains, no extension */
   const uint32_t overrides[] = {1, 2};
   const VkSwapchainPresentModeInfoKHR modes = {2, overrides};
   info.pNext = &modes;
   present(&dev, &info);
   info.pNext = NULL;
   present(&dev, &info); /* per-chain overrides persist */
   assert(atomic_load(&dev.present_telemetry->dynamic_modes[0]) == 1);
   assert(atomic_load(&dev.present_telemetry->dynamic_modes[1]) == 2);
   assert(atomic_load(&dev.present_telemetry->dynamic_modes[2]) == 3);
   vn_present_telemetry_destroy(dev.present_telemetry);
   dev.present_telemetry = NULL;
   present(&dev, &info); /* disabled telemetry does not dereference chains */
}
'''.replace('HOOK', hook)
        path = self.directory / 'wsi-hook.c'
        path.write_text(source)
        binary = self.directory / 'wsi-hook'
        subprocess.run([os.environ.get('CC', 'clang'), '-std=c11', '-D_POSIX_C_SOURCE=200809L',
            '-D_DARWIN_C_SOURCE', '-DLIMEN_PRESENT_TELEMETRY_TEST', '-pthread', '-Wall',
            '-Wextra', '-Werror', '-O2', str(path), '-o', str(binary)], check=True)
        with tempfile.TemporaryDirectory(dir=self.directory) as directory:
            subprocess.run([str(binary)], env=dict(os.environ,
                LIMEN_VN_TELEMETRY_PREFIX=str(Path(directory) / IDENTITY)), check=True)

    @classmethod
    def setUpClass(cls):
        cls.temporary = tempfile.TemporaryDirectory(prefix='venus-present-')
        cls.directory = Path(cls.temporary.name)
        for name in ('vn_present_telemetry.c', 'vn_present_telemetry.h'):
            (cls.directory / name).write_text(added_file(name))
        (cls.directory / 'fixture.c').write_text(FIXTURE)
        compiler = os.environ.get('CC', 'clang')
        command = [compiler, '-std=c11', '-D_POSIX_C_SOURCE=200809L', '-D_DARWIN_C_SOURCE',
                   '-DLIMEN_PRESENT_TELEMETRY_TEST', '-pthread',
                   '-Wall', '-Wextra', '-Werror', '-O2', str(cls.directory / 'fixture.c')]
        subprocess.run(command + ['-DTELEMETRY_TEST_HOOKS', '-o', str(cls.directory / 'test')], check=True)
        if os.environ.get('LIMEN_TELEMETRY_MICROBENCH') == '1':
            # Separate translation units match Mesa's non-LTO production calls;
            # do not let the compiler specialize null/disabled calls to nothing.
            subprocess.run(command + ['-DBENCHMARK_PRODUCTION_LINK',
                str(cls.directory / 'vn_present_telemetry.c'),
                '-o', str(cls.directory / 'benchmark')], check=True)

    @classmethod
    def tearDownClass(cls):
        cls.temporary.cleanup()

    def run_producer(self, mode, *, benchmark=False, calls=None):
        with tempfile.TemporaryDirectory(dir=self.directory) as directory:
            env = dict(os.environ, LIMEN_VN_TELEMETRY_PREFIX=str(Path(directory) / IDENTITY))
            args = [str(self.directory / ('benchmark' if benchmark else 'test')), mode]
            if calls is not None:
                args.append(str(calls))
            result = subprocess.run(args, env=env, capture_output=True, text=True, check=True)
            snapshots = [json.loads(p.read_text()) for p in Path(directory).glob('*.present.json')]
            self.assertFalse(list(Path(directory).glob('*.tmp')))
            measurement = json.loads(result.stdout)
            if benchmark:
                # Instrumentation hooks are compiled out of the timed binary.
                for key in ('clock_reads', 'worker_creates', 'file_opens', 'published_before_destroy'):
                    measurement.pop(key)
            return measurement, snapshots

    def test_disabled_has_no_sampling_worker_or_files(self):
        result, snapshots = self.run_producer('disabled')
        self.assertEqual(result['clock_reads'], 0)
        self.assertEqual(result['worker_creates'], 0)
        self.assertEqual(result['file_opens'], 0)
        self.assertEqual(snapshots, [])

    def test_parallel_counters_and_teardown_publish(self):
        result, snapshots = self.run_producer('parallel')
        self.assertEqual(result['worker_creates'], 1)
        self.assertEqual(len(snapshots), 1)
        snapshot = snapshots[0]
        self.assertEqual(snapshot['session_id'], IDENTITY)
        self.assertEqual(snapshot['present_calls'], 40000)
        self.assertEqual(snapshot['present_successes'], 38000)
        self.assertEqual(snapshot['present_errors'], 2000)
        self.assertEqual(sum(snapshot['durations']['bins']), 40000)
        self.assertLessEqual(sum(snapshot['intervals']['bins']), 39999)
        self.assertGreater(sum(snapshot['intervals']['bins']), 0)
        self.assertTrue(snapshot['completed'])
        self.assertEqual(snapshot['producer'], 'venus-queue-present-call')
        self.assertEqual(snapshot['wsi']['swapchains_created'], 2)
        self.assertEqual(snapshot['wsi']['swapchains_replaced'], 1)
        self.assertEqual(snapshot['wsi']['swapchains_destroyed'], 2)
        self.assertEqual(snapshot['wsi']['last_created_present_mode'], 0)
        self.assertEqual(snapshot['wsi']['created_present_modes'], [1, 0, 1, 0, 0, 0, 0, 0])
        self.assertEqual(snapshot['wsi']['dynamic_present_modes'], [0, 1, 0, 0, 0, 0, 0, 0])
        self.assertLess(snapshot['first_present_ns'], snapshot['last_present_ns'])
        self.assertLessEqual(snapshot['last_present_ns'], snapshot['sample_monotonic_ns'])

    def test_sleeping_worker_provides_a_live_no_present_heartbeat(self):
        result, snapshots = self.run_producer('heartbeat')
        self.assertTrue(result['published_before_destroy'])
        self.assertGreaterEqual(snapshots[0]['sequence'], 2)
        self.assertEqual(snapshots[0]['present_calls'], 10000)

    @unittest.skipUnless(os.environ.get('LIMEN_TELEMETRY_MICROBENCH') == '1', 'optional microbenchmark')
    def test_microbenchmark_baseline_and_enabled(self):
        rounds = []
        # Enough enabled calls to overlap the two-second background flush on M5.
        calls = 50_000_000
        for _ in range(3):
            baseline, _ = self.run_producer('baseline', benchmark=True, calls=calls)
            enabled, snapshots = self.run_producer('enabled', benchmark=True, calls=calls)
            self.assertEqual(snapshots[0]['present_calls'], calls)
            rounds.append(dict(baseline=baseline, enabled=enabled,
                               snapshots_published=snapshots[0]['sequence']))
        result = dict(measurement='host CPU microbenchmark, not game overhead acceptance',
                      calls_per_round=calls, rounds=rounds)
        for kind in ('baseline', 'enabled'):
            result[kind + '_median_wall_ns_per_call'] = statistics.median(
                row[kind]['wall_ns'] / calls for row in rounds)
            result[kind + '_median_process_cpu_ns_per_call'] = statistics.median(
                row[kind]['process_cpu_ns'] / calls for row in rounds)
        output = os.environ.get('LIMEN_TELEMETRY_MICROBENCH_OUTPUT')
        if output:
            Path(output).write_text(json.dumps(result, indent=2) + '\n')
        print(json.dumps(result, sort_keys=True))


if __name__ == '__main__':
    unittest.main()
