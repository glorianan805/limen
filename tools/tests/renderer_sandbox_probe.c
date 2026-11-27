/*
 * Stand-in for virgl_render_server under limen-render-sandbox. It reports
 * which operations the inherited profile allows. It decodes nothing.
 * Run through scripts/check-renderer-sandbox; that script states what each
 * mode must show.
 *
 * argv: allowed-read-file denied-read-file allowed-write-dir denied-write-dir
 * Assisted-by: LLM
 */
#define _POSIX_C_SOURCE 200809L
#define _DARWIN_C_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#ifdef __APPLE__
#include <servers/bootstrap.h>
int sandbox_check(pid_t pid, const char *operation, int type, ...);
void *MTLCreateSystemDefaultDevice(void);
#endif

/* Only a permission error counts as a sandbox denial. */
static void
report(const char *name, int error)
{
   const char *state = !error ? "ok" : error == EPERM || error == EACCES ? "denied" : "error";
   printf("PROBE %s=%s errno=%d\n", name, state, error);
}

static int
read_file(const char *path)
{
   int fd = open(path, O_RDONLY | O_CLOEXEC);
   if (fd < 0)
      return errno;
   char byte;
   int error = read(fd, &byte, 1) < 0 ? errno : 0;
   close(fd);
   return error;
}

static int
create_file(const char *directory)
{
   char path[4096];
   if (snprintf(path, sizeof(path), "%s/probe-%d", directory, (int)getpid()) >= (int)sizeof(path))
      return ENAMETOOLONG;
   int fd = open(path, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
   if (fd < 0)
      return errno;
   close(fd);
   unlink(path);
   return 0;
}

static int
connect_loopback(void)
{
   int fd = socket(AF_INET, SOCK_STREAM, 0);
   if (fd < 0)
      return errno;
   struct sockaddr_in address = { .sin_family = AF_INET, .sin_port = htons(9) };
   address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
   int error = connect(fd, (struct sockaddr *)&address, sizeof(address)) ? errno : 0;
   close(fd);
   /* A refused connection still reached the network stack. */
   return error == EPERM || error == EACCES ? error : 0;
}

static int
exec_other(void)
{
   pid_t child = fork();
   if (child < 0)
      return errno;
   if (!child) {
      execl("/bin/echo", "echo", (char *)NULL);
      _exit(errno == EPERM || errno == EACCES ? 100 : 101);
   }
   int status;
   if (waitpid(child, &status, 0) < 0)
      return errno;
   if (WIFEXITED(status) && WEXITSTATUS(status) == 100)
      return EPERM;
   return WIFEXITED(status) && WEXITSTATUS(status) == 0 ? 0 : EIO;
}

int
main(int argc, char **argv)
{
   if (argc != 5) {
      fprintf(stderr, "usage: %s allowed-read denied-read allowed-write denied-write\n", argv[0]);
      return 2;
   }
#ifdef __APPLE__
   printf("PROBE sandboxed=%d\n", sandbox_check(getpid(), NULL, 0) != 0);
#endif
   report("read_allowed", read_file(argv[1]));
   report("read_denied", read_file(argv[2]));
   report("write_allowed", create_file(argv[3]));
   report("write_denied", create_file(argv[4]));
   report("network", connect_loopback());
   report("exec_other", exec_other());
#ifdef __APPLE__
   mach_port_t port = MACH_PORT_NULL;
   kern_return_t kr = bootstrap_look_up(bootstrap_port, "com.apple.pasteboard.1", &port);
   /* BOOTSTRAP_NOT_PRIVILEGED is the sandbox refusal. */
   report("mach_pasteboard", kr == KERN_SUCCESS ? 0 : kr == BOOTSTRAP_NOT_PRIVILEGED ? EPERM : (int)kr);
   report("metal_device", MTLCreateSystemDefaultDevice() ? 0 : ENODEV);
#endif
   fflush(stdout);
   return 0;
}
