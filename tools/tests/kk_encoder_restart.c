/* CPU-only lifecycle test of extracted KK production functions.
 * The Metal bridge below models load/store/resolve effects and records boundaries.
 * It does not claim Metal GPU correctness or performance.
 */
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define VKAPI_ATTR
#define VKAPI_CALL
#define VK_FROM_HANDLE(type, var, handle) struct type *var = handle
#define u_foreach_bit(i, mask) for (unsigned i = 0; i < 32; ++i) if ((mask) & (1u << i))
#define KK_MAX_MULTIVIEW_VIEW_COUNT 32
#define MESA_VK_ATTACHMENT_UNUSED UINT32_MAX
#define VK_ACCESS_2_SHADER_READ_BIT (1ull << 0)
#define VK_ACCESS_2_SHADER_SAMPLED_READ_BIT (1ull << 1)
#define VK_ACCESS_2_SHADER_STORAGE_READ_BIT (1ull << 2)
#define VK_ACCESS_2_MEMORY_READ_BIT (1ull << 3)
#define VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT (1ull << 4)
#define VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT (1ull << 5)
#define VK_ACCESS_2_SHADER_WRITE_BIT (1ull << 6)
#define VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT (1ull << 7)
#define VK_ACCESS_2_MEMORY_WRITE_BIT (1ull << 8)
#define VK_ACCESS_2_INPUT_ATTACHMENT_READ_BIT (1ull << 9)
#define VK_RESOLVE_MODE_NONE 0
#define VK_ATTACHMENT_LOAD_OP_LOAD 0
#define VK_ATTACHMENT_LOAD_OP_NONE 1
#define VK_ATTACHMENT_LOAD_OP_CLEAR 2
#define VK_ATTACHMENT_STORE_OP_STORE 0
#define VK_ATTACHMENT_STORE_OP_NONE 1
#define VK_ATTACHMENT_STORE_OP_DONT_CARE 2
#define VK_IMAGE_ASPECT_COLOR_BIT 1
#define VK_IMAGE_ASPECT_DEPTH_BIT 2
#define VK_IMAGE_ASPECT_STENCIL_BIT 4
#define MTL_STAGE_VERTEX 1
#define MTL_STAGE_FRAGMENT 2
#define MTL_STAGE_DISPATCH 4
#define MTL_STAGE_BLIT 8
#define MTL_STAGE_RESOURCE_STATE 16
#define MTL_STAGE_ALL 31
#define MTL_RENDER_STAGE_VERTEX 1
#define MTL_RENDER_STAGE_FRAGMENT 2

typedef uint64_t VkAccessFlags2;
typedef uint32_t VkImageAspectFlags;
typedef struct { VkAccessFlags2 srcAccessMask, dstAccessMask; } VkMemoryBarrier2;
typedef struct {
   uint32_t memoryBarrierCount, bufferMemoryBarrierCount, imageMemoryBarrierCount;
   const VkMemoryBarrier2 *pMemoryBarriers, *pBufferMemoryBarriers, *pImageMemoryBarriers;
} VkDependencyInfo;
enum mtl_store_action {
   MTL_STORE_ACTION_UNKNOWN, MTL_STORE_ACTION_STORE, MTL_STORE_ACTION_DONT_CARE,
   MTL_STORE_ACTION_STORE_AND_MULTISAMPLE_RESOLVE, MTL_STORE_ACTION_MULTISAMPLE_RESOLVE
};
struct encoder { bool render, ended; enum mtl_store_action action; int value; };
typedef struct encoder mtl_command_encoder;
typedef struct encoder mtl_render_encoder;
typedef struct encoder mtl_compute_encoder;
struct pass { int load, clear, samples; };
struct kk_attachment { void *iview; int resolve_mode, load_op, store_op; };
struct kk_rendering_state {
   uint32_t view_mask, samples, color_att_count, color_map[1];
   bool write_available, ds_write_available, storage_write_available;
   bool force_attachment_store, rendering_to_whole_framebuffer;
   struct kk_attachment color_att[1], depth_att, stencil_att;
};
struct kk_graphics_state {
   struct kk_rendering_state render;
   struct pass *render_pass_descriptor;
   uint32_t pipeline_sample_count;
   bool need_to_start_render_pass;
};
struct array { void *data; size_t size; };
struct kk_ts_resolve { void *heap; unsigned index; uint64_t dst_addr; };
#define util_dynarray_foreach(a, type, it) \
   for (type *it = (a)->data, *end = (a)->size ? (type *)((char *)(a)->data + (a)->size) : (a)->data; it != end; ++it)
static void util_dynarray_clear(struct array *a) { a->size = 0; }
struct kk_device { struct { struct { bool sparseBinding; } enabled_features; } vk; };
struct kk_cmd_buffer {
   struct { struct kk_graphics_state gfx; } state;
   struct { mtl_render_encoder *render; mtl_compute_encoder *compute; void *cmd_buf; } metal;
   struct array ts_resolves, ts_stage_map;
   void *argument_table;
   struct kk_device dev;
   struct encoder enc[64];
   struct pass pass;
   unsigned used, render_starts, compute_starts, ends, full_barriers, intra_barriers;
   unsigned dirty, clears, resolves, timestamp_resolves;
   int image, resolved_image;
};
typedef struct kk_cmd_buffer *VkCommandBuffer;
static struct kk_cmd_buffer *active;
static void kk_cmd_buffer_dirty_all_gfx(struct kk_cmd_buffer *c) { ++c->dirty; }
static void kk_encoder_update_debug(struct kk_cmd_buffer *c, mtl_command_encoder *e) { (void)c; (void)e; }
static void __attribute__((unused)) kk_encoder_wait_for_sparse_binds(struct kk_cmd_buffer *c, mtl_command_encoder *e) { (void)c; (void)e; }
static void mtl_set_vertex_amplification_count(mtl_render_encoder *e, uint32_t *ids, uint32_t n) { (void)e; (void)ids; (void)n; }
static void mtl_render_set_argument_table(mtl_render_encoder *e, void *table, unsigned stages) { (void)e; (void)table; (void)stages; }
static void mtl_compute_set_argument_table(mtl_compute_encoder *e, void *table) { (void)e; (void)table; }
static void mtl_render_pass_descriptor_set_default_raster_sample_count(struct pass *p, unsigned n) { p->samples = (int)n; }
static mtl_command_encoder *new_encoder(struct kk_cmd_buffer *c, bool render) {
   assert(c->used < 64);
   struct encoder *e = &c->enc[c->used++];
   *e = (struct encoder){ .render = render };
   return e;
}
static mtl_render_encoder *mtl_new_render_command_encoder_with_descriptor(void *cb, struct pass *p) {
   struct kk_cmd_buffer *c = cb;
   struct encoder *e = new_encoder(c, true);
   ++c->render_starts;
   e->value = p->load == VK_ATTACHMENT_LOAD_OP_CLEAR ? p->clear : c->image;
   c->clears += p->load == VK_ATTACHMENT_LOAD_OP_CLEAR;
   return e;
}
static mtl_compute_encoder *mtl_new_compute_command_encoder(void *cb) {
   struct kk_cmd_buffer *c = cb;
   ++c->compute_starts;
   return new_encoder(c, false);
}
static void mtl_barrier_after_stages(mtl_command_encoder *e, unsigned src, unsigned dst) {
   assert(!e->ended && src == MTL_STAGE_ALL && dst == MTL_STAGE_ALL);
   ++active->full_barriers;
}
static void mtl_barrier_after_encoder_stages(mtl_command_encoder *e, unsigned src, unsigned dst) {
   assert(!e->ended && src && dst);
   ++active->intra_barriers;
}
static void mtl_end_encoding(mtl_command_encoder *e) {
   assert(!e->ended);
   if (e->render) {
      assert(e->action != MTL_STORE_ACTION_UNKNOWN);
      if (e->action == MTL_STORE_ACTION_STORE || e->action == MTL_STORE_ACTION_STORE_AND_MULTISAMPLE_RESOLVE)
         active->image = e->value;
      if (e->action == MTL_STORE_ACTION_MULTISAMPLE_RESOLVE || e->action == MTL_STORE_ACTION_STORE_AND_MULTISAMPLE_RESOLVE) {
         active->resolved_image = e->value;
         ++active->resolves;
      }
   }
   e->ended = true;
   ++active->ends;
}
static void mtl_release(void *p) { (void)p; }
static void mtl_command_resolve_counter_heap(void *cb, void *heap, unsigned i, unsigned n, uint64_t addr) {
   (void)heap; (void)i; (void)addr; assert(n == 1); ++((struct kk_cmd_buffer *)cb)->timestamp_resolves;
}
static void flush_post_render_writes(struct kk_cmd_buffer *c) { assert(c->metal.render == NULL); }
static bool kk_attachment_do_renderpass_resolve(const struct kk_attachment *a, bool whole, VkImageAspectFlags aspect) {
   (void)aspect; return whole && a->resolve_mode != VK_RESOLVE_MODE_NONE;
}
static enum mtl_store_action vk_attachment_store_op_to_mtl_store_action(int op) {
   return op == VK_ATTACHMENT_STORE_OP_STORE ? MTL_STORE_ACTION_STORE : MTL_STORE_ACTION_DONT_CARE;
}
static void mtl_render_set_color_store_action(mtl_render_encoder *e, enum mtl_store_action action, unsigned i) { assert(i == 0); e->action = action; }
static void mtl_render_set_depth_store_action(mtl_render_encoder *e, enum mtl_store_action action) { (void)e; (void)action; }
static void mtl_render_set_stencil_store_action(mtl_render_encoder *e, enum mtl_store_action action) { (void)e; (void)action; }
void cs_end(struct kk_cmd_buffer *);
void cs_start_render(struct kk_cmd_buffer *);
mtl_render_encoder *cs_get_render(struct kk_cmd_buffer *);
void kk_apply_attachment_store_ops(struct kk_cmd_buffer *, bool);

#include "kk_encoder_restart_production.inc"

static unsigned checks, cases;
#define CHECK(x) do { ++checks; if (!(x)) { fprintf(stderr, "%s:%d: %s\n", __FILE__, __LINE__, #x); exit(1); } } while (0)
static void begin(struct kk_cmd_buffer *c, unsigned samples) {
   memset(c, 0, sizeof(*c));
   active = c;
   c->metal.cmd_buf = c;
   c->pass = (struct pass){ .load = VK_ATTACHMENT_LOAD_OP_CLEAR, .clear = 7, .samples = (int)samples };
   struct kk_graphics_state *g = &c->state.gfx;
   g->render_pass_descriptor = &c->pass;
   g->pipeline_sample_count = samples;
   g->render.samples = samples;
   g->render.color_att_count = 1;
   g->render.rendering_to_whole_framebuffer = true;
   g->render.color_att[0] = (struct kk_attachment){ .iview = c, .resolve_mode = samples > 1, .load_op = VK_ATTACHMENT_LOAD_OP_CLEAR, .store_op = VK_ATTACHMENT_STORE_OP_STORE };
   cs_start_render(c); /* Same eager first encoder and forced later LOAD as BeginRendering. */
   c->pass.load = VK_ATTACHMENT_LOAD_OP_LOAD;
}
static void finish(struct kk_cmd_buffer *c) {
   kk_apply_attachment_store_ops(c, false);
   cs_end(c);
   CHECK(!c->metal.render && !c->metal.compute);
   CHECK(c->ends == c->full_barriers);
   CHECK(c->ends == c->used);
   CHECK(c->clears == 1);
   CHECK(c->image == 7 || c->image == 12);
   if (c->state.gfx.render.samples > 1) CHECK(c->resolved_image == c->image);
}
static void barrier(struct kk_cmd_buffer *c, VkAccessFlags2 src, VkAccessFlags2 dst, unsigned kind) {
   VkMemoryBarrier2 b = { src, dst };
   VkDependencyInfo d = {0};
   if (kind == 0) { d.memoryBarrierCount = 1; d.pMemoryBarriers = &b; }
   if (kind == 1) { d.bufferMemoryBarrierCount = 1; d.pBufferMemoryBarriers = &b; }
   if (kind == 2) { d.imageMemoryBarrierCount = 1; d.pImageMemoryBarriers = &b; }
   kk_CmdPipelineBarrier2(c, &d);
}
static void draw(struct kk_cmd_buffer *c) {
   mtl_render_encoder *e = cs_get_render(c);
   CHECK(e && !e->ended);
   CHECK(!c->state.gfx.need_to_start_render_pass);
   CHECK(c->dirty > 0);
   e->value += 5;
}
/* Test the real barrier, restart, store, and end functions; only Metal is modeled. */
int main(void) {
   struct kk_cmd_buffer c;
   for (unsigned samples = 1; samples <= 4; samples *= 4) {
      for (unsigned kind = 0; kind < 3; ++kind) {
         for (unsigned n = 1; n <= 8; ++n) {
            for (unsigned next = 0; next < 3; ++next) {
               begin(&c, samples);
               for (unsigned i = 0; i < n; ++i)
                  barrier(&c, VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT, VK_ACCESS_2_SHADER_SAMPLED_READ_BIT, kind);
               CHECK(c.state.gfx.need_to_start_render_pass == !!EXPECT_DEFERRED);
               if (next == 2) {
                  cs_get_compute(&c);
                  barrier(&c, VK_ACCESS_2_SHADER_WRITE_BIT, VK_ACCESS_2_SHADER_READ_BIT, kind);
                  CHECK(c.compute_starts == 1 && c.intra_barriers == 1);
               }
               if (next) draw(&c);
               finish(&c);
               unsigned expected = EXPECT_DEFERRED ? (next ? 2 : 1) : (n + 1 + (next == 2));
               CHECK(c.render_starts == expected);
               CHECK(c.image == (next ? 12 : 7));
               ++cases;
            }
         }
      }
   }
   /* A color attachment/input attachment dependency remains in one encoder. */
   begin(&c, 1);
   barrier(&c, VK_ACCESS_2_COLOR_ATTACHMENT_WRITE_BIT, VK_ACCESS_2_INPUT_ATTACHMENT_READ_BIT, 0);
   draw(&c); finish(&c);
   CHECK(c.render_starts == 1 && c.intra_barriers == 1); ++cases;
   /* Available writes accumulate across barriers until a sampled read. */
   begin(&c, 1);
   barrier(&c, VK_ACCESS_2_SHADER_STORAGE_WRITE_BIT, 0, 0);
   barrier(&c, 0, VK_ACCESS_2_SHADER_SAMPLED_READ_BIT, 2);
   draw(&c); finish(&c);
   CHECK(c.render_starts == 2 && c.intra_barriers == 1); ++cases;
   /* Depth input attachment hazards still split. */
   begin(&c, 1); c.state.gfx.render.depth_att.iview = &c;
   barrier(&c, VK_ACCESS_2_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT, VK_ACCESS_2_INPUT_ATTACHMENT_READ_BIT, 2);
   draw(&c); finish(&c); CHECK(c.render_starts == 2); ++cases;
   /* Pending timestamp resolves survive the boundary and happen once. */
   begin(&c, 1);
   struct kk_ts_resolve resolve = { .index = 1, .dst_addr = 16 };
   c.ts_resolves = (struct array){ &resolve, sizeof(resolve) };
   barrier(&c, VK_ACCESS_2_MEMORY_WRITE_BIT, VK_ACCESS_2_MEMORY_READ_BIT, 0);
   cs_get_compute(&c); draw(&c); finish(&c);
   CHECK(c.timestamp_resolves == 1); ++cases;
   /* Clear-only rendering is not elided. */
   begin(&c, 4); finish(&c);
   CHECK(c.render_starts == 1 && c.resolves == 1 && c.resolved_image == 7); ++cases;
   printf("{\"mode\":\"%s\",\"cases\":%u,\"checks\":%u,\"result\":\"pass\"}\n",
          EXPECT_DEFERRED ? "deferred" : "baseline", cases, checks);
   return 0;
}
