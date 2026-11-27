#define _GNU_SOURCE

#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#include "npt_unix_lowva.h"

#define MAP_SIZE ((size_t)65536)
#define TEST_OFFSET ((off_t)65536)
#define OFFSET_MAGIC "VIRTGPU-OFFSET-SHAPE"
#define OFFSET_ACK "LOWVA-ACK"
#define ACK_OFFSET 64

int
main(void)
{
   int fd = memfd_create("neptune-production-lowva", MFD_CLOEXEC);
   void *low;
   void *native;
   char check[sizeof(OFFSET_ACK)] = {0};

   if (fd < 0 || ftruncate(fd, (off_t)(MAP_SIZE * 2)) != 0)
      return 10;
   if (pwrite(fd, OFFSET_MAGIC, sizeof(OFFSET_MAGIC), TEST_OFFSET) !=
       (ssize_t)sizeof(OFFSET_MAGIC))
      return 11;

   low = npt_unix_map_fd(NPT_UNIX_MAPPING_PE32_LOWVA, MAP_SIZE, fd, TEST_OFFSET);
   if (low == MAP_FAILED)
      return 12;
   if ((uintptr_t)low < NPT_LOWVA_DEFAULT_BEGIN ||
       (uintptr_t)low + MAP_SIZE > NPT_LOWVA_DEFAULT_END ||
       (uintptr_t)low > UINT32_MAX)
      return 13;
   if (strcmp((const char *)low, OFFSET_MAGIC) != 0)
      return 14;
   memcpy((char *)low + ACK_OFFSET, OFFSET_ACK, sizeof(OFFSET_ACK));
   if (pread(fd, check, sizeof(check), TEST_OFFSET + ACK_OFFSET) !=
       (ssize_t)sizeof(check) || strcmp(check, OFFSET_ACK) != 0)
      return 15;
   if (npt_lowva_unmap(low, MAP_SIZE) != 0)
      return 16;

   native = npt_unix_map_fd(NPT_UNIX_MAPPING_NATIVE, MAP_SIZE, fd, TEST_OFFSET);
   if (native == MAP_FAILED)
      return 17;
   if (strcmp((const char *)native, OFFSET_MAGIC) != 0)
      return 18;
   if (munmap(native, MAP_SIZE) != 0)
      return 19;

   printf("NEPTUNE_PRODUCTION_LOWVA_PASS low=%p offset=%lld native=%p shared_rw=1\n",
          low, (long long)TEST_OFFSET, native);
   close(fd);
   return 0;
}
