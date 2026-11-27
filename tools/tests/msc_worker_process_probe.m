/* CPU-only probe for the production TLS worker/spawn path and native helper.
 * No Vulkan device, Metal device, converter, shader or game is used.
 */
#include <dlfcn.h>
#include <pthread.h>
#include <pthread/qos.h>
#include <pthread/spawn.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#ifdef PROBE_LAUNCHER
int main(int argc, char **argv)
{
   if (argc != 4) return 2;
   void *driver = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
   if (!driver) { fprintf(stderr, "%s\n", dlerror()); return 2; }
   int (*probe)(unsigned, bool) = dlsym(driver, "msc_worker_process_probe");
   if (!probe) return 2;
   return probe((unsigned)strtoul(argv[2], NULL, 10), atoi(argv[3]) != 0);
}
#else
#import <Foundation/Foundation.h>
#include <libproc.h>
#include <sys/proc_info.h>
#include <stdatomic.h>
#define KK_MSC_CACHE_MAX_PAYLOAD (64u * 1024u * 1024u)
#include "kk_msc_worker_transport.h"

/* dladdr in the unedited production prefix locates this diagnostic dylib. */
__attribute__((visibility("default"))) void kk_msc_compile_stage(void) {}

static _Atomic unsigned spawn_calls;
static int probe_spawn(pid_t *pid, const char *path,
                       const posix_spawn_file_actions_t *actions,
                       const posix_spawnattr_t *attrs, char *const argv[],
                       char *const envp[])
{
   atomic_fetch_add(&spawn_calls, 1);
   return posix_spawn(pid, path, actions, attrs, argv, envp);
}
#ifdef PROBE_QOS_ERROR
static int probe_set_qos(posix_spawnattr_t *attrs, qos_class_t qos)
{
   (void)attrs;
   (void)qos;
   return PROBE_QOS_ERROR;
}
#define posix_spawnattr_set_qos_class_np probe_set_qos
#endif
#define posix_spawn probe_spawn
#include "msc_worker_spawn_prefix.h"
#undef posix_spawn
#ifdef PROBE_QOS_ERROR
#undef posix_spawnattr_set_qos_class_np
#endif

static qos_class_t constructor_qos;
__attribute__((constructor)) static void record_constructor_qos(void)
{
   constructor_qos = qos_class_self();
}
static void *read_thread_qos(void *result)
{
   *(qos_class_t *)result = qos_class_self();
   return NULL;
}

struct reply {
   uint32_t magic, sequence;
   pid_t pid;
   qos_class_t constructor_qos, main_qos, inherited_thread_qos;
};

__attribute__((visibility("default"))) int
kk_msc_worker_run(int input, int output)
{
   qos_class_t child_qos = QOS_CLASS_UNSPECIFIED;
   pthread_t child;
   if (pthread_create(&child, NULL, read_thread_qos, &child_qos) ||
       pthread_join(child, NULL)) return 2;
   unsigned sequence = 0;
   for (;;) {
      uint32_t bytes;
      void *request = msc_worker_receive(input, &bytes, 0);
      if (!request) return 0;
      bool valid = bytes == sizeof(uint32_t) && *(uint32_t *)request == 0x4d534350;
      free(request);
      if (!valid) return 2;
      struct reply reply = {
         .magic = 0x4d534352, .sequence = ++sequence, .pid = getpid(),
         .constructor_qos = constructor_qos,
         .main_qos = qos_class_self(),
         .inherited_thread_qos = child_qos,
      };
      if (!msc_worker_send(output, &reply, sizeof(reply), 0)) return 2;
   }
}

struct group {
   pthread_mutex_t mutex;
   pthread_cond_t condition;
   unsigned count, arrived;
   bool release, expect_unavailable;
};
struct caller {
   struct group *group;
   unsigned checks, errors;
   pid_t pid;
   qos_class_t before, after;
   struct reply replies[2];
};

#define CHECK(c, expression) do { \
   (c)->checks++; \
   if (!(expression)) { \
      (c)->errors++; \
      fprintf(stderr, "probe check failed line=%d: %s\n", __LINE__, #expression); \
   } \
} while (0)

static void *run_caller(void *opaque)
{
   struct caller *c = opaque;
   @autoreleasepool {
      CHECK(c, pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) == 0);
      c->before = qos_class_self();
      CHECK(c, c->before == QOS_CLASS_USER_INTERACTIVE);
#ifndef PROBE_BASELINE
      const char *setting = getenv("LIMEN_KK_MSC_WORKER_PROFILE");
      CHECK(c, msc_worker_profile_enabled() == (setting && !strcmp(setting, "1")));
#endif
      for (unsigned i = 0; i < 2; i++) {
         struct msc_worker *worker = msc_worker_get();
         if (c->group->expect_unavailable) {
            CHECK(c, worker == NULL);
            continue;
         }
         CHECK(c, worker != NULL);
         if (!worker) continue;
         CHECK(c, i == 0 || worker->pid == c->pid);
         c->pid = worker->pid;
         uint32_t request = 0x4d534350, bytes = 0;
         int64_t deadline = msc_worker_now() + 5000000000;
         bool sent = msc_worker_send(worker->input, &request, sizeof(request), deadline);
         CHECK(c, sent);
         void *response = sent ? msc_worker_receive(worker->output, &bytes, deadline) : NULL;
         CHECK(c, response && bytes == sizeof(struct reply));
         if (response && bytes == sizeof(struct reply)) {
            c->replies[i] = *(struct reply *)response;
            CHECK(c, c->replies[i].magic == 0x4d534352);
            CHECK(c, c->replies[i].sequence == i + 1);
            CHECK(c, c->replies[i].pid == c->pid);
            CHECK(c, c->replies[i].constructor_qos == QOS_CLASS_UTILITY);
            CHECK(c, c->replies[i].main_qos == QOS_CLASS_UTILITY);
            /* A default pthread reports DEFAULT; the process policy governs its
             * interpretation. This getter does not expose the effective clamp. */
            CHECK(c, c->replies[i].inherited_thread_qos == QOS_CLASS_DEFAULT);
         }
         free(response);
      }
      c->after = qos_class_self();
      CHECK(c, c->after == c->before);
      pthread_mutex_lock(&c->group->mutex);
      c->group->arrived++;
      pthread_cond_broadcast(&c->group->condition);
      while (!c->group->release)
         pthread_cond_wait(&c->group->condition, &c->group->mutex);
      pthread_mutex_unlock(&c->group->mutex);
   }
   /* The production pthread-key destructor retires this caller's worker. */
   return NULL;
}

static int open_fd_count(void)
{
   int capacity = proc_pidinfo(getpid(), PROC_PIDLISTFDS, 0, NULL, 0);
   if (capacity <= 0) return -1;
   capacity += 32 * sizeof(struct proc_fdinfo);
   void *entries = malloc(capacity);
   if (!entries) return -1;
   int bytes = proc_pidinfo(getpid(), PROC_PIDLISTFDS, 0, entries, capacity);
   free(entries);
   return bytes < 0 ? -1 : bytes / (int)sizeof(struct proc_fdinfo);
}

__attribute__((visibility("default"))) int
msc_worker_process_probe(unsigned count, bool expect_unavailable)
{
   if (!count || count > 16) return 2;
   @autoreleasepool {
      /* Initialize Foundation path handling before leak-count baselines. */
      (void)[[@"/tmp/msc-probe" stringByResolvingSymlinksInPath]
         stringByAppendingPathComponent:@"warmup"];
      struct group group = {
         .mutex = PTHREAD_MUTEX_INITIALIZER,
         .condition = PTHREAD_COND_INITIALIZER,
         .count = count, .expect_unavailable = expect_unavailable,
      };
      struct caller callers[16] = {0};
      pthread_t threads[16];
      unsigned errors = 0, checks = 0;
      int before_fds = open_fd_count();
      for (unsigned i = 0; i < count; i++) {
         callers[i].group = &group;
         if (pthread_create(&threads[i], NULL, run_caller, &callers[i])) return 2;
      }
      pthread_mutex_lock(&group.mutex);
      while (group.arrived != group.count)
         pthread_cond_wait(&group.condition, &group.mutex);
      for (unsigned i = 0; i < count; i++) {
         if (expect_unavailable) continue;
         CHECK(&callers[i], callers[i].pid > 0 && kill(callers[i].pid, 0) == 0);
         for (unsigned j = 0; j < i; j++)
            CHECK(&callers[i], callers[i].pid != callers[j].pid);
      }
      group.release = true;
      pthread_cond_broadcast(&group.condition);
      pthread_mutex_unlock(&group.mutex);
      for (unsigned i = 0; i < count; i++) {
         if (pthread_join(threads[i], NULL)) return 2;
         if (callers[i].pid > 0) {
            int status;
            errno = 0;
            CHECK(&callers[i], waitpid(callers[i].pid, &status, WNOHANG) < 0 && errno == ECHILD);
            errno = 0;
            CHECK(&callers[i], kill(callers[i].pid, 0) < 0 && errno == ESRCH);
         }
         checks += callers[i].checks;
         errors += callers[i].errors;
      }
      int after_fds = open_fd_count();
      checks += 2;
      if (before_fds < 0 || after_fds != before_fds) errors++;
      if (atomic_load(&spawn_calls) != (expect_unavailable ? 0 : count)) errors++;
      printf("{\"checks\":%u,\"errors\":%u,\"callers\":%u,\"spawn_calls\":%u,"
             "\"expect_unavailable\":%s,\"fds_before\":%d,\"fds_after\":%d,"
             "\"requested_utility\":%u,\"callers_observed\":[",
             checks, errors, count, atomic_load(&spawn_calls),
             expect_unavailable ? "true" : "false", before_fds, after_fds,
             (unsigned)QOS_CLASS_UTILITY);
      for (unsigned i = 0; i < count; i++) {
         printf("%s{\"pid\":%d,\"caller_qos_before\":%u,\"caller_qos_after\":%u,"
                "\"constructor_qos\":%u,\"helper_main_qos\":%u,"
                "\"helper_default_thread_qos\":%u,\"requests\":%u}",
                i ? "," : "", callers[i].pid, (unsigned)callers[i].before,
                (unsigned)callers[i].after, (unsigned)callers[i].replies[0].constructor_qos,
                (unsigned)callers[i].replies[0].main_qos,
                (unsigned)callers[i].replies[0].inherited_thread_qos,
                callers[i].replies[1].sequence);
      }
      puts("]}");
      pthread_cond_destroy(&group.condition);
      pthread_mutex_destroy(&group.mutex);
      return errors ? 1 : 0;
   }
}
#endif
