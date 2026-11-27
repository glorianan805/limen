"""Exact Neptune 0012 producer tests: native CPU only, no VM/X server/game.

TMPDIR must point at a task disposable when invoked from the workspace.
Set LIMEN_TELEMETRY_MICROBENCH=1 for production-linked timing measurements.
Set LIMEN_NEPTUNE_TEST_SOURCE to an already-patched Mesa source tree for the
additional Linux WSI lifetime integration test.
"""
import json
import os
from pathlib import Path
import statistics
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
PATCH = ROOT / 'patches/neptune/0012-off-thread-present-telemetry.patch'
IDENTITY = '0123456789abcdef0123456789abcdef'
FIXTURE = r'''
#include <assert.h>
#include <errno.h>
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

static _Thread_local bool present_caller;
static atomic_uint clock_calls, worker_creates, file_opens, allocations;
static bool fail_thread;
#ifdef TELEMETRY_TEST_HOOKS
static int tracked_clock(clockid_t clock, struct timespec *value) {
   atomic_fetch_add(&clock_calls, 1);
   return clock_gettime(clock, value);
}
static int tracked_create(pthread_t *thread, const pthread_attr_t *attrs,
                          void *(*entry)(void *), void *arg) {
   atomic_fetch_add(&worker_creates, 1);
   return fail_thread ? EAGAIN : pthread_create(thread, attrs, entry, arg);
}
static int tracked_open(const char *path, int flags, mode_t mode) {
   assert(!present_caller);
   atomic_fetch_add(&file_opens, 1);
   return open(path, flags, mode);
}
static void *tracked_calloc(size_t count, size_t size) {
   atomic_fetch_add(&allocations, 1);
   return calloc(count, size);
}
#define clock_gettime tracked_clock
#define pthread_create tracked_create
#define open tracked_open
#define calloc tracked_calloc
#endif
#ifdef BENCHMARK_PRODUCTION_LINK
#include "npt_present_telemetry.h"
#else
#include "npt_present_telemetry.c"
#endif
#ifdef TELEMETRY_TEST_HOOKS
#undef clock_gettime
#undef pthread_create
#undef open
#undef calloc
#endif

static uint64_t now_ns(clockid_t clock) {
   struct timespec now;
   assert(!clock_gettime(clock, &now));
   return (uint64_t)now.tv_sec * 1000000000u + now.tv_nsec;
}
static void *present_many(void *ptr) {
   present_caller = true;
   struct npt_present_telemetry *stats = ptr;
   for (unsigned i = 0; i < 10000; i++) {
      const uint64_t begin = npt_present_telemetry_begin(stats);
      npt_present_telemetry_end(stats, begin, i % 20 != 0);
   }
   return NULL;
}
int main(int argc, char **argv) {
   assert(argc >= 2);
   present_caller = true;
   const bool disabled = !strcmp(argv[1], "disabled") || !strcmp(argv[1], "baseline");
   const bool invalid = !strcmp(argv[1], "invalid");
   fail_thread = !strcmp(argv[1], "thread-failure");
   if (disabled) unsetenv("LIMEN_NPT_TELEMETRY_PREFIX");
   struct npt_present_telemetry *stats = npt_present_telemetry_create();
   assert(disabled || invalid || fail_thread ? stats == NULL : stats != NULL);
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
         const uint64_t begin = npt_present_telemetry_begin(stats);
         npt_present_telemetry_end(stats, begin, true);
      }
      elapsed = now_ns(CLOCK_MONOTONIC) - elapsed;
      cpu = now_ns(CLOCK_PROCESS_CPUTIME_ID) - cpu;
   }
   npt_present_telemetry_destroy(stats);
   if (!strcmp(argv[1], "limit")) {
      for (unsigned i = 1; i < 20; i++) {
         stats = npt_present_telemetry_create();
         assert(i < 16 ? stats != NULL : stats == NULL);
         npt_present_telemetry_destroy(stats);
      }
      assert(atomic_load(&worker_creates) == 16);
   }
   if (disabled || invalid) {
      assert(!atomic_load(&clock_calls));
      assert(!atomic_load(&worker_creates));
      assert(!atomic_load(&file_opens));
      assert(!atomic_load(&allocations));
   }
   const unsigned writes = atomic_load(&file_opens);
   const struct timespec joined_wait = { .tv_nsec = 100000000 };
   nanosleep(&joined_wait, NULL);
   assert(writes == atomic_load(&file_opens));
   printf("{\"calls\":%" PRIu64 ",\"wall_ns\":%" PRIu64 ",\"process_cpu_ns\":%" PRIu64
          ",\"clock_reads\":%u,\"worker_creates\":%u,\"file_opens\":%u,"
          "\"allocations\":%u,\"published_before_destroy\":%s}\n",
          calls, elapsed, cpu, atomic_load(&clock_calls), atomic_load(&worker_creates),
          atomic_load(&file_opens), atomic_load(&allocations), before_destroy ? "true" : "false");
   return 0;
}
'''

# Link the real WSI implementation with XCB/libdrm but never connect to X or GPU.
# A caller holds a normal acquired reference while Destroy detaches. It can
# continue updating its collector; destruction must wait and join publication
# before freeing the object. Calls with absent X connections use real error/out
# paths and preserve the fence ownership/result fields.
WSI_FIXTURE = r'''
#include <assert.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <time.h>
#include "npt_unix_wsi.c"
static atomic_bool destroyed, entered;
static uint64_t target_id;
static void *destroy_session(void *unused) {
   (void)unused;
   struct npt_unix_wsi_destroy_params p = { .session_id = target_id };
   atomic_store(&entered, true);
   assert(npt_do_wsi_destroy(&p) == STATUS_SUCCESS);
   assert(p.result == 0);
   atomic_store(&destroyed, true);
   return NULL;
}
static void *dispatch(void *data) {
   const uint64_t id = *(uint64_t *)data;
   for (unsigned i = 0; i < 10000; i++) {
      struct npt_unix_wsi_present_params p = {
         .session_id = id, .image_index = 0, .wait_fence_fd = -1
      };
      assert(npt_do_wsi_present(&p) == STATUS_SUCCESS);
      assert(p.result == -1 && p.wait_fence_consumed == 0);
   }
   return NULL;
}
int main(void) {
   target_id = 42;
   struct npt_wsi_session *session = calloc(1, sizeof(*session));
   assert(session);
   session->id = target_id;
   for (unsigned i = 0; i < NPT_WSI_MAX_IMAGES; i++) session->images[i].fd = -1;
#ifdef NPT_HAVE_XCB_DRI3_SYNCOBJ
   session->drm_fd = -1;
#endif
   session->telemetry = npt_present_telemetry_create();
   assert(session->telemetry);
   assert(npt_wsi_publish(session));
   pthread_t callers[4];
   for (unsigned i = 0; i < 4; i++) assert(!pthread_create(&callers[i], NULL, dispatch, &target_id));
   for (unsigned i = 0; i < 4; i++) assert(!pthread_join(callers[i], NULL));
   struct npt_wsi_session *held = npt_wsi_acquire(target_id);
   assert(held == session);
   pthread_t destroyer;
   assert(!pthread_create(&destroyer, NULL, destroy_session, NULL));
   const struct timespec wait = { .tv_nsec = 1000000 };
   for (unsigned i = 0; i < 1000 && !atomic_load(&entered); i++) nanosleep(&wait, NULL);
   assert(atomic_load(&entered));
   bool detached = false;
   for (unsigned i = 0; i < 1000; i++) {
      struct npt_wsi_session *again = npt_wsi_acquire(target_id);
      if (!again) { detached = true; break; }
      npt_wsi_release(again);
      nanosleep(&wait, NULL);
   }
   assert(detached && !atomic_load(&destroyed));
   uint64_t begin = npt_present_telemetry_begin(held->telemetry);
   npt_present_telemetry_end(held->telemetry, begin, true);
   assert(!atomic_load(&destroyed));
   npt_wsi_release(held);
   assert(!pthread_join(destroyer, NULL));
   assert(atomic_load(&destroyed));
   struct npt_unix_wsi_destroy_params p = { .session_id = target_id };
   assert(npt_do_wsi_destroy(&p) == STATUS_SUCCESS && p.result == 0);
   struct npt_unix_wsi_present_params absent = { .session_id = target_id, .wait_fence_fd = -1 };
   assert(npt_do_wsi_present(&absent) == STATUS_SUCCESS);
   assert(absent.result == -1 && absent.wait_fence_consumed == 0);
   puts("{\"lifetime_users\":true,\"idempotent_destroy\":true}");
   return 0;
}
'''


def added_file(name):
    wanted = 'b/src/virtio/neptune/nptunix/' + name
    selected = False
    result = []
    for line in PATCH.read_text().splitlines(keepends=True):
        if line.startswith('diff --git '):
            selected = line.rstrip().endswith(' ' + wanted)
        elif selected and line.startswith('+') and not line.startswith('+++'):
            result.append(line[1:])
    if not result:
        raise AssertionError('new source missing from Neptune patch: ' + name)
    return ''.join(result)


class NeptunePresentTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temporary = tempfile.TemporaryDirectory(prefix='neptune-present-')
        cls.directory = Path(cls.temporary.name)
        for name in ('npt_present_telemetry.c', 'npt_present_telemetry.h'):
            (cls.directory / name).write_text(added_file(name))
        (cls.directory / 'fixture.c').write_text(FIXTURE)
        compiler = os.environ.get('CC', 'clang')
        command = [compiler, '-std=c11', '-D_POSIX_C_SOURCE=200809L', '-D_DARWIN_C_SOURCE',
                   '-DLIMEN_PRESENT_TELEMETRY_TEST', '-pthread',
                   '-Wall', '-Wextra', '-Werror', '-O2', str(cls.directory / 'fixture.c')]
        subprocess.run(command + ['-DTELEMETRY_TEST_HOOKS', '-o', str(cls.directory / 'test')], check=True)
        if os.environ.get('LIMEN_TELEMETRY_MICROBENCH') == '1':
            subprocess.run(command + ['-DBENCHMARK_PRODUCTION_LINK',
                str(cls.directory / 'npt_present_telemetry.c'),
                '-o', str(cls.directory / 'benchmark')], check=True)

    @classmethod
    def tearDownClass(cls):
        cls.temporary.cleanup()

    def run_producer(self, mode, *, benchmark=False, calls=None, prefix=None):
        with tempfile.TemporaryDirectory(dir=self.directory) as directory:
            env = dict(os.environ,
                LIMEN_NPT_TELEMETRY_PREFIX=prefix or str(Path(directory) / IDENTITY),
                LIMEN_VN_TELEMETRY_PREFIX=str(Path(directory) / IDENTITY))
            args = [str(self.directory / ('benchmark' if benchmark else 'test')), mode]
            if calls is not None:
                args.append(str(calls))
            result = subprocess.run(args, env=env, capture_output=True, text=True, check=True, timeout=30)
            files = list(Path(directory).glob('*.present.json'))
            snapshots = [json.loads(p.read_text()) for p in files]
            for path in files:
                self.assertIn('.npt.', path.name)
                self.assertEqual(path.stat().st_mode & 0o777, 0o600)
            self.assertFalse(list(Path(directory).glob('*.tmp')))
            measurement = json.loads(result.stdout)
            if benchmark:
                for key in ('clock_reads', 'worker_creates', 'file_opens', 'allocations', 'published_before_destroy'):
                    measurement.pop(key)
            return measurement, snapshots

    def test_disabled_and_invalid_paths_do_no_work(self):
        for mode, prefix in [('disabled', None), ('invalid', 'relative/' + IDENTITY),
                             ('invalid', '/tmp/not-a-session'), ('invalid', '/' + 'f' * 5000)]:
            with self.subTest(mode=mode, prefix=prefix):
                result, snapshots = self.run_producer(mode, prefix=prefix)
                self.assertEqual([result[k] for k in ('clock_reads', 'worker_creates', 'file_opens', 'allocations')],
                                 [0, 0, 0, 0])
                self.assertEqual(snapshots, [])

    def test_parallel_counts_teardown_and_private_named_output(self):
        result, snapshots = self.run_producer('parallel')
        self.assertEqual(result['worker_creates'], 1)
        self.assertEqual(result['allocations'], 1)
        self.assertEqual(len(snapshots), 1)
        snapshot = snapshots[0]
        self.assertEqual(snapshot['session_id'], IDENTITY)
        self.assertEqual(snapshot['producer'], 'neptune-wsi-present-call')
        self.assertEqual(snapshot['app_name'], '')
        self.assertNotIn('wsi', snapshot)
        self.assertEqual(snapshot['present_calls'], 40000)
        self.assertEqual(snapshot['present_successes'], 38000)
        self.assertEqual(snapshot['present_errors'], 2000)
        self.assertEqual(sum(snapshot['durations']['bins']), 40000)
        self.assertGreater(sum(snapshot['intervals']['bins']), 0)
        self.assertLessEqual(sum(snapshot['intervals']['bins']), 39999)
        self.assertLess(snapshot['first_present_ns'], snapshot['last_present_ns'])
        self.assertLessEqual(snapshot['last_present_ns'], snapshot['sample_monotonic_ns'])
        self.assertTrue(snapshot['completed'])

    def test_sleeping_worker_heartbeats_without_more_calls(self):
        result, snapshots = self.run_producer('heartbeat')
        self.assertTrue(result['published_before_destroy'])
        self.assertEqual(result['file_opens'], 2)
        self.assertEqual(snapshots[0]['sequence'], 2)
        self.assertEqual(snapshots[0]['present_calls'], 10000)
        self.assertLessEqual(result['clock_reads'], 20008)

    def test_worker_failure_and_session_limit_are_bounded(self):
        result, snapshots = self.run_producer('thread-failure')
        self.assertEqual(result['worker_creates'], 1)
        self.assertEqual(result['clock_reads'], 0)
        self.assertEqual(result['file_opens'], 0)
        self.assertEqual(snapshots, [])
        result, snapshots = self.run_producer('limit')
        self.assertEqual(result['worker_creates'], 16)
        self.assertEqual(len(snapshots), 16)
        self.assertTrue(all(s['completed'] for s in snapshots))

    def test_failed_publication_does_not_change_call_execution(self):
        with tempfile.TemporaryDirectory(dir=self.directory) as directory:
            result, snapshots = self.run_producer('enabled',
                prefix=str(Path(directory) / 'missing-parent' / IDENTITY))
            self.assertEqual(result['calls'], 10000)
            self.assertEqual(result['file_opens'], 1)
            self.assertEqual(snapshots, [])

    @unittest.skipUnless(os.environ.get('LIMEN_NEPTUNE_TEST_SOURCE'), 'requires native Linux XCB/libdrm source build')
    def test_wsi_dispatch_and_detach_wait_for_existing_users(self):
        source = Path(os.environ['LIMEN_NEPTUNE_TEST_SOURCE'])
        unix = source / 'src/virtio/neptune/nptunix'
        fixture = self.directory / 'wsi_fixture.c'
        fixture.write_text(WSI_FIXTURE)
        binary = self.directory / 'wsi_test'
        flags = subprocess.check_output(
            ['pkg-config', '--cflags', '--libs', 'xcb', 'xcb-dri3', 'xcb-present', 'libdrm'],
            text=True).split()
        # Compile both ordinary DRI3 and explicit-sync branches when available.
        modern = subprocess.run(['pkg-config', '--atleast-version=1.16', 'xcb-dri3']).returncode == 0
        for explicit in ([False, True] if modern else [False]):
            command = [os.environ.get('CC', 'cc'), '-std=c11', '-D_GNU_SOURCE=',
                '-pthread', '-Wall', '-Wextra', '-Werror', '-Wno-missing-field-initializers', '-O2',
                '-I' + str(unix), '-I' + str(source / 'include')]
            if explicit:
                command += ['-DNPT_HAVE_XCB_DRI3_SYNCOBJ']
            command += [str(fixture), str(unix / 'npt_present_telemetry.c')] + flags + ['-o', str(binary)]
            subprocess.run(command, check=True)
            with tempfile.TemporaryDirectory(dir=self.directory) as directory:
                env = dict(os.environ, LIMEN_NPT_TELEMETRY_PREFIX=str(Path(directory) / IDENTITY))
                result = subprocess.run([str(binary)], env=env, text=True, capture_output=True, check=True, timeout=10)
                self.assertTrue(json.loads(result.stdout)['lifetime_users'])
                snapshots = [json.loads(p.read_text()) for p in Path(directory).glob('*.present.json')]
                self.assertEqual(len(snapshots), 1)
                self.assertEqual(snapshots[0]['present_calls'], 40001)
                self.assertEqual(snapshots[0]['present_errors'], 40000)
                self.assertEqual(snapshots[0]['present_successes'], 1)
                self.assertTrue(snapshots[0]['completed'])

    @unittest.skipUnless(os.environ.get('LIMEN_TELEMETRY_MICROBENCH') == '1', 'optional microbenchmark')
    def test_microbenchmark_baseline_and_enabled(self):
        calls = 50_000_000
        rounds = []
        for _ in range(3):
            baseline, _ = self.run_producer('baseline', benchmark=True, calls=calls)
            enabled, snapshots = self.run_producer('enabled', benchmark=True, calls=calls)
            self.assertEqual(snapshots[0]['present_calls'], calls)
            rounds.append(dict(baseline=baseline, enabled=enabled, snapshots_published=snapshots[0]['sequence']))
        result = dict(measurement='host CPU microbenchmark, not game overhead acceptance',
                      producer='neptune-wsi-present-call', calls_per_round=calls, rounds=rounds)
        for kind in ('baseline', 'enabled'):
            result[kind + '_median_wall_ns_per_call'] = statistics.median(row[kind]['wall_ns'] / calls for row in rounds)
            result[kind + '_median_process_cpu_ns_per_call'] = statistics.median(row[kind]['process_cpu_ns'] / calls for row in rounds)
        output = os.environ.get('LIMEN_TELEMETRY_MICROBENCH_OUTPUT')
        if output:
            Path(output).write_text(json.dumps(result, indent=2) + '\n')
        print(json.dumps(result, sort_keys=True))


if __name__ == '__main__':
    unittest.main()
