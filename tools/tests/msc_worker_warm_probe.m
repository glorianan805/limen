/* CPU-only exercise of the production pool and readiness handshake. */
#include <assert.h>
#include <dlfcn.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <stdio.h>
#include <spawn.h>
#include <unistd.h>
#ifdef PROBE_LAUNCHER
int main(int argc, char **argv)
{
   assert(argc == 2);
   void *driver = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
   assert(driver);
   int (*run)(void) = dlsym(driver, "warm_probe");
   assert(run);
   return run();
}
#else
#import <Foundation/Foundation.h>
#include <stdatomic.h>
#define KK_MSC_CACHE_MAX_PAYLOAD (64u * 1024u * 1024u)
#include "kk_msc_worker_transport.h"
__attribute__((visibility("default"))) void kk_msc_compile_stage(void) {}
static atomic_uint spawns;
static int counted_spawn(pid_t *pid, const char *path,
   const posix_spawn_file_actions_t *actions, const posix_spawnattr_t *attrs,
   char *const argv[], char *const envp[])
{
   atomic_fetch_add(&spawns, 1);
   return posix_spawn(pid, path, actions, attrs, argv, envp);
}
#define posix_spawn counted_spawn
#include "msc_worker_spawn_prefix.h"
#undef posix_spawn

__attribute__((visibility("default"))) int kk_msc_worker_run(int input, int output)
{
   usleep(60000); /* Stand-in for loading, deliberately before readiness. */
   if (msc_worker_warm_enabled()) {
      uint32_t ready = getenv("PROBE_BAD_READY") ? 0 : MSC_WORKER_READY;
      if (!msc_worker_send(output, &ready, sizeof(ready), msc_worker_now() + 1000000000))
         return 2;
   }
   for (;;) {
      uint32_t bytes;
      void *request = msc_worker_receive(input, &bytes, 0);
      if (!request) return 0;
      assert(bytes == sizeof(uint32_t));
      if (*(uint32_t *)request == 99) usleep(400000);
      bool sent = msc_worker_send(output, request, bytes, 0);
      free(request);
      if (!sent) return 2;
   }
}

static void *second_device(void *unused)
{
   (void)unused;
   assert(msc_worker_pool_hold(true));
   assert(atomic_load(&spawns) == 0);
   assert(msc_worker_pool_hold(false));
   return NULL;
}

static atomic_uint reserved_entered, reserved_acquired;
static unsigned promoted;
static void *reserved_request(void *unused)
{
   (void)unused;
   msc_waiter_urgent = &promoted;
   atomic_store(&reserved_entered, 1);
   struct msc_worker *worker = msc_worker_get(msc_worker_now() + 2000000000);
   assert(worker);
   atomic_store(&reserved_acquired, 1);
   return worker;
}

__attribute__((visibility("default"))) int warm_probe(void)
{
   assert(!msc_worker_profile_enabled());
   bool warm = msc_worker_warm_enabled(), bad = getenv("PROBE_BAD_READY");
   bool reserve = getenv("PROBE_RESERVED");
   pthread_t other;
   if (warm && !bad) assert(!pthread_create(&other, NULL, second_device, NULL));
   bool ready = msc_worker_pool_hold(true);
   if (warm && !bad) assert(!pthread_join(other, NULL));
   unsigned before = atomic_load(&spawns);
   assert(ready && before == 0);
   if (bad) {
      assert(!msc_worker_get(msc_worker_now() + 2000000000));
      assert(atomic_load(&spawns) == 1 && msc_pool.live == 0 && msc_pool.idle_count == 0);
   } else {
      assert(ready);
      assert(before == 0);
      struct msc_worker *workers[4];
      unsigned background = 0;
      if (reserve) msc_waiter_urgent = &background;
      for (unsigned i = 0; i < (reserve ? 3u : 4u); ++i) {
         workers[i] = msc_worker_get(msc_worker_now() + 2000000000);
         assert(workers[i]);
      }
      msc_waiter_urgent = NULL;
      if (reserve) {
         pthread_t request;
         assert(!pthread_create(&request, NULL, reserved_request, NULL));
         while (!atomic_load(&reserved_entered)) usleep(1000);
         usleep(20000);
         assert(!atomic_load(&reserved_acquired));
         pthread_mutex_lock(&msc_pool.lock);
         assert(msc_pool.live == 3 && msc_pool.idle_count == 0);
         pthread_mutex_unlock(&msc_pool.lock);
         __atomic_store_n(&promoted, 1, __ATOMIC_RELEASE);
         msc_pool_priority_changed(NULL);
         void *result;
         assert(!pthread_join(request, &result));
         assert(atomic_load(&reserved_acquired));
         workers[3] = result;
      }
      for (unsigned i = 0; i < 4; ++i) {
         uint32_t request = 42, bytes = 0;
         int64_t deadline = msc_worker_now() + 2000000000;
         assert(msc_worker_send(workers[i]->input, &request, sizeof(request), deadline));
         uint32_t *reply = msc_worker_receive(workers[i]->output, &bytes, deadline);
         assert(reply && bytes == sizeof(*reply) && *reply == request);
         free(reply);
         msc_worker_put(workers[i], false);
      }
      assert(atomic_load(&spawns) == 4);
      if (getenv("PROBE_IDLE")) {
         struct msc_worker *busy = msc_worker_get(msc_worker_now() + 2000000000);
         uint32_t request = 99, bytes = 0;
         assert(msc_worker_send(busy->input, &request, sizeof(request), 0));
         usleep(250000); /* Longer than the CPU fixture's 100 ms idle limit. */
         pthread_mutex_lock(&msc_pool.lock);
         assert(msc_pool.live == 1 && msc_pool.idle_count == 0);
         pthread_mutex_unlock(&msc_pool.lock);
         uint32_t *reply = msc_worker_receive(busy->output, &bytes,
                                             msc_worker_now() + 2000000000);
         assert(reply && bytes == sizeof(*reply) && *reply == request);
         free(reply);
         struct msc_worker *fresh = msc_worker_get(msc_worker_now() + 2000000000);
         assert(fresh && atomic_load(&spawns) == 5);
         request = 42;
         assert(msc_worker_send(fresh->input, &request, sizeof(request), 0));
         reply = msc_worker_receive(fresh->output, &bytes, msc_worker_now() + 2000000000);
         assert(reply && bytes == sizeof(*reply) && *reply == request);
         free(reply);
         msc_worker_put(busy, false);
         msc_worker_put(fresh, false);
         usleep(250000);
         pthread_mutex_lock(&msc_pool.lock);
         assert(msc_pool.live == 0 && msc_pool.idle_count == 0);
         pthread_mutex_unlock(&msc_pool.lock);
      }
   }
   msc_worker_pool_hold(false);
   assert(msc_pool.live == 0 && msc_pool.idle_count == 0);
   assert(msc_worker_pool_hold(true));
   assert(msc_pool.live == 0 && msc_pool.idle_count == 0);
   assert(msc_worker_pool_hold(false));
   printf("warm=%d bad=%d reserved=%d spawns_before_requests=%u spawns_total=%u passed=1\n",
          warm, bad, reserve, before, atomic_load(&spawns));
   return 0;
}
#endif
