/* Asynchronous producer release -> per-resource read lease. No GPU waits,
 * polling loops, worker IPC or client callbacks under this mutex. Acquisition
 * checks nonblocking context health and exports the parent-owned FD. */
#include "gfxstream_release.h"
#include "virglrenderer.h"
#include "virgl_resource.h"
#include "virgl_context.h"
#include <pthread.h>
#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

enum release_status { PENDING, READY, CANCELLED };
struct release {
   struct limen_image_generation token;
   enum release_status status;
   uint64_t readers;
   bool removed;
   struct { uint32_t context; uint64_t generation; } consumers[32];
   struct release *next;
};
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static struct release *releases;
static uint64_t next_instance, next_lease;
static uint32_t count;
static struct release *find(uint32_t resource) {
   for (struct release *r = releases; r; r = r->next)
      if (r->token.resource == resource) return r;
   return NULL;
}
static bool matches(const struct release *r, const struct limen_image_generation *t) {
   return t && t->version == 1 && !t->reserved && r &&
      !memcmp(&r->token, t, sizeof(*t));
}
int virgl_renderer_image_begin(uint32_t resource, uint32_t producer, uint64_t fence,
                               struct limen_image_generation *out) {
   struct virgl_resource *res = virgl_resource_lookup(resource);
   struct virgl_context *ctx = virgl_context_lookup(producer);
   if (!out || !fence || !res || !res->image_layout[0] || !ctx || ctx->capset_id != 3 || !ctx->fence_cancel)
      return EINVAL;
   pthread_mutex_lock(&lock);
   struct release *r = find(resource);
   int error = 0;
   if (r && (r->readers || r->status == PENDING)) error = EBUSY;
   else if (r && r->status == CANCELLED) error = ECANCELED;
   else if (r && (r->token.producer != producer || fence <= r->token.fence ||
                 r->token.generation == UINT64_MAX)) error = EINVAL;
   else if (!r) {
      if (count >= 1024 || next_instance == UINT64_MAX) error = ENOSPC;
      else if (!(r = calloc(1, sizeof(*r)))) error = ENOMEM;
      else {
         r->token = (struct limen_image_generation){.version=1, .resource=resource,
            .producer=producer, .instance=++next_instance};
         r->next = releases; releases = r; ++count;
      }
   }
   if (!error) {
      ++r->token.generation; r->token.fence = fence; r->status = PENDING;
      *out = r->token;
   }
   pthread_mutex_unlock(&lock);
   return error;
}
int virgl_renderer_image_acquire(const struct limen_image_generation *token,
                                 struct limen_image_acquisition *out) {
   if (!token || !out) return EINVAL;
   pthread_mutex_lock(&lock);
   struct release *r = find(token->resource);
   int error = !matches(r, token) ? ESTALE : r->status == CANCELLED ? ECANCELED :
               r->status == PENDING ? EAGAIN : r->readers ? EBUSY : next_lease == UINT64_MAX ? ENOSPC : 0;
   if (!error && !virgl_renderer_is_context_alive(token->producer)) {
      r->status = CANCELLED; error = ECANCELED;
   }
   if (!error) {
      struct virgl_resource *res = virgl_resource_lookup(token->resource);
      int fd = -1;
      uint32_t type = 0;
      error = res ? virgl_renderer_resource_export_blob(token->resource, &type, &fd) : ESTALE;
      if (!error) {
         memset(out, 0, sizeof(*out)); out->dependency = *token;
         memcpy(out->layout, res->image_layout, sizeof(out->layout));
         out->fd_type = type; out->fd = fd; r->readers = ++next_lease; out->lease = r->readers;
      }
   }
   pthread_mutex_unlock(&lock);
   return error;
}
int virgl_renderer_image_release(const struct limen_image_generation *token, uint64_t lease) {
   if (!token) return EINVAL;
   pthread_mutex_lock(&lock);
   struct release **link = &releases;
   while (*link && (*link)->token.resource != token->resource) link = &(*link)->next;
   struct release *r = *link;
   int error = !matches(r, token) ? ESTALE : (!lease || r->readers != lease) ? EINVAL : 0;
   if (!error) r->readers = 0;
   if (!error && r->removed) {
      *link = r->next; free(r); --count;
   }
   pthread_mutex_unlock(&lock);
   return error;
}
void limen_image_fence(uint32_t producer, uint32_t ring, uint64_t fence, bool success) {
   if (ring) return; /* command consumption isn't GPU completion */
   pthread_mutex_lock(&lock);
   for (struct release *r = releases; r; r = r->next)
      if (r->token.producer == producer && r->token.fence == fence && r->status == PENDING)
         r->status = success ? READY : CANCELLED;
   pthread_mutex_unlock(&lock);
}
void limen_image_cancel(uint32_t producer, uint32_t resource) {
   pthread_mutex_lock(&lock);
   struct release **link = &releases;
   while (*link) {
      struct release *r = *link;
      if ((!producer && !resource) || (producer && r->token.producer == producer) ||
          (resource && r->token.resource == resource)) {
         r->status = CANCELLED;
         r->removed = !producer || resource;
         /* Keep cancellation visible until resource removal, and retain
          * outstanding readers even after resource/worker destruction. */
         if (!r->readers && (!producer || resource)) {
            *link = r->next; free(r); --count; continue;
         }
      }
      link = &r->next;
   }
   pthread_mutex_unlock(&lock);
}
bool limen_image_attach(uint32_t resource, uint32_t consumer, uint8_t *dependency) {
   pthread_mutex_lock(&lock);
   struct release *r = find(resource);
   bool ok = !r || consumer == r->token.producer || (r->status == READY && r->readers);
   if (r && ok && consumer != r->token.producer) {
      unsigned slot = 32;
      for (unsigned i = 0; i < 32; ++i) {
         if (r->consumers[i].context == consumer) { slot = i; break; }
         if (!r->consumers[i].context) slot = i;
      }
      if (slot == 32) ok = false;
      else { r->consumers[slot].context = consumer; r->consumers[slot].generation = r->token.generation; }
   }
   if (dependency && r && ok) memcpy(dependency, &r->token, sizeof(r->token));
   pthread_mutex_unlock(&lock);
   return ok;
}
void limen_image_detach(uint32_t resource, uint32_t consumer) {
   pthread_mutex_lock(&lock);
   for (struct release *r = releases; r; r = r->next)
      if (!resource || resource == r->token.resource)
         for (unsigned i = 0; i < 32; ++i)
            if (r->consumers[i].context == consumer) memset(&r->consumers[i], 0, sizeof(r->consumers[i]));
   pthread_mutex_unlock(&lock);
}
bool limen_image_submit(uint32_t consumer) {
   pthread_mutex_lock(&lock);
   bool ok = true;
   for (struct release *r = releases; r; r = r->next) {
      /* Decoder command buffers are opaque here: conservatively park all
       * producer submissions while its exported storage has a reader. */
      if (r->token.producer == consumer && r->readers) ok = false;
      for (unsigned i = 0; i < 32; ++i)
         if (r->consumers[i].context == consumer &&
             (!r->readers || r->status == PENDING || r->consumers[i].generation != r->token.generation)) ok = false;
   }
   pthread_mutex_unlock(&lock);
   return ok;
}
