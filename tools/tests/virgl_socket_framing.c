/* Feed malformed stream-socket records to the actual pinned receive code.
 *
 * Build with -DFRAMING_TARGET_PROXY and src/proxy/proxy_socket.c, or with
 * -DFRAMING_TARGET_SERVER and server/render_socket.c.  On macOS
 * scripts/check-virgl-proxy-liveness uses the renderer's Meson flags.  On
 * Linux tools/tests/test_virgl_socket_framing.py compiles the same sources
 * with virgl_socket_framing_stub.h, which selects their Darwin branch.
 * No VM, GPU or game disk is needed. */
#ifdef FRAMING_TARGET_PROXY
#include "proxy/proxy_socket.h"
#elif defined(FRAMING_TARGET_SERVER)
#include "render_socket.h"
#else
#error "define FRAMING_TARGET_PROXY or FRAMING_TARGET_SERVER"
#endif

#include <arpa/inet.h>
#include <fcntl.h>
#include <signal.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/uio.h>
#include <unistd.h>

#ifdef FRAMING_TARGET_PROXY
void
proxy_log(const char *fmt, ...)
{
   (void)fmt;
}
#define TARGET "proxy"
#else
void
render_log(const char *fmt, ...)
{
   (void)fmt;
}
#define TARGET "server"
#endif

#define CAPACITY 16
#define CANARY 0x5c

struct guarded {
   uint8_t data[CAPACITY];
   uint8_t canary[64];
};

static int failures;

static void
check(int ok, const char *name)
{
   if (!ok) {
      fprintf(stderr, "FAIL %s: %s\n", TARGET, name);
      failures++;
   }
}

static int
open_fd_count(void)
{
   int count = 0;
   for (int fd = 0; fd < 1024; fd++) {
      if (fcntl(fd, F_GETFD) != -1)
         count++;
   }
   return count;
}

/* The patch's internal Darwin control buffer holds this many fds
 * (SOCKET_RECEIVE_CONTROL_FDS in 0040); the protocol maximum is 8. */
#define INTERNAL_FDS 64
#define MAX_SENT_FDS (INTERNAL_FDS + 8)

static void
send_with_fds(int fd, const void *data, size_t size, const int *fds, int fd_count)
{
   struct iovec iov = { .iov_base = (void *)data, .iov_len = size };
   union {
      char buf[CMSG_SPACE(sizeof(int) * MAX_SENT_FDS)];
      struct cmsghdr align;
   } control;
   struct msghdr msg = { .msg_iov = &iov, .msg_iovlen = 1 };
   if (fd_count) {
      memset(&control, 0, sizeof(control));
      msg.msg_control = control.buf;
      msg.msg_controllen = CMSG_SPACE(sizeof(int) * fd_count);
      struct cmsghdr *cmsg = CMSG_FIRSTHDR(&msg);
      cmsg->cmsg_level = SOL_SOCKET;
      cmsg->cmsg_type = SCM_RIGHTS;
      cmsg->cmsg_len = CMSG_LEN(sizeof(int) * fd_count);
      memcpy(CMSG_DATA(cmsg), fds, sizeof(int) * fd_count);
   }
   if (sendmsg(fd, &msg, 0) != (ssize_t)size) {
      perror("sendmsg");
      _exit(2);
   }
}

/* Write one framed record as the Darwin sender does: a big-endian length
 * header carrying any fds, then the payload.  With late set, the fds ride on
 * the payload segment instead, which no well-behaved sender does. */
static void
send_record(int fd, uint32_t length, size_t payload_size, const int *fds, int fd_count,
            int late)
{
   const uint32_t header = htonl(length);
   uint8_t payload[256];
   memset(payload, 0xaa, sizeof(payload));
   if (payload_size > sizeof(payload) || (late && !payload_size))
      _exit(2);
   send_with_fds(fd, &header, sizeof(header), fds, late ? 0 : fd_count);
   if (payload_size)
      send_with_fds(fd, payload, payload_size, fds, late ? fd_count : 0);
}

/* Receive one record into a CAPACITY-byte buffer.  Returns the receive
 * result; *out_size is the server's reported size (the proxy has none). */
static int
receive(int fd, struct guarded *dst, int *fds, int max_fds, int *fd_count, size_t *out_size)
{
#ifdef FRAMING_TARGET_PROXY
   struct proxy_socket socket = { .fd = fd };
   *out_size = 0;
   if (max_fds)
      return proxy_socket_receive_reply_with_fds(&socket, dst->data, CAPACITY, fds,
                                                 max_fds, fd_count);
   return proxy_socket_receive_reply(&socket, dst->data, CAPACITY);
#else
   struct render_socket socket = { .fd = fd };
   if (max_fds)
      return render_socket_receive_request_with_fds(&socket, dst->data, CAPACITY,
                                                    out_size, fds, max_fds, fd_count);
   return render_socket_receive_request(&socket, dst->data, CAPACITY, out_size);
#endif
}

static int
canary_intact(const struct guarded *dst)
{
   for (size_t i = 0; i < sizeof(dst->canary); i++) {
      if (dst->canary[i] != CANARY)
         return 0;
   }
   return 1;
}

static void
pair(int sv[2])
{
   if (socketpair(AF_UNIX, SOCK_STREAM, 0, sv)) {
      perror("socketpair");
      _exit(2);
   }
}

/* Send a malformed record with fds and require the receive to fail.
 * Returns how many descriptors it left open. */
static int
reject_count_leak(uint32_t length, size_t payload_size, const int *send_fds, int send_count,
                  int late, const char *name)
{
   int sv[2];
   int fds[8];
   int fd_count = 0;
   size_t size;
   struct guarded dst;
   const int before = open_fd_count();
   pair(sv);
   send_record(sv[1], length, payload_size, send_fds, send_count, late);
   shutdown(sv[1], SHUT_WR);
   if (receive(sv[0], &dst, fds, 1, &fd_count, &size)) {
      fprintf(stderr, "FAIL %s: %s accepted\n", TARGET, name);
      failures++;
      for (int i = 0; i < fd_count; i++)
         close(fds[i]);
   }
   close(sv[0]);
   close(sv[1]);
   return open_fd_count() - before;
}

static void
rejects_without_leak(uint32_t length, size_t payload_size, const int *send_fds,
                     int send_count, int late, const char *name)
{
   const int leaked = reject_count_leak(length, payload_size, send_fds, send_count, late, name);
   if (leaked) {
      fprintf(stderr, "FAIL %s: fd leaked after %s (%d)\n", TARGET, name, leaked);
      failures++;
   }
}

int
main(void)
{
   signal(SIGPIPE, SIG_IGN);
   alarm(10);

   int sv[2];
   int fds[8];
   int fd_count;
   size_t size;
   struct guarded dst;

   /* A length larger than the destination must be rejected before any of
    * its payload is written past the caller's buffer. */
   pair(sv);
   memset(&dst, CANARY, sizeof(dst));
   send_record(sv[1], CAPACITY + 48, CAPACITY + 48, NULL, 0, 0);
   shutdown(sv[1], SHUT_WR);
   check(!receive(sv[0], &dst, NULL, 0, NULL, &size), "oversized length accepted");
   check(canary_intact(&dst), "oversized payload wrote past the buffer");
   close(sv[0]);
   close(sv[1]);

   /* A zero length is never sent by the sender (it asserts size). */
   pair(sv);
   send_record(sv[1], 0, 0, NULL, 0, 0);
   shutdown(sv[1], SHUT_WR);
   check(!receive(sv[0], &dst, NULL, 0, NULL, &size), "zero length accepted");
   close(sv[0]);
   close(sv[1]);

   /* A short record: fixed proxy replies must be exact; server requests may
    * be shorter and report their size for the opcode check. */
   pair(sv);
   send_record(sv[1], CAPACITY / 2, CAPACITY / 2, NULL, 0, 0);
   shutdown(sv[1], SHUT_WR);
#ifdef FRAMING_TARGET_PROXY
   check(!receive(sv[0], &dst, NULL, 0, NULL, &size), "short fixed reply accepted");
#else
   check(receive(sv[0], &dst, NULL, 0, NULL, &size) && size == CAPACITY / 2,
         "short variable request not reported with its size");
#endif
   close(sv[0]);
   close(sv[1]);

   /* An exact record with one fd is the normal case. */
   pair(sv);
   int carried[2];
   if (pipe(carried))
      return 2;
   send_record(sv[1], CAPACITY, CAPACITY, &carried[0], 1, 0);
   check(receive(sv[0], &dst, fds, 1, &fd_count, &size) && fd_count == 1 &&
            fcntl(fds[0], F_GETFD) != -1,
         "exact record with one fd rejected");
   if (fd_count == 1)
      close(fds[0]);
   close(sv[0]);
   close(sv[1]);

   /* Every rejected record closes the fds it delivered.  Each case has its
    * own baseline so one leak cannot fail the cases after it. */
   const int two[2] = { carried[0], carried[1] };
   rejects_without_leak(CAPACITY + 48, CAPACITY + 48, &carried[0], 1, 0,
                        "oversized record with fd");
   /* More fds than the caller accepts.  XNU installs both into a one-fd
    * buffer; CMSG_SPACE padding admits two on LP64 Linux. */
   rejects_without_leak(CAPACITY, CAPACITY, two, 2, 0, "extra fds");
   rejects_without_leak(CAPACITY, CAPACITY / 2, &carried[0], 1, 0, "truncated record");
   /* XNU installs fds on a later segment even when the read passes no
    * control buffer and sets no MSG_CTRUNC; Linux then discards them.  The
    * receiver must see and close them on both. */
   rejects_without_leak(CAPACITY, CAPACITY, &carried[0], 1, 1, "fds on a later segment");

   /* More fds than even the internal buffer holds.  The record must fail
    * closed.  XNU installs the excess without reporting their numbers, so
    * they cannot be reclaimed; that is why the buffer is sized far above the
    * protocol maximum.  Linux discards the excess, so no leak is allowed. */
   int many[MAX_SENT_FDS];
   for (int i = 0; i < MAX_SENT_FDS; i++)
      many[i] = dup(carried[0]);
   const int leaked = reject_count_leak(CAPACITY, CAPACITY, many, MAX_SENT_FDS, 0,
                                        "fds beyond the internal buffer");
#ifdef __MACH__ /* not __APPLE__: the Linux stub defines that */
   if (leaked)
      printf("note: %d fds beyond the internal buffer were installed and cannot be "
             "reclaimed\n", leaked);
#else
   check(!leaked, "fd leaked beyond the internal buffer");
#endif
   for (int i = 0; i < MAX_SENT_FDS; i++)
      close(many[i]);

   /* A rejected record leaves its payload queued.  The stream must not be
    * reused, or that payload would be parsed as the next header. */
   pair(sv);
   send_record(sv[1], CAPACITY + 48, CAPACITY + 48, NULL, 0, 0);
   send_record(sv[1], CAPACITY, CAPACITY, NULL, 0, 0);
   shutdown(sv[1], SHUT_WR);
   receive(sv[0], &dst, NULL, 0, NULL, &size);
   check(!receive(sv[0], &dst, NULL, 0, NULL, &size), "stream reused after a framing error");
   close(sv[0]);
   close(sv[1]);

   close(carried[0]);
   close(carried[1]);
   if (failures)
      return 1;
   printf("%s socket framing: oversized, zero, short, fd cleanup and resync passed\n", TARGET);
   return 0;
}
