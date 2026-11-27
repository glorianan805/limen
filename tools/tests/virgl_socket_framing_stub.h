/* Linux-only stand-in for proxy_socket.h, render_socket.h and
 * server/render_protocol.h when tools/tests/test_virgl_socket_framing.py
 * compiles the pinned socket sources outside their Meson build.  It defines
 * __APPLE__ after the system headers so the sources' Darwin stream-framing
 * branch is the code under test.  Never used by the macOS build. */
#ifndef LIMEN_VIRGL_SOCKET_FRAMING_STUB_H
#define LIMEN_VIRGL_SOCKET_FRAMING_STUB_H

#include <arpa/inet.h>
#include <assert.h>
#include <errno.h>
#include <poll.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <sys/uio.h>
#include <unistd.h>

#define unlikely(x) __builtin_expect(!!(x), 0)

struct proxy_socket {
   int fd;
};

struct render_socket {
   int fd;
};

void proxy_log(const char *fmt, ...);
void render_log(const char *fmt, ...);

bool proxy_socket_receive_reply(struct proxy_socket *socket, void *data, size_t size);
bool proxy_socket_receive_reply_with_fds(struct proxy_socket *socket, void *data,
                                         size_t size, int *fds, int max_fd_count,
                                         int *out_fd_count);
bool render_socket_receive_request(struct render_socket *socket, void *data,
                                   size_t max_size, size_t *out_size);
bool render_socket_receive_request_with_fds(struct render_socket *socket, void *data,
                                            size_t max_size, size_t *out_size, int *fds,
                                            int max_fd_count, int *out_fd_count);

#ifndef __APPLE__
#define __APPLE__ 1
#endif

struct render_context_socket_header {
   union {
      uint32_t length;
      uint8_t b[sizeof(uint32_t)];
   };
};

#endif
