/* Host-only regression control for the patched SHM scanout constructor.
 * Compile with the pinned virglrenderer headers and vrend_metal.m, then run
 * with Metal validation enabled. No guest or Vulkan driver is involved.
 */
#include "vrend_metal.h"
#include "pipe/p_state.h"
#include <Metal/Metal.h>
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

int main(void)
{
   @autoreleasepool {
      id<MTLDevice> device = MTLCreateSystemDefaultDevice();
      assert(device);
      unsigned alignment = (unsigned)[device minimumLinearTextureAlignmentForPixelFormat:MTLPixelFormatBGRA8Unorm];
      assert(alignment && alignment <= 16384);
      unsigned pitch = ((101 * 4 + alignment - 1) / alignment) * alignment;
      size_t size = pitch * 19 + alignment;
      char name[] = "/tmp/limen-metal-scanout-XXXXXX";
      int fd = mkstemp(name);
      assert(fd >= 0);
      unlink(name);
      assert(!ftruncate(fd, (off_t)size));
      struct vrend_metal_texture_description desc = {
         .width = 101, .height = 19, .stride = pitch, .offset = alignment,
         .bind = PIPE_BIND_SAMPLER_VIEW, .usage = PIPE_USAGE_DEFAULT,
         .format = VIRGL_FORMAT_B8G8R8A8_UNORM,
      };
      void *texture = NULL;
      assert(virgl_metal_create_texture_from_shm((void *)device, fd, size, &desc, &texture));
      id<MTLTexture> native = (id<MTLTexture>)texture;
      assert(native.bufferBytesPerRow == pitch);
      assert(native.bufferOffset == alignment);
      virgl_metal_release_texture(texture);
      unsigned cases = 1;
#define REJECT(label, mutation, capacity) do { \
         struct vrend_metal_texture_description saved = desc; \
         mutation; texture = (void *)1; \
         assert(!virgl_metal_create_texture_from_shm((void *)device, fd, capacity, &desc, &texture)); \
         assert(!texture); desc = saved; cases++; \
         printf("PASS %s\n", label); \
      } while (0)
      REJECT("unaligned pitch", desc.stride = pitch + 1, size);
      REJECT("unaligned offset", desc.offset++, size);
      REJECT("short row", desc.stride = alignment, size);
      REJECT("missing final-row padding", (void)0, size - 1);
      REJECT("short fd", (void)0, size + alignment);
      REJECT("empty width", desc.width = 0, size);
      REJECT("empty height", desc.height = 0, size);
      REJECT("offset outside backing", desc.offset = (unsigned)size + alignment, size);
      REJECT("unsupported format", desc.format = 0, size);
#undef REJECT
      close(fd);
      printf("PASS exact pitch=%u offset=%u alignment=%u; %u cases\n", pitch, alignment, alignment, cases);
      [device release];
   }
   return 0;
}
