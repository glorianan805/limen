/* Broker state-machine tests. Native GPU/decoder tests are separate. */
#include "gfxstream_release.h"
#include "virglrenderer.h"
#include "virgl_resource.h"
#include "virgl_context.h"
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <string.h>
#include <unistd.h>
#include <stdio.h>
static struct virgl_resource resource;
static struct virgl_context context;
static bool alive = true;
static int storage;
struct virgl_resource *virgl_resource_lookup(uint32_t id) { (void)id; return &resource; }
struct virgl_context *virgl_context_lookup(uint32_t id) { (void)id; return &context; }
int virgl_renderer_resource_export_blob(uint32_t id, uint32_t *type, int *fd) {
   (void)id; *type = VIRGL_RESOURCE_FD_SHM; *fd = dup(storage); return *fd < 0 ? EIO : 0;
}
bool virgl_renderer_is_context_alive(uint32_t id) { (void)id; return alive; }
static void cancel(struct virgl_context *ctx, uint32_t ring, uint64_t fence) {
   (void)ctx; (void)ring; (void)fence;
}
int main(void) {
   storage = open("/dev/null", O_RDONLY);
   assert(storage >= 0);
   context.capset_id = 3; context.fence_cancel = cancel; resource.image_layout[0] = 1;
   struct limen_image_generation first, next, reused;
   struct limen_image_acquisition read;
   assert(!virgl_renderer_image_begin(12, 9, 1, &first));
   limen_image_fence(9, 1, 1, true);
   assert(virgl_renderer_image_acquire(&first, &read) == EAGAIN);
   limen_image_fence(9, 0, 1, true);
   assert(!virgl_renderer_image_acquire(&first, &read));
   assert(limen_image_attach(12, 8, NULL));
   assert(limen_image_submit(8));
   assert(!limen_image_submit(9));
   uint64_t lease = read.lease; close(read.fd);
   assert(virgl_renderer_image_begin(12, 9, 2, &next) == EBUSY);
   assert(virgl_renderer_image_release(&first, lease + 1) == EINVAL);
   assert(!virgl_renderer_image_release(&first, lease));
   assert(limen_image_submit(9));
   assert(virgl_renderer_image_release(&first, lease) == EINVAL);
   assert(!virgl_renderer_image_begin(12, 9, 2, &next));
   assert(!limen_image_submit(8));
   limen_image_fence(9, 0, 1, true);
   assert(virgl_renderer_image_acquire(&first, &read) == ESTALE);
   assert(virgl_renderer_image_acquire(&next, &read) == EAGAIN);
   limen_image_fence(9, 0, 2, false);
   assert(virgl_renderer_image_acquire(&next, &read) == ECANCELED);
   limen_image_cancel(0, 12);
   assert(!virgl_renderer_image_begin(12, 9, 3, &reused));
   assert(reused.instance != first.instance && reused.generation == 1);
   assert(virgl_renderer_image_acquire(&next, &read) == ESTALE);
   limen_image_fence(9, 0, 3, true);
   assert(!virgl_renderer_image_acquire(&reused, &read));
   lease = read.lease; close(read.fd);
   limen_image_cancel(0, 0); /* reset with source read outstanding */
   assert(virgl_renderer_image_acquire(&reused, &read) == ECANCELED);
   assert(virgl_renderer_image_begin(12, 9, 4, &next) == EBUSY);
   assert(!virgl_renderer_image_release(&reused, lease));
   assert(!virgl_renderer_image_begin(12, 9, 4, &next));
   limen_image_fence(9, 0, 4, true); alive = false;
   assert(virgl_renderer_image_acquire(&next, &read) == ECANCELED);
   limen_image_cancel(0, 0); alive = true;
   for (uint32_t id = 1; id <= 1024; ++id) assert(!virgl_renderer_image_begin(id, 9, id, &next));
   assert(virgl_renderer_image_begin(1025, 9, 1025, &next) == ENOSPC);
   limen_image_cancel(0, 0);
   close(storage);
   puts("generation contract: ring-1, stale/reused IDs, unique leases, cancellation, reset/read lifetime, worker health, bounds passed");
   return 0;
}
