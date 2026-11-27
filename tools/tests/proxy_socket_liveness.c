/* Exercise the actual pinned proxy_socket.c, without a VM or game disk. */
#include "proxy/proxy_socket.h"
#include <stdarg.h>
#include <stdio.h>
#include <sys/socket.h>
#include <unistd.h>

void proxy_log(const char *fmt, ...)
{
   (void)fmt;
}

int main(void)
{
   int fds[2];
   if (socketpair(AF_UNIX, SOCK_STREAM, 0, fds))
      return 2;
   struct proxy_socket socket = { .fd = fds[0] };
   if (!proxy_socket_is_connected(&socket))
      return 3;
   if (write(fds[1], "x", 1) != 1 || !proxy_socket_is_connected(&socket))
      return 4;
   char byte;
   if (recv(fds[0], &byte, 1, MSG_DONTWAIT) != 1 || byte != 'x')
      return 5; /* A health probe must not consume protocol bytes. */
   if (shutdown(fds[1], SHUT_WR))
      return 6;
   if (proxy_socket_is_connected(&socket)) {
      fputs("FAIL: readable EOF reported as healthy\n", stderr);
      return 7;
   }
   close(fds[1]);
   if (proxy_socket_is_connected(&socket))
      return 8;
   close(fds[0]);
   puts("proxy socket: idle, queued data, readable EOF and closed peer passed");
   return 0;
}
