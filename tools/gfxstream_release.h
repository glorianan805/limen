/* Limen opt-in image acquisition ABI. Local; not an upstream gfxstream ABI. */
#ifndef LIMEN_GFXSTREAM_RELEASE_H
#define LIMEN_GFXSTREAM_RELEASE_H
#include <stdint.h>
#include <stdbool.h>
struct limen_image_generation {
   uint32_t version, resource, producer, reserved;
   uint64_t instance, generation, fence;
};
struct limen_image_acquisition {
   struct limen_image_generation dependency;
   uint8_t layout[128];
   uint32_t fd_type, reserved;
   uint64_t lease;
   int fd;
};
/* Begin BEFORE registering the ring-0 export fence. Never use a ring-1 ack.
 * Returns EBUSY while a consumer owns a source read. Subsequent writes need
 * another generation and an increasing fence ID; numeric IDs aren't epochs. */
__attribute__((visibility("default"))) int virgl_renderer_image_begin(uint32_t resource, uint32_t producer, uint64_t fence,
                               struct limen_image_generation *out);
/* Nonblocking: EAGAIN pending, ECANCELED failed producer, ESTALE replaced.
 * On success, owns an FD and read lease. Close FD and release the lease ONLY
 * after the consumer's GPU read completion, including failed completion. */
__attribute__((visibility("default"))) int virgl_renderer_image_acquire(const struct limen_image_generation *generation,
                                 struct limen_image_acquisition *out);
__attribute__((visibility("default"))) int virgl_renderer_image_release(const struct limen_image_generation *generation, uint64_t lease);

/* Internal hooks: called by the existing renderer lifecycle/callbacks. */
void limen_image_fence(uint32_t producer, uint32_t ring, uint64_t fence, bool success);
void limen_image_cancel(uint32_t producer, uint32_t resource);
bool limen_image_attach(uint32_t resource, uint32_t consumer, uint8_t *dependency);
void limen_image_detach(uint32_t resource, uint32_t consumer);
bool limen_image_submit(uint32_t consumer);
#endif
