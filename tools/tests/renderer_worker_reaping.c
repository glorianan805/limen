/*
 * CPU-only regression against the prepared renderer's actual worker source.
 * No renderer, Vulkan device, VM, or external process is created.
 * Assisted-by: LLM
 */
#include <errno.h>
#include <poll.h>
#include <signal.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/event.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef LIMEN_RENDER_WORKER_SOURCE
#error "the runner must select the actual prepared render_worker.c"
#endif

static int controlled_waitid(idtype_t type, id_t id, siginfo_t *info, int options);
#define waitid controlled_waitid
#include LIMEN_RENDER_WORKER_SOURCE
#undef waitid

#ifdef ENABLE_RENDER_SERVER_WORKER_THREAD
#error "this regression requires the process worker build"
#endif

struct owned_child {
   pid_t pid;
   int command;
   int response;
   bool reaped;
};

static struct owned_child children[8];
static size_t child_count;
static siginfo_t queued_events[3];
static size_t queued_count;
static size_t queued_index;
static unsigned wait_calls;
static unsigned kernel_stop_events;
static bool excessive_wait_calls;

static bool
is_exit(int code)
{
   return code == CLD_EXITED || code == CLD_KILLED || code == CLD_DUMPED;
}

static int
controlled_waitid(idtype_t type, id_t id, siginfo_t *info, int options)
{
   /* Bound accidental looping, including a fix that retries the same event. */
   if (++wait_calls > 64) {
      excessive_wait_calls = true;
      errno = ELOOP;
      return -1;
   }

   if (queued_index < queued_count) {
      *info = queued_events[queued_index++];
      printf("ordered-event pid=%d code=%d status=%d\n",
             info->si_pid, info->si_code, info->si_status);
      return 0;
   }

   int result = waitid(type, id, info, options);
   if (!result && info->si_pid) {
      if (info->si_code == CLD_STOPPED)
         kernel_stop_events++;
      printf("kernel-event pid=%d code=%d status=%d options=%#x\n",
             info->si_pid, info->si_code, info->si_status, options);
      if (is_exit(info->si_code) && !(options & WNOWAIT)) {
         for (size_t i = 0; i < child_count; i++)
            if (children[i].pid == info->si_pid)
               children[i].reaped = true;
      }
   }
   return result;
}

void
render_log(const char *fmt, ...)
{
   va_list args;
   va_start(args, fmt);
   fputs("renderer: ", stderr);
   vfprintf(stderr, fmt, args);
   fputc('\n', stderr);
   va_end(args);
}

static struct render_worker *
find_worker(struct render_worker_jail *jail, pid_t pid)
{
   list_for_each_entry (struct render_worker, worker, &jail->workers, head)
      if (worker->pid == pid)
         return worker;
   return NULL;
}

static struct owned_child *
new_child(struct render_worker_jail *jail)
{
   int command[2], response[2];
   if (child_count == sizeof(children) / sizeof(children[0]) || pipe(command))
      return NULL;
   if (pipe(response)) {
      close(command[0]);
      close(command[1]);
      return NULL;
   }

   pid_t pid = fork();
   if (!pid) {
      close(command[1]);
      close(response[0]);
      for (size_t i = 0; i < child_count; i++) {
         close(children[i].command);
         close(children[i].response);
      }
      char value;
      while (read(command[0], &value, 1) == 1) {
         if (value == 'x')
            _exit(23);
         if (write(response[1], &value, 1) != 1)
            _exit(24);
      }
      _exit(0);
   }
   close(command[0]);
   close(response[1]);
   if (pid < 0) {
      close(command[1]);
      close(response[0]);
      return NULL;
   }

   struct owned_child *child = &children[child_count++];
   *child = (struct owned_child){pid, command[1], response[0], false};
   struct render_worker *worker = calloc(1, sizeof(*worker));
   if (!worker)
      return NULL; /* cleanup owns the child even if allocation failed */
   worker->pid = pid;
   render_worker_jail_add_worker(jail, worker);
   return child;
}

static bool
ping_child(struct render_worker_jail *jail, struct owned_child *child)
{
   struct render_worker *worker = find_worker(jail, child->pid);
   if (!worker || worker->reaped || child->reaped ||
       write(child->command, "p", 1) != 1)
      return false;
   struct pollfd response = {.fd = child->response, .events = POLLIN};
   char value = 0;
   return poll(&response, 1, 1000) == 1 &&
          read(child->response, &value, 1) == 1 && value == 'p';
}

static bool
await_sigchld(struct render_worker_jail *jail)
{
   struct kevent event;
   struct timespec timeout = {.tv_sec = 1};
   return kevent(jail->sigchld_fd, NULL, 0, &event, 1, &timeout) == 1 &&
          event.filter == EVFILT_SIGNAL && event.ident == SIGCHLD;
}

static bool
await_removal(struct render_worker_jail *jail, struct owned_child *child)
{
   for (unsigned i = 0; i < 1000; i++) {
      if (!render_worker_jail_reap_workers(jail))
         return false;
      if (!find_worker(jail, child->pid))
         return child->reaped;
      usleep(1000);
   }
   return false;
}

static void
cleanup(struct render_worker_jail *jail)
{
   /* Only direct fork children still waitable by this test may be signaled. */
   for (size_t i = 0; i < child_count; i++) {
      struct owned_child *child = &children[i];
      if (!child->reaped) {
         int status;
         pid_t result;
         do {
            result = waitpid(child->pid, &status, WNOHANG);
         } while (result < 0 && errno == EINTR);
         if (!result) {
            kill(child->pid, SIGKILL);
            do {
               result = waitpid(child->pid, &status, 0);
            } while (result < 0 && errno == EINTR);
         }
         printf("cleanup pid=%d wait=%d errno=%d\n",
                child->pid, result, result < 0 ? errno : 0);
      } else {
         printf("cleanup pid=%d already-reaped\n", child->pid);
      }
      close(child->command);
      close(child->response);
   }
   child_count = 0;
   queued_count = queued_index = 0;
   wait_calls = 0;
   kernel_stop_events = 0;
   excessive_wait_calls = false;
   if (jail) {
      render_worker_jail_detach_workers(jail);
      render_worker_jail_destroy(jail);
   }
}

#define REQUIRE(condition) do { \
   if (!(condition)) { \
      fprintf(stderr, "FAIL %s:%d: %s\n", __func__, __LINE__, #condition); \
      goto out; \
   } \
} while (0)

static bool
real_stopped_worker(void)
{
   bool ok = false;
   struct render_worker_jail *jail =
      render_worker_jail_create(8, RENDER_WORKER_JAIL_SECCOMP_NONE, NULL);
   REQUIRE(jail);
   struct owned_child *stopped = new_child(jail);
   struct owned_child *healthy = new_child(jail);
   REQUIRE(stopped && healthy);
   REQUIRE(ping_child(jail, stopped) && ping_child(jail, healthy));
   REQUIRE(!kill(stopped->pid, SIGSTOP) && await_sigchld(jail));
   REQUIRE(render_worker_jail_reap_workers(jail));
   REQUIRE(kernel_stop_events == 1);
   REQUIRE(!find_worker(jail, stopped->pid)->reaped);
   REQUIRE(ping_child(jail, healthy));

   render_worker_destroy(jail, find_worker(jail, stopped->pid));
   REQUIRE(await_removal(jail, stopped));
   REQUIRE(jail->worker_count == 1 && ping_child(jail, healthy));
   REQUIRE(!excessive_wait_calls);
   printf("PASS real-stop: stopped child reaped after destroy; sibling progresses; wait_calls=%u\n",
          wait_calls);
   ok = true;
out:
   cleanup(jail);
   return ok;
}

static bool
ordered_nonexit_before_exit(void)
{
   bool ok = false;
   struct render_worker_jail *jail =
      render_worker_jail_create(8, RENDER_WORKER_JAIL_SECCOMP_NONE, NULL);
   REQUIRE(jail);
   struct owned_child *stopped = new_child(jail);
   struct owned_child *healthy = new_child(jail);
   struct owned_child *exiting = new_child(jail);
   REQUIRE(stopped && healthy && exiting);
   REQUIRE(ping_child(jail, healthy));
   REQUIRE(!kill(stopped->pid, SIGSTOP) && await_sigchld(jail));

   /* Capture a real stop, then replay it first so P_ALL ordering is irrelevant.
    * The continued/trapped records are synthetic classification controls.
    * The normal exit behind them is a real, still-waitable fork child. */
   siginfo_t stop = {0}, pending_exit = {0};
   REQUIRE(!waitid(P_PID, (id_t)stopped->pid, &stop, WSTOPPED));
   REQUIRE(stop.si_pid == stopped->pid && stop.si_code == CLD_STOPPED);
   REQUIRE(write(exiting->command, "x", 1) == 1);
   REQUIRE(!waitid(P_PID, (id_t)exiting->pid, &pending_exit, WEXITED | WNOWAIT));
   REQUIRE(pending_exit.si_pid == exiting->pid && pending_exit.si_code == CLD_EXITED);
   queued_events[0] = stop;
   queued_events[1] = stop;
   queued_events[1].si_code = CLD_CONTINUED;
   queued_events[1].si_status = SIGCONT;
   queued_events[2] = stop;
   queued_events[2].si_code = CLD_TRAPPED;
   queued_events[2].si_status = SIGTRAP;
   queued_count = 3;

   REQUIRE(render_worker_jail_reap_workers(jail));
   REQUIRE(queued_index == queued_count && !excessive_wait_calls);
   REQUIRE(!find_worker(jail, stopped->pid)->reaped);
   REQUIRE(find_worker(jail, exiting->pid)->reaped && exiting->reaped);
   REQUIRE(ping_child(jail, healthy));
   REQUIRE(wait_calls == 5); /* 3 ignored events, real exit, no more status */
   printf("PASS ordered-drain: three nonexits consumed, pending real exit reaped, sibling progresses; wait_calls=%u\n",
          wait_calls);

   render_worker_destroy(jail, find_worker(jail, exiting->pid));
   render_worker_destroy(jail, find_worker(jail, stopped->pid));
   REQUIRE(await_removal(jail, stopped));
   REQUIRE(jail->worker_count == 1 && ping_child(jail, healthy));
   ok = true;
out:
   cleanup(jail);
   return ok;
}

int
main(void)
{
   setvbuf(stdout, NULL, _IONBF, 0);
   signal(SIGPIPE, SIG_IGN);
   unsigned passed = 0;
   passed += real_stopped_worker();
   passed += ordered_nonexit_before_exit();
   printf("renderer worker reap controls: %u/2 passed\n", passed);
   return passed == 2 ? 0 : 1;
}
