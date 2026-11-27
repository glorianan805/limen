#include <dlfcn.h>
#include <fcntl.h>
#include <limits.h>
#include <pthread.h>
#include <pthread/qos.h>
#include <stdbool.h>
#include <stdint.h>
#include <time.h>
#include <stdio.h>
#include <stdlib.h>
#include <signal.h>
#include <string.h>
#include <unistd.h>

static int64_t profile_now(void)
{
   struct timespec ts;
   if (clock_gettime(CLOCK_MONOTONIC, &ts)) return 0;
   return (int64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}

int main(int argc, char **argv)
{
   if (argc != 2 || argv[1][0] != '/') return 2;
   const char *qos = getenv("LIMEN_KK_COMPILE_QOS");
   if (qos && !strcmp(qos, "1") &&
       pthread_set_qos_class_self_np(QOS_CLASS_BACKGROUND, 0)) return 2;
   const char *profile_value = getenv("LIMEN_KK_MSC_WORKER_PROFILE");
   bool profile = profile_value && !strcmp(profile_value, "1");
   int64_t started = profile ? profile_now() : 0;
   const char *logs = getenv("LIMEN_KK_MSC_WORKER_TEST_LOG_DIR");
   if (logs) {
      if (logs[0] != '/' || !strstr(logs, "/limen-diagnostics/")) return 2;
      char path[PATH_MAX];
      int length = snprintf(path, sizeof(path), "%s/worker-%d.stderr", logs, getpid());
      if (length < 0 || (size_t)length >= sizeof(path)) return 2;
      int fd = open(path, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
      if (fd < 0) return 2;
      if (dup2(fd, STDERR_FILENO) < 0) { close(fd); return 2; }
      if (fd != STDERR_FILENO) close(fd);
   }
   const char *stall = getenv("LIMEN_KK_MSC_WORKER_TEST_STARTUP_TIMEOUT");
   if (stall && !strcmp(stall, "1")) {
      signal(SIGTERM, SIG_IGN);
      for (;;) pause();
   }
   int64_t loading = profile ? profile_now() : 0;
   void *driver = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
   int64_t loaded = profile ? profile_now() : 0;
   if (!driver) {
      fprintf(stderr, "MSC worker driver load failed: %s\n", dlerror());
      return 2;
   }
   int (*run)(int, int) = dlsym(driver, "kk_msc_worker_run");
   if (!run) return 2;
   if (profile) {
      int64_t ready = profile_now();
      fprintf(stderr, "LIMEN_KK_MSC_WORKER_PROFILE phase=startup pid=%d "
              "requested_qos=%u before_load_ns=%lld driver_load_ns=%lld "
              "entry_lookup_ns=%lld helper_ns=%lld\n", getpid(),
              (unsigned)qos_class_self(),
              (long long)(loading - started), (long long)(loaded - loading),
              (long long)(ready - loaded), (long long)(ready - started));
   }
   return run(3, 4);
}
