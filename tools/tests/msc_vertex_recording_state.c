/* SPDX-License-Identifier: MIT
 * Assisted-by: LLM
 *
 * CPU state control for the actual kk_msc_vertex.h. The production header,
 * including its NIR lowering, is compiled unchanged. A second, exact preimage
 * CPU helper supplies the sensitive upload-count control. Mesa formats, VMA,
 * dynarray, NIR and descriptor structs are real; device/command storage and
 * pool uploads are isolated stand-ins. There is no Metal/Vulkan device.
 */
#include <assert.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "compiler/nir/nir_builder.h"
#include "compiler/glsl_types.h"
#include "microsoft/spirv_to_dxil/spirv_to_dxil.h"
#include "util/u_debug.h"
#include "util/u_dynarray.h"
#include "vk_format.h"
#include "vk_graphics_state.h"
#include "kk_private.h"
#include "kk_msc.h"

#define KK_MAX_ATTRIBS 32
#define KK_MAX_VBUFS 32
#define MSC_SLOTS (1024 * 1024)
#define TEST_SLOTS 4096
#define MAX_UPLOADS 256
#define MAX_REGIONS 512

struct msc_allocation { uint32_t base, count; };
struct kk_device { struct kk_msc_device *msc; };
struct kk_shader { struct { struct { uint32_t attribs_read; } vs; } info; };
struct test_vk_cmd {
   struct vk_dynamic_graphics_state dynamic_graphics_state;
   VkResult error;
};
struct kk_cmd_buffer {
   struct test_vk_cmd vk;
   struct { struct { struct { struct kk_addr_range addr_range[KK_MAX_VBUFS]; } vb; } gfx; } state;
   union { void *msc_vertex_snapshot; void *old_msc_vertex_snapshot; };
   struct util_dynarray msc_allocations;
   struct kk_device *test_device;
   struct { void *cpu; size_t bytes; } test_uploads[MAX_UPLOADS];
   unsigned test_upload_count, test_upload_attempts;
   size_t test_upload_bytes;
};

static unsigned checks, cases;
static bool fail_snapshot, fail_tracking, fail_upload;

#define CHECK(x) do { checks++; if (!(x)) { \
   fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #x); exit(1); \
} } while (0)

static struct kk_device *
fixture_cmd_device(struct kk_cmd_buffer *cmd)
{
   return cmd->test_device;
}

static void
fixture_set_error(struct test_vk_cmd *cmd, VkResult error)
{
   if (cmd->error == VK_SUCCESS)
      cmd->error = error;
}

static void *
fixture_calloc(size_t n, size_t size)
{
   if (fail_snapshot) {
      fail_snapshot = false;
      return NULL;
   }
   return calloc(n, size);
}

static void *
fixture_dynarray_grow(struct util_dynarray *array, unsigned n, size_t size)
{
   if (fail_tracking) {
      fail_tracking = false;
      return NULL;
   }
   return util_dynarray_grow_bytes(array, n, size);
}

static struct kk_ptr
fixture_pool_upload(struct kk_cmd_buffer *cmd, const void *data, size_t bytes,
                    unsigned alignment)
{
   cmd->test_upload_attempts++;
   if (fail_upload) {
      fail_upload = false;
      fixture_set_error(&cmd->vk, VK_ERROR_OUT_OF_DEVICE_MEMORY);
      return (struct kk_ptr){0};
   }
   CHECK(cmd->test_upload_count < MAX_UPLOADS);
   void *p = NULL;
   CHECK(posix_memalign(&p, alignment, bytes) == 0);
   memcpy(p, data, bytes);
   unsigned i = cmd->test_upload_count++;
   cmd->test_uploads[i].cpu = p;
   cmd->test_uploads[i].bytes = bytes;
   cmd->test_upload_bytes += bytes;
   return (struct kk_ptr){.cpu = p, .gpu = (uintptr_t)p};
}

#define kk_cmd_buffer_device fixture_cmd_device
#define vk_command_buffer_set_error fixture_set_error
#define kk_pool_upload fixture_pool_upload
#define calloc fixture_calloc
#define util_dynarray_grow_bytes fixture_dynarray_grow
#include "msc_vertex_recording_current.h"

/* Compile the exact preimage CPU helper in a separate symbol namespace. */
#undef KK_MSC_VERTEX_H
#define msc_vertex_kind old_msc_vertex_kind
#define MSC_VERTEX_UINT OLD_MSC_VERTEX_UINT
#define MSC_VERTEX_SINT OLD_MSC_VERTEX_SINT
#define MSC_VERTEX_FLOAT32 OLD_MSC_VERTEX_FLOAT32
#define MSC_VERTEX_FLOAT16 OLD_MSC_VERTEX_FLOAT16
#define MSC_VERTEX_UFLOAT OLD_MSC_VERTEX_UFLOAT
#define MSC_VERTEX_UNORM OLD_MSC_VERTEX_UNORM
#define MSC_VERTEX_SNORM OLD_MSC_VERTEX_SNORM
#define MSC_VERTEX_CONSTANT OLD_MSC_VERTEX_CONSTANT
#define msc_vertex_channel old_msc_vertex_channel
#define msc_vertex_attribute old_msc_vertex_attribute
#define msc_vertex_snapshot old_msc_vertex_snapshot
#define msc_vertex_format_channels old_msc_vertex_format_channels
#define msc_vertex_metadata old_msc_vertex_metadata
#include "msc_vertex_recording_preimage_cpu.h"
#undef msc_vertex_kind
#undef MSC_VERTEX_UINT
#undef MSC_VERTEX_SINT
#undef MSC_VERTEX_FLOAT32
#undef MSC_VERTEX_FLOAT16
#undef MSC_VERTEX_UFLOAT
#undef MSC_VERTEX_UNORM
#undef MSC_VERTEX_SNORM
#undef MSC_VERTEX_CONSTANT
#undef msc_vertex_channel
#undef msc_vertex_attribute
#undef msc_vertex_snapshot
#undef msc_vertex_format_channels
#undef msc_vertex_metadata
#undef calloc
#undef util_dynarray_grow_bytes

/* Address snapshots are outside this fixture; execute the retained production
 * release function with that one unrelated callback empty. */
static void
msc_address_release_cmd_locked(struct kk_device *dev, struct kk_cmd_buffer *cmd)
{
   (void)dev;
   (void)cmd;
}
#define kk_msc_release_cmd fixture_release_cmd
#include "msc_vertex_recording_release.h"
#undef kk_msc_release_cmd
#undef kk_cmd_buffer_device
#undef vk_command_buffer_set_error
#undef kk_pool_upload

struct fixture {
   struct kk_cmd_buffer cmd;
   struct kk_device dev;
   struct kk_msc_device msc;
   struct kk_bo heap;
   struct vk_vertex_input_state vi;
   struct kk_shader shader;
};

struct region { const void *address; size_t size; void *saved; };
struct frozen { unsigned count; struct region regions[MAX_REGIONS]; };

static void
add_region(struct frozen *f, const void *address, size_t size)
{
   CHECK(f->count < MAX_REGIONS);
   struct region *r = &f->regions[f->count++];
   *r = (struct region){address, size, malloc(size)};
   CHECK(r->saved);
   memcpy(r->saved, address, size);
}

static void
freeze(struct fixture *f, struct frozen *saved)
{
   memset(saved, 0, sizeof(*saved));
   util_dynarray_foreach(&f->cmd.msc_allocations, struct msc_allocation, a)
      add_region(saved, (struct kk_msc_entry *)f->heap.cpu + a->base,
                 a->count * sizeof(struct kk_msc_entry));
   for (unsigned i = 0; i < f->cmd.test_upload_count; i++)
      add_region(saved, f->cmd.test_uploads[i].cpu, f->cmd.test_uploads[i].bytes);
}

static void
check_frozen(struct frozen *saved)
{
   for (unsigned i = 0; i < saved->count; i++) {
      struct region *r = &saved->regions[i];
      CHECK(memcmp(r->address, r->saved, r->size) == 0);
      free(r->saved);
   }
   saved->count = 0;
}

static void
init_fixture(struct fixture *f)
{
   memset(f, 0, sizeof(*f));
   CHECK(posix_memalign(&f->heap.cpu, 16,
                       TEST_SLOTS * sizeof(struct kk_msc_entry)) == 0);
   memset(f->heap.cpu, 0, TEST_SLOTS * sizeof(struct kk_msc_entry));
   f->heap.gpu = (uintptr_t)f->heap.cpu;
   f->heap.size_B = TEST_SLOTS * sizeof(struct kk_msc_entry);
   f->msc.heap = &f->heap;
   simple_mtx_init(&f->msc.lock, mtx_plain);
   util_vma_heap_init(&f->msc.slots, 1, TEST_SLOTS - 1);
   f->dev.msc = &f->msc;
   f->cmd.test_device = &f->dev;
   util_dynarray_init(&f->cmd.msc_allocations, NULL);
   f->cmd.vk.dynamic_graphics_state.vi = &f->vi;
   f->vi.attributes_valid = 1;
   f->vi.bindings_valid = BITFIELD_BIT(3);
   f->vi.attributes[0] = (struct vk_vertex_attribute_state){
      .binding = 3, .format = VK_FORMAT_R32G32B32A32_SFLOAT, .offset = 0,
   };
   f->vi.bindings[3] = (struct vk_vertex_binding_state){
      .stride = 16, .divisor = 1, .input_rate = VK_VERTEX_INPUT_RATE_VERTEX,
   };
   f->cmd.vk.dynamic_graphics_state.vi_binding_strides[3] = 16;
   f->cmd.state.gfx.vb.addr_range[3] =
      (struct kk_addr_range){UINT64_C(0x123450000), 64};
   f->shader.info.vs.attribs_read = 1;
}

static void
reset_fixture(struct fixture *f)
{
   fixture_release_cmd(&f->cmd);
   CHECK(f->cmd.msc_vertex_snapshot == NULL);
   CHECK(f->cmd.msc_allocations.size == 0);
   CHECK(f->msc.slots.free_size == TEST_SLOTS - 1);
   for (unsigned i = 0; i < f->cmd.test_upload_count; i++)
      free(f->cmd.test_uploads[i].cpu);
   f->cmd.test_upload_count = f->cmd.test_upload_attempts = 0;
   f->cmd.test_upload_bytes = 0;
   f->cmd.vk.error = VK_SUCCESS;
}

static void
finish_fixture(struct fixture *f)
{
   reset_fixture(f);
   util_dynarray_fini(&f->cmd.msc_allocations);
   util_vma_heap_finish(&f->msc.slots);
   simple_mtx_destroy(&f->msc.lock);
   free(f->heap.cpu);
}

static uint32_t
record(struct fixture *f, bool old)
{
   struct frozen saved;
   freeze(f, &saved);
   uint32_t index = UINT32_MAX;
   bool ok = old ? old_msc_vertex_metadata(&f->cmd, &f->shader, &index) :
                   msc_vertex_metadata(&f->cmd, &f->shader, &index);
   CHECK(ok && f->cmd.vk.error == VK_SUCCESS);
   check_frozen(&saved);
   return index;
}

struct decoded {
   uint32_t heap_base, offset, stride, divisor, format_size, instanced;
   uint64_t size;
   unsigned char channels[64];
};

static struct decoded
decode(struct fixture *f, bool old, uint32_t index, unsigned location)
{
   struct kk_msc_entry *heap = f->heap.cpu;
   struct decoded out = {0};
   if (old) {
      struct old_msc_vertex_attribute *a =
         (void *)(uintptr_t)heap[index].address;
      out = (struct decoded){.heap_base = a[location].heap_base,
         .offset = a[location].offset, .stride = a[location].stride,
         .divisor = a[location].divisor, .format_size = a[location].format_size,
         .instanced = a[location].instanced,
         .size = (uint64_t)a[location].size_lo | ((uint64_t)a[location].size_hi << 32)};
      memcpy(out.channels, a[location].channel, sizeof(out.channels));
   } else {
      struct msc_vertex_draw *draw = (void *)(uintptr_t)heap[index].address;
      CHECK((heap[index].address & 15) == 0);
      CHECK(draw->reserved[0] == 0 && draw->reserved[1] == 0 && draw->reserved[2] == 0);
      CHECK(memcmp(&draw->bindings[0], &(struct msc_vertex_binding){0},
                   sizeof(struct msc_vertex_binding)) == 0);
      struct msc_vertex_attribute *a =
         (void *)(uintptr_t)heap[draw->layout_index].address;
      struct msc_vertex_binding *binding = &draw->bindings[a[location].binding];
      CHECK(heap[index].metadata >= sizeof(*draw) +
            (a[location].binding + 1) * sizeof(*binding));
      out = (struct decoded){.heap_base = binding->heap_base,
         .offset = a[location].offset + binding->offset,
         .stride = a[location].stride, .divisor = a[location].divisor,
         .format_size = a[location].format_size, .instanced = a[location].instanced,
         .size = (uint64_t)binding->size_lo | ((uint64_t)binding->size_hi << 32)};
      memcpy(out.channels, a[location].channel, sizeof(out.channels));
   }
   return out;
}

static void
compare(struct fixture *now, uint32_t ni, struct fixture *old, uint32_t oi)
{
   u_foreach_bit(location, now->shader.info.vs.attribs_read) {
      struct decoded a = decode(now, false, ni, location);
      struct decoded b = decode(old, true, oi, location);
      CHECK(!!a.heap_base == !!b.heap_base);
      CHECK(a.offset == b.offset && a.stride == b.stride && a.divisor == b.divisor);
      CHECK(a.size == b.size && a.format_size == b.format_size &&
            a.instanced == b.instanced);
      CHECK(memcmp(a.channels, b.channels, sizeof(a.channels)) == 0);
      if (a.heap_base) {
         unsigned n = (a.size + 3) / MSC_VERTEX_CHUNK_SIZE +
                      (((a.size + 3) & ~UINT64_C(3)) % MSC_VERTEX_CHUNK_SIZE != 0);
         /* Compare every captured raw descriptor, including high addresses. */
         CHECK(memcmp((struct kk_msc_entry *)now->heap.cpu + a.heap_base,
                      (struct kk_msc_entry *)old->heap.cpu + b.heap_base,
                      n * sizeof(struct kk_msc_entry)) == 0);
      }
      const struct vk_vertex_attribute_state *attr = &now->vi.attributes[location];
      const struct kk_addr_range *range = &now->cmd.state.gfx.vb.addr_range[attr->binding];
      for (unsigned element = 0; element < 6; element++) {
         uint64_t offset = (uint64_t)element * a.stride + a.offset;
         bool encoded_valid = a.heap_base && a.size >= a.format_size &&
                              offset <= a.size - a.format_size;
         uint64_t relative = (uint64_t)element * a.stride + attr->offset;
         bool expected = (now->vi.attributes_valid & BITFIELD_BIT(location)) &&
                         range->addr && range->range >= a.format_size &&
                         relative <= range->range - a.format_size;
         CHECK(encoded_valid == expected);
      }
   }
}

static void
sync_inputs(struct fixture *to, const struct fixture *from)
{
   to->vi = from->vi;
   memcpy(to->cmd.vk.dynamic_graphics_state.vi_binding_strides,
          from->cmd.vk.dynamic_graphics_state.vi_binding_strides,
          sizeof(to->cmd.vk.dynamic_graphics_state.vi_binding_strides));
   memcpy(to->cmd.state.gfx.vb.addr_range, from->cmd.state.gfx.vb.addr_range,
          sizeof(to->cmd.state.gfx.vb.addr_range));
   to->shader = from->shader;
}

static void
record_pair(struct fixture *now, struct fixture *old)
{
   sync_inputs(old, now);
   uint32_t ni = record(now, false), oi = record(old, true);
   compare(now, ni, old, oi);
}

static void
test_offsets_and_ranges(void)
{
   struct fixture now, old;
   init_fixture(&now);
   init_fixture(&old);
   record_pair(&now, &old);
   CHECK(((struct msc_allocation *)now.cmd.msc_allocations.data)[0].count == 6);
   CHECK(((struct msc_allocation *)old.cmd.msc_allocations.data)[0].count == 2);
   uint32_t layout = ((struct msc_vertex_snapshot *)now.cmd.msc_vertex_snapshot)->layout_index;
   for (unsigned i = 1; i <= 16; i++) {
      now.cmd.state.gfx.vb.addr_range[3].addr = UINT64_C(0x123450000) + 16 * i;
      record_pair(&now, &old);
      CHECK(now.cmd.test_upload_count == 1);
      CHECK(((struct msc_allocation *)now.cmd.msc_allocations.data)[i].count == 5);
      CHECK(((struct msc_vertex_snapshot *)now.cmd.msc_vertex_snapshot)->layout_index == layout);
   }
   CHECK(old.cmd.test_upload_count == 17);
   CHECK(now.cmd.test_upload_bytes == 3072 && old.cmd.test_upload_bytes == 17 * 3072);
   unsigned allocations = now.cmd.msc_allocations.size;
   uint32_t stable = record(&now, false);
   CHECK(record(&now, false) == stable);
   CHECK(now.cmd.msc_allocations.size == allocations && now.cmd.test_upload_count == 1);
   printf("offset_control changed_binds=16 before_uploads=%u after_uploads=%u before_bytes=%zu after_bytes=%zu\n",
          old.cmd.test_upload_count, now.cmd.test_upload_count,
          old.cmd.test_upload_bytes, now.cmd.test_upload_bytes);
   const uint64_t sizes[] = {48, 15, 16, 0, 64, (UINT64_C(1) << 31) - 4,
      (UINT64_C(1) << 31) + 16, (UINT64_C(1) << 32) + 16};
   for (unsigned i = 0; i < ARRAY_SIZE(sizes); i++) {
      now.cmd.state.gfx.vb.addr_range[3].range = sizes[i];
      record_pair(&now, &old);
      CHECK(now.cmd.test_upload_count == 1);
   }
   now.cmd.state.gfx.vb.addr_range[3] = (struct kk_addr_range){0, 64};
   record_pair(&now, &old);
   now.cmd.state.gfx.vb.addr_range[3] =
      (struct kk_addr_range){UINT64_C(0xf123450000), 64};
   record_pair(&now, &old);
   CHECK(now.cmd.test_upload_count == 1);
   /* A reset reclaims descriptor slots and requires a new layout upload. */
   reset_fixture(&now);
   record(&now, false);
   CHECK(now.cmd.test_upload_count == 1);
   finish_fixture(&now);
   finish_fixture(&old);
   cases++;
}

static void
test_layout_changes(void)
{
   struct fixture now, old;
   init_fixture(&now);
   init_fixture(&old);
   record_pair(&now, &old);
   unsigned expected = 1;
#define CHANGED() do { record_pair(&now, &old); CHECK(now.cmd.test_upload_count == ++expected); } while (0)
   now.cmd.vk.dynamic_graphics_state.vi_binding_strides[3] = 32;
   CHANGED();
   now.vi.attributes[0].offset = 8;
   CHANGED();
   now.vi.bindings[3].input_rate = VK_VERTEX_INPUT_RATE_INSTANCE;
   CHANGED();
   now.vi.bindings[3].divisor = 0;
   CHANGED();
   now.vi.bindings[3].divisor = 3;
   CHANGED();
   now.vi.attributes[0].binding = 7;
   now.vi.bindings_valid |= BITFIELD_BIT(7);
   now.vi.bindings[7] = now.vi.bindings[3];
   now.cmd.vk.dynamic_graphics_state.vi_binding_strides[7] = 16;
   now.cmd.state.gfx.vb.addr_range[7] =
      (struct kk_addr_range){UINT64_C(0xf0000000), 64};
   CHANGED();
   now.shader.info.vs.attribs_read |= BITFIELD_BIT(5); /* Missing attribute defaults. */
   CHANGED();
   uint32_t index = record(&now, false);
   struct decoded missing = decode(&now, false, index, 5);
   CHECK(missing.heap_base == 0 && missing.size == 0 && missing.format_size == 0);
   const struct msc_vertex_channel *channels = (const void *)missing.channels;
   for (unsigned i = 0; i < 4; i++)
      CHECK(channels[i].encoding == (MSC_VERTEX_CONSTANT << 16) &&
            channels[i].constant == (i == 3));
   /* Real format tables exercise format/default conversion metadata. */
   const VkFormat formats[] = {
      VK_FORMAT_R8_UNORM, VK_FORMAT_R8_SNORM, VK_FORMAT_R8_UINT, VK_FORMAT_R8_SINT,
      VK_FORMAT_R16_UNORM, VK_FORMAT_R16_SNORM, VK_FORMAT_R16_SFLOAT,
      VK_FORMAT_R32_UINT, VK_FORMAT_R32_SINT, VK_FORMAT_R32G32_SFLOAT,
      VK_FORMAT_A2B10G10R10_UNORM_PACK32, VK_FORMAT_B10G11R11_UFLOAT_PACK32,
   };
   for (unsigned i = 0; i < ARRAY_SIZE(formats); i++) {
      now.vi.attributes[0].format = formats[i];
      now.vi.attributes[0].offset = 0;
      unsigned alignment = i < 4 ? 1 : i < 7 ? 2 : 4;
      unsigned format_size = vk_format_get_blocksize(formats[i]);
      now.cmd.state.gfx.vb.addr_range[7] = (struct kk_addr_range){
         UINT64_C(0x123456000) + alignment, MAX2(1, format_size - 1)};
      CHANGED();
      /* Legal component alignment, including logical 8/16-bit tails. */
      now.cmd.state.gfx.vb.addr_range[7].addr += alignment;
      now.cmd.state.gfx.vb.addr_range[7].range = format_size;
      record_pair(&now, &old);
      CHECK(now.cmd.test_upload_count == expected);
   }
#undef CHANGED
   finish_fixture(&now);
   finish_fixture(&old);
   cases++;
}

static void
test_all_bindings(void)
{
   struct fixture now, old;
   init_fixture(&now);
   init_fixture(&old);
   now.shader.info.vs.attribs_read = now.vi.attributes_valid = UINT32_MAX;
   now.vi.bindings_valid = UINT32_MAX;
   for (unsigned i = 0; i < 32; i++) {
      now.vi.attributes[i] = (struct vk_vertex_attribute_state){
         .binding = i, .format = VK_FORMAT_R32G32B32A32_SFLOAT, .offset = 0};
      now.vi.bindings[i] = (struct vk_vertex_binding_state){.stride = 16, .divisor = 1};
      now.cmd.vk.dynamic_graphics_state.vi_binding_strides[i] = 16;
      now.cmd.state.gfx.vb.addr_range[i] =
         (struct kk_addr_range){UINT64_C(0xf123450000) + i * 256, i ? 64 : 0};
   }
   record_pair(&now, &old);
   for (unsigned i = 0; i < 32; i++)
      now.cmd.state.gfx.vb.addr_range[i].addr += 16;
   record_pair(&now, &old);
   CHECK(now.cmd.test_upload_count == 1);
   finish_fixture(&now);
   finish_fixture(&old);
   cases++;
}

static void
test_failure(struct fixture *f, VkResult expected)
{
   struct frozen saved;
   freeze(f, &saved);
   struct msc_vertex_snapshot before = *(struct msc_vertex_snapshot *)f->cmd.msc_vertex_snapshot;
   uint64_t free_before = f->msc.slots.free_size;
   unsigned tracked = f->cmd.msc_allocations.size;
   uint32_t index = UINT32_MAX;
   fprintf(stderr, "failure_control expected=%d range=%" PRIu64 " saved_range=%" PRIu64
           " offset=%u saved_offset=%u binding=%u format=%u free_slots=%" PRIu64
           " inject_upload=%u inject_tracking=%u\n", expected,
           f->cmd.state.gfx.vb.addr_range[3].range, before.ranges[3].range,
           f->vi.attributes[0].offset, before.vi.attributes[0].offset,
           f->vi.attributes[0].binding, f->vi.attributes[0].format, free_before,
           fail_upload, fail_tracking);
   CHECK(!msc_vertex_metadata(&f->cmd, &f->shader, &index));
   CHECK(index == 0 && f->cmd.vk.error == expected);
   CHECK(memcmp(&before, f->cmd.msc_vertex_snapshot, sizeof(before)) == 0);
   CHECK(f->msc.slots.free_size == free_before);
   CHECK(f->cmd.msc_allocations.size == tracked);
   check_frozen(&saved);
   f->cmd.vk.error = VK_SUCCESS;
}

static void
test_failures(void)
{
   struct fixture f;
   init_fixture(&f);
   uint32_t index = UINT32_MAX;
   f.shader.info.vs.attribs_read = 0;
   CHECK(msc_vertex_metadata(&f.cmd, &f.shader, &index) && index == 0);
   CHECK(!f.cmd.msc_vertex_snapshot && f.cmd.msc_allocations.size == 0 &&
         f.cmd.test_upload_attempts == 0);
   f.shader.info.vs.attribs_read = 1;
   fail_snapshot = true;
   CHECK(!msc_vertex_metadata(&f.cmd, &f.shader, &index));
   CHECK(index == 0 && f.cmd.vk.error == VK_ERROR_OUT_OF_HOST_MEMORY);
   CHECK(!f.cmd.msc_vertex_snapshot && f.cmd.msc_allocations.size == 0);
   f.cmd.vk.error = VK_SUCCESS;
   record(&f, false);
   f.vi.attributes[0].offset = 4;
   fail_upload = true;
   test_failure(&f, VK_ERROR_OUT_OF_DEVICE_MEMORY);
   record(&f, false);
   f.cmd.state.gfx.vb.addr_range[3].range = 48;
   fail_tracking = true;
   test_failure(&f, VK_ERROR_OUT_OF_HOST_MEMORY);
   record(&f, false);
   /* Exhaust the real VMA heap, including any alignment holes. */
   struct msc_allocation held[32];
   unsigned held_count = 0;
   uint64_t n;
   while ((n = util_vma_heap_get_max_free_continuous_size(&f.msc.slots))) {
      CHECK(held_count < ARRAY_SIZE(held));
      uint64_t base = util_vma_heap_alloc(&f.msc.slots, n, 1);
      CHECK(base);
      held[held_count++] = (struct msc_allocation){base, n};
   }
   f.cmd.state.gfx.vb.addr_range[3].range = 64;
   test_failure(&f, VK_ERROR_OUT_OF_DEVICE_MEMORY);
   for (unsigned i = 0; i < held_count; i++)
      util_vma_heap_free(&f.msc.slots, held[i].base, held[i].count);
   record(&f, false);
   const uint64_t oversized[] = {UINT64_MAX, UINT64_MAX - 3,
                                (uint64_t)MSC_SLOTS * MSC_VERTEX_CHUNK_SIZE};
   for (unsigned i = 0; i < ARRAY_SIZE(oversized); i++) {
      f.cmd.state.gfx.vb.addr_range[3].range = oversized[i];
      test_failure(&f, VK_ERROR_OUT_OF_DEVICE_MEMORY);
   }
   f.cmd.state.gfx.vb.addr_range[3].range = 64;
   f.vi.attributes[0].binding = 32;
   test_failure(&f, VK_ERROR_UNKNOWN);
   f.vi.attributes[0].binding = 3;
   record(&f, false);
   finish_fixture(&f);
   cases++;
}

/* The old ceil expression wraps to zero at this boundary. Both executions
 * allocate a fixed 96 KiB test heap; the address/range is never dereferenced. */
static void
test_overflow_control(void)
{
   struct fixture now, old;
   init_fixture(&now);
   init_fixture(&old);
   now.cmd.state.gfx.vb.addr_range[3].range = UINT64_MAX - 3;
   sync_inputs(&old, &now);
   uint32_t old_index = 0, new_index = UINT32_MAX;
   bool old_ok = old_msc_vertex_metadata(&old.cmd, &old.shader, &old_index);
   bool new_ok = msc_vertex_metadata(&now.cmd, &now.shader, &new_index);
   CHECK(old_ok && old_index && old.cmd.vk.error == VK_SUCCESS);
   CHECK(((struct msc_allocation *)old.cmd.msc_allocations.data)[0].count == 1);
   CHECK(!new_ok && new_index == 0 && now.cmd.vk.error == VK_ERROR_OUT_OF_DEVICE_MEMORY);
   CHECK(now.cmd.test_upload_count == 0 && now.cmd.msc_allocations.size == 0);
   printf("overflow_control before=incorrect-success-with-zero-chunks after=bounded-error fixed_heap_bytes=%zu\n",
          TEST_SLOTS * sizeof(struct kk_msc_entry));
   finish_fixture(&now);
   finish_fixture(&old);
   cases++;
}

/* Diagnostic parity only: VK_FORMAT_UNDEFINED lacks this driver's advertised
 * VERTEX_BUFFER feature (VUID 00623). Mesa's PIPE_FORMAT_NONE description is an
 * 8-bit placeholder. No valid Vulkan format-support conclusion follows. */
static void
test_undefined_format_outside_contract(void)
{
   struct fixture now, old;
   init_fixture(&now);
   init_fixture(&old);
   CHECK(vk_format_to_pipe_format(VK_FORMAT_UNDEFINED) == PIPE_FORMAT_NONE);
   now.vi.attributes[0].format = VK_FORMAT_UNDEFINED;
   record_pair(&now, &old);
   uint32_t ni = record(&now, false), oi = record(&old, true);
   CHECK(decode(&now, false, ni, 0).format_size == 1);
   CHECK(decode(&old, true, oi, 0).format_size == 1);
   printf("outside_contract format=VK_FORMAT_UNDEFINED old=accepted-placeholder new=accepted-placeholder vertex_support_claim=none\n");
   finish_fixture(&now);
   finish_fixture(&old);
   cases++;
}

static void
test_nir_lowering(void)
{
   static const nir_shader_compiler_options options = {0};
   glsl_type_singleton_init_or_ref();
   for (unsigned bits = 16; bits <= 32; bits += 16) {
      nir_builder b = nir_builder_init_simple_shader(MESA_SHADER_VERTEX, &options,
                                                     "msc vertex snapshot control");
      nir_def *value = nir_load_input(&b, 4, bits, nir_imm_int(&b, 0),
                                     .base = 0, .dest_type = nir_type_float | bits);
      nir_store_output(&b, value, nir_imm_int(&b, 0),
                       .base = VARYING_SLOT_POS, .src_type = nir_type_float | bits);
      msc_lower_vertex_inputs(b.shader);
      nir_validate_shader(b.shader, "MSC split vertex metadata");
      unsigned inputs = 0, raw_loads = 0, descriptors = 0;
      nir_foreach_function_impl(impl, b.shader) {
         nir_foreach_block(block, impl) {
            nir_foreach_instr(instr, block) {
               if (instr->type != nir_instr_type_intrinsic)
                  continue;
               nir_intrinsic_instr *intr = nir_instr_as_intrinsic(instr);
               inputs += intr->intrinsic == nir_intrinsic_load_input;
               raw_loads += intr->intrinsic == nir_intrinsic_load_ssbo;
               descriptors += intr->intrinsic == nir_intrinsic_load_vulkan_descriptor;
               if (intr->intrinsic == nir_intrinsic_load_ssbo) {
                  bool guarded = false;
                  for (nir_cf_node *node = block->cf_node.parent; node; node = node->parent)
                     guarded |= node->type == nir_cf_node_if;
                  CHECK(guarded);
               }
            }
         }
      }
      CHECK(inputs == 0 && raw_loads == 4 && descriptors >= 7);
      ralloc_free(b.shader);
   }
   glsl_type_singleton_decref();
   cases++;
}

int
main(void)
{
   test_offsets_and_ranges();
   test_layout_changes();
   test_all_bindings();
   test_failures();
   test_overflow_control();
   test_undefined_format_outside_contract();
   test_nir_lowering();
   printf("PASS cases=%u checks=%u gpu_submissions=0 converter_calls=0 timing_claim=none\n",
          cases, checks);
   return 0;
}
