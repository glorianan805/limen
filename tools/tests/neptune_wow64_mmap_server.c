#define _GNU_SOURCE

#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/un.h>
#include <unistd.h>

#define SOCKET_PATH "/tmp/neptune-wow64-mmap.sock"
#define MAP_SIZE ((size_t)65536)
#define LOWVA_BEGIN UINT32_C(0x68000000)
#define LOWVA_END UINT32_C(0x7f000000)
#define NATIVE_MAGIC "NPT-NATIVE-OK"
#define PE32_ACK "PE32-ACK"
#define ACK_OFFSET 32

static void
die(const char *what)
{
   perror(what);
   exit(1);
}

static int
write_all(int fd, const void *buf, size_t size)
{
   const char *p = buf;
   while (size) {
      ssize_t n = write(fd, p, size);
      if (n < 0 && errno == EINTR)
         continue;
      if (n <= 0)
         return -1;
      p += n;
      size -= (size_t)n;
   }
   return 0;
}

static int
read_all(int fd, void *buf, size_t size)
{
   char *p = buf;
   while (size) {
      ssize_t n = read(fd, p, size);
      if (n < 0 && errno == EINTR)
         continue;
      if (n <= 0)
         return -1;
      p += n;
      size -= (size_t)n;
   }
   return 0;
}

static int
send_fd(int sock, int fd)
{
   char byte = 'F';
   struct iovec iov = { .iov_base = &byte, .iov_len = 1 };
   char control[CMSG_SPACE(sizeof(int))];
   struct msghdr msg = {0};
   struct cmsghdr *cmsg;

   memset(control, 0, sizeof(control));
   msg.msg_iov = &iov;
   msg.msg_iovlen = 1;
   msg.msg_control = control;
   msg.msg_controllen = sizeof(control);
   cmsg = CMSG_FIRSTHDR(&msg);
   cmsg->cmsg_level = SOL_SOCKET;
   cmsg->cmsg_type = SCM_RIGHTS;
   cmsg->cmsg_len = CMSG_LEN(sizeof(int));
   memcpy(CMSG_DATA(cmsg), &fd, sizeof(fd));
   return sendmsg(sock, &msg, 0) == 1 ? 0 : -1;
}

static int
address_is_mapped(pid_t pid, uint32_t address)
{
   char path[64];
   char line[512];
   FILE *fp;

   snprintf(path, sizeof(path), "/proc/%ld/maps", (long)pid);
   fp = fopen(path, "r");
   if (!fp)
      return -1;
   while (fgets(line, sizeof(line), fp)) {
      unsigned long long begin, end;
      if (sscanf(line, "%llx-%llx", &begin, &end) == 2 &&
          (uint64_t)address >= begin && (uint64_t)address < end) {
         fclose(fp);
         return 1;
      }
   }
   fclose(fp);
   return 0;
}

int
main(void)
{
   int listener, client, memfd;
   struct sockaddr_un addr = { .sun_family = AF_UNIX };
   struct ucred peer;
   socklen_t peer_len = sizeof(peer);
   void *alias;
   uint32_t mapped_address = 0;
   char byte;
   int mapped;

   unlink(SOCKET_PATH);
   listener = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
   if (listener < 0)
      die("socket");
   strncpy(addr.sun_path, SOCKET_PATH, sizeof(addr.sun_path) - 1);
   if (bind(listener, (struct sockaddr *)&addr, sizeof(addr)) < 0)
      die("bind");
   if (listen(listener, 1) < 0)
      die("listen");

   memfd = memfd_create("neptune-wow64-mmap", MFD_CLOEXEC);
   if (memfd < 0)
      die("memfd_create");
   if (ftruncate(memfd, MAP_SIZE) < 0)
      die("ftruncate");
   alias = mmap(NULL, MAP_SIZE, PROT_READ | PROT_WRITE, MAP_SHARED, memfd, 0);
   if (alias == MAP_FAILED)
      die("mmap(alias)");
   strcpy((char *)alias, NATIVE_MAGIC);

   printf("NEPTUNE_WOW64_MMAP_SERVER_READY path=%s\n", SOCKET_PATH);
   fflush(stdout);
   client = accept4(listener, NULL, NULL, SOCK_CLOEXEC);
   if (client < 0)
      die("accept4");
   if (getsockopt(client, SOL_SOCKET, SO_PEERCRED, &peer, &peer_len) < 0)
      die("SO_PEERCRED");
   if (send_fd(client, memfd) < 0)
      die("send_fd");

   if (read_all(client, &mapped_address, sizeof(mapped_address)) < 0)
      die("read(address)");
   if (mapped_address < LOWVA_BEGIN || mapped_address >= LOWVA_END) {
      fprintf(stderr, "peer reported out-of-aperture address 0x%08x\n", mapped_address);
      return 2;
   }
   mapped = address_is_mapped(peer.pid, mapped_address);
   if (mapped != 1) {
      fprintf(stderr, "low VMA 0x%08x missing before munmap (state=%d)\n",
              mapped_address, mapped);
      return 3;
   }
   if (write_all(client, "R", 1) < 0)
      die("write(ready)");

   if (read_all(client, &byte, 1) < 0 || byte != 'D') {
      fprintf(stderr, "bad completion byte\n");
      return 4;
   }
   mapped = address_is_mapped(peer.pid, mapped_address);
   if (mapped != 0) {
      fprintf(stderr, "low VMA 0x%08x survived munmap (state=%d)\n",
              mapped_address, mapped);
      return 5;
   }
   if (strcmp((const char *)alias + ACK_OFFSET, PE32_ACK) != 0) {
      fprintf(stderr, "native alias did not observe PE32 write: %.16s\n",
              (const char *)alias + ACK_OFFSET);
      return 6;
   }

   printf("NEPTUNE_WOW64_MMAP_NATIVE_PASS peer=%ld addr=0x%08x map_present=1 pe32_write=1 munmap_absent=1\n",
          (long)peer.pid, mapped_address);
   munmap(alias, MAP_SIZE);
   close(memfd);
   close(client);
   close(listener);
   unlink(SOCKET_PATH);
   return 0;
}
