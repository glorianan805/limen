#include <pthread.h>
#include <string.h>
#include <sys/time.h>
#define KK_MSC_CACHE_MAX_PAYLOAD (64u * 1024u * 1024u)
#include "kk_msc_worker_transport.h"

static unsigned checks;
#define CHECK(x) do { checks++; if (!(x)) { \
   fprintf(stderr, "check failed: %s at %u errno=%d\n", #x, __LINE__, errno); exit(2); \
} } while (0)

static void make_pipe(int p[2])
{
   CHECK(pipe(p) == 0);
   CHECK(fcntl(p[0], F_SETFL, O_NONBLOCK) == 0);
   CHECK(fcntl(p[1], F_SETFL, O_NONBLOCK) == 0);
   CHECK(fcntl(p[1], F_SETNOSIGPIPE, 1) == 0);
}
static int64_t after_ms(unsigned ms)
{
   return msc_worker_now() + (int64_t)ms * 1000000;
}
static void no_signal(int value) { (void)value; }
static void timer(bool enabled)
{
   struct sigaction action = {.sa_handler = no_signal};
   sigemptyset(&action.sa_mask);
   CHECK(sigaction(SIGALRM, &action, NULL) == 0);
   struct itimerval interval = {{0, enabled ? 5000 : 0}, {0, enabled ? 5000 : 0}};
   CHECK(setitimer(ITIMER_REAL, &interval, NULL) == 0);
}
static void owned_worker(pid_t pid, int input, int output, bool force)
{
   struct msc_worker *worker = calloc(1, sizeof(*worker)); CHECK(worker);
   *worker = (struct msc_worker){.pid = pid, .input = input, .output = output, .priority = -1};
   int64_t begin = msc_worker_now();
   msc_worker_destroy(worker);
   int64_t elapsed = msc_worker_now() - begin;
   CHECK(elapsed < 500000000);
   if (force) CHECK(elapsed >= 90000000);
   int64_t deadline = after_ms(3000);
   while (kill(pid, 0) == 0 && msc_worker_remaining(deadline)) usleep(1000);
   CHECK(kill(pid, 0) < 0 && errno == ESRCH);
   int status;
   CHECK(waitpid(pid, &status, WNOHANG) < 0 && errno == ECHILD);
}
static void blocked_write(void)
{
   int input[2], output[2]; make_pipe(input); make_pipe(output);
   pid_t pid = fork(); CHECK(pid >= 0);
   if (!pid) {
      close(input[1]); close(output[0]);
      signal(SIGTERM, SIG_IGN);
      char ready = 1; if (write(output[1], &ready, 1) != 1) _exit(3);
      for (;;) pause();
   }
   close(input[0]); close(output[1]);
   char ready = 0; CHECK(msc_worker_io(output[0], &ready, 1, false, after_ms(1000)) && ready);
   size_t size = 8u * 1024u * 1024u;
   void *data = calloc(1, size); CHECK(data);
   int64_t begin = msc_worker_now();
   CHECK(!msc_worker_send(input[1], data, size, after_ms(150)) && errno == ETIMEDOUT);
   CHECK(msc_worker_now() - begin < 500000000);
   free(data);
   owned_worker(pid, input[1], output[0], true);
}
static void trickle(bool signals)
{
   int input[2], output[2]; make_pipe(input); make_pipe(output);
   pid_t pid = fork(); CHECK(pid >= 0);
   if (!pid) {
      close(input[1]); close(output[0]);
      uint32_t length = 64;
      const char *bytes = (const char *)&length;
      for (unsigned i = 0; i < 4; i++) {
         if (write(output[1], bytes + i, 1) != 1) _exit(0);
         usleep(20000);
      }
      char zero = 0;
      for (;;) { if (write(output[1], &zero, 1) != 1) _exit(0); usleep(20000); }
   }
   close(input[0]); close(output[1]);
   if (signals) timer(true);
   int64_t begin = msc_worker_now();
   uint32_t size;
   void *data = msc_worker_receive(output[0], &size, after_ms(150));
   int failure = errno;
   if (signals) timer(false);
   CHECK(data == NULL && failure == ETIMEDOUT);
   CHECK(msc_worker_now() - begin >= 130000000);
   CHECK(msc_worker_now() - begin < 500000000);
   owned_worker(pid, input[1], output[0], false);
}
static void framing(void)
{
   for (unsigned variant = 0; variant < 3; variant++) {
      int pipefd[2]; make_pipe(pipefd);
      uint32_t length = variant ? UINT32_MAX : 0;
      if (variant != 2) CHECK(write(pipefd[1], &length, 4) == 4);
      close(pipefd[1]);
      uint32_t size;
      CHECK(msc_worker_receive(pipefd[0], &size, after_ms(100)) == NULL);
      CHECK(errno == (variant == 2 ? EPIPE : EMSGSIZE));
      close(pipefd[0]);
   }
   int pipefd[2]; make_pipe(pipefd);
   close(pipefd[0]);
   char value = 0;
   CHECK(!msc_worker_send(pipefd[1], &value, 1, after_ms(100)) && errno == EPIPE);
   CHECK(!msc_worker_send(pipefd[1], &value, 0, after_ms(100)) && errno == EMSGSIZE);
   close(pipefd[1]);
}
struct exchange { int fd; unsigned seed; bool success; };
static void *send_data(void *opaque)
{
   struct exchange *exchange = opaque;
   uint8_t data[65536];
   for (unsigned i = 0; i < sizeof(data); i++) data[i] = (uint8_t)(i * 17 + exchange->seed);
   exchange->success = msc_worker_send(exchange->fd, data, sizeof(data), after_ms(2000));
   return NULL;
}
static void concurrent_frames(void)
{
   int pipes[4][2]; pthread_t threads[4]; struct exchange exchanges[4];
   for (unsigned i = 0; i < 4; i++) {
      make_pipe(pipes[i]);
      exchanges[i] = (struct exchange){pipes[i][1], 31 * i, false};
      CHECK(pthread_create(&threads[i], NULL, send_data, &exchanges[i]) == 0);
   }
   for (unsigned i = 0; i < 4; i++) {
      uint32_t size = 0;
      uint8_t *data = msc_worker_receive(pipes[i][0], &size, after_ms(2000));
      CHECK(data && size == 65536);
      bool valid = true;
      for (unsigned j = 0; j < size; j++) valid &= data[j] == (uint8_t)(j * 17 + exchanges[i].seed);
      CHECK(valid); free(data);
      CHECK(pthread_join(threads[i], NULL) == 0 && exchanges[i].success);
      close(pipes[i][0]); close(pipes[i][1]);
   }
}
static void already_reaped(void)
{
   pid_t survivor = fork(); CHECK(survivor >= 0);
   if (!survivor) for (;;) pause();
   pid_t gone = fork(); CHECK(gone >= 0);
   if (!gone) _exit(0);
   int status; CHECK(waitpid(gone, &status, 0) == gone);
   struct msc_worker *worker = calloc(1, sizeof(*worker)); CHECK(worker);
   *worker = (struct msc_worker){.pid = gone, .input = -1, .output = -1, .priority = -1};
   msc_worker_destroy(worker);
   CHECK(kill(survivor, 0) == 0);
   CHECK(kill(survivor, SIGTERM) == 0);
   CHECK(waitpid(survivor, &status, 0) == survivor && WIFSIGNALED(status));
}
int main(void)
{
   blocked_write();
   trickle(false);
   trickle(true);
   framing();
   concurrent_frames();
   already_reaped();
   printf("{\"cases\":7,\"checks\":%u,\"passed\":true,\"gpu_work\":false}\n", checks);
   return 0;
}
