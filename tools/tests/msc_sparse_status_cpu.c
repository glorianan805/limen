/* CPU shape/geometry controls for the actual private 0104 helpers.
 * Generated adapter headers contain unchanged production functions; no Metal
 * or Vulkan loader is linked or called. Assisted-by: LLM. SPDX-License-Identifier: MIT
 */
#include <assert.h>
#include <inttypes.h>
#include <stdio.h>
#include <string.h>
#include "nir_builder.h"
#include "compiler/glsl_types.h"

#define MSC_MIN_LOD_SLOT 1
#include "msc_sparse_address_helper.h"
#define KK_MSC_SPARSE_WITH_NIR
#include "kk_msc_sparse.h"

static unsigned checks, cases;
#define CHECK(x) do { ++checks; if (!(x)) { fprintf(stderr, "%s:%d: %s\n", __FILE__, __LINE__, #x); return false; } } while (0)

static bool
metadata_controls(void)
{
   const uint32_t pages[] = {0, 1, 63, 64, 4095, 4096, KK_MSC_SPARSE_MAX_PAGES - 1};
   const uint32_t shifts[] = {12, 14, 16};
   const uint32_t slots[] = {4, (1u << 20) - 1};
   for (unsigned p = 0; p < sizeof(pages)/sizeof(pages[0]); ++p) {
      for (unsigned s = 0; s < sizeof(shifts)/sizeof(shifts[0]); ++s) {
         for (unsigned i = 0; i < sizeof(slots)/sizeof(slots[0]); ++i) {
            uint64_t encoded = 0;
            CHECK(kk_msc_sparse_texel_pack(slots[i], pages[p],
               KK_MSC_SPARSE_MAX_PAGES - 1, shifts[s], &encoded));
            CHECK((uint32_t)(encoded >> 32) == pages[p]);
            CHECK(((uint32_t)encoded & 0x00ffffffu) == slots[i]);
            CHECK(((uint32_t)encoded >> 24) == shifts[s]);
            ++cases;
         }
      }
   }
   const struct { uint32_t slot; uint64_t first, last; uint32_t shift; } invalid[] = {
      {0,0,0,16}, {1u << 24,0,0,16}, {4,2,1,16},
      {4,0,KK_MSC_SPARSE_MAX_PAGES,16}, {4,0,0,11}, {4,0,0,17},
      {4,UINT64_MAX,UINT64_MAX,16}, {4,0,UINT64_MAX,16},
   };
   for (unsigned i = 0; i < sizeof(invalid)/sizeof(invalid[0]); ++i) {
      uint64_t encoded = UINT64_C(0xd00dd00dd00dd00d);
      CHECK(!kk_msc_sparse_texel_pack(invalid[i].slot, invalid[i].first,
         invalid[i].last, invalid[i].shift, &encoded));
      CHECK(encoded == UINT64_C(0xd00dd00dd00dd00d));
      ++cases;
   }
   const struct { uint64_t page; uint32_t x, y, layer; } coordinates[] = {
      {0,0,0,0}, {1,1,0,0}, {63,63,0,0}, {64,0,1,0},
      {4095,63,63,0}, {4096,0,0,1}, {4097,1,0,1},
      {KK_MSC_SPARSE_MAX_PAGES - 1,63,63,2047},
   };
   for (unsigned i = 0; i < sizeof(coordinates)/sizeof(coordinates[0]); ++i) {
      uint32_t x, y, layer;
      kk_msc_sparse_page_tile(coordinates[i].page, &x, &y, &layer);
      CHECK(x == coordinates[i].x);
      CHECK(y == coordinates[i].y);
      CHECK(layer == coordinates[i].layer);
      ++cases;
   }
   return true;
}

static bool
nir_control(bool storage, bool image, bool short_result)
{
   nir_shader_compiler_options options = {0};
   nir_builder b = nir_builder_init_simple_shader(MESA_SHADER_COMPUTE, &options,
                                                 "msc_sparse_status_cpu");
   b.shader->info.workgroup_size[0] = 1;
   b.shader->info.workgroup_size[1] = 1;
   b.shader->info.workgroup_size[2] = 1;
   nir_def *result;
   if (storage) {
      nir_def *zero = nir_imm_int(&b, 0);
      result = nir_bindless_image_sparse_load(&b, 5, 32, nir_imm_int(&b, 17),
         nir_vec4(&b, nir_imm_int(&b, 16383), zero, zero, zero), zero, zero,
         .image_dim = image ? GLSL_SAMPLER_DIM_2D : GLSL_SAMPLER_DIM_BUF,
         .dest_type = nir_type_uint32, .format = PIPE_FORMAT_R32_UINT,
         .access = ACCESS_NON_WRITEABLE);
   } else {
      nir_tex_instr *tex = nir_tex_instr_create(b.shader, image ? 3 : 2);
      tex->op = nir_texop_txf;
      tex->sampler_dim = image ? GLSL_SAMPLER_DIM_2D : GLSL_SAMPLER_DIM_BUF;
      tex->is_sparse = true;
      tex->dest_type = nir_type_uint32;
      tex->coord_components = image ? 2 : 1;
      tex->src[0] = nir_tex_src_for_ssa(nir_tex_src_texture_handle, nir_imm_int(&b, 17));
      tex->src[1] = nir_tex_src_for_ssa(nir_tex_src_coord,
         image ? nir_imm_ivec2(&b, 1, 1) : nir_imm_int(&b, 16383));
      if (image)
         tex->src[2] = nir_tex_src_for_ssa(nir_tex_src_lod, nir_imm_int(&b, 0));
      nir_def_init(&tex->instr, &tex->def, 5, 32);
      nir_builder_instr_insert(&b, &tex->instr);
      result = &tex->def;
   }
   if (short_result) {
      result->bit_size = 16;
      CHECK(!msc_sparse_texel_shape(nir_def_instr(result)));
      ralloc_free(b.shader);
      ++cases;
      return true;
   }
   CHECK(msc_sparse_texel_shape(nir_def_instr(result)) == !image);
   for (unsigned i = 0; i < 5; ++i)
      nir_store_ssbo(&b, nir_channel(&b, result, i), nir_imm_int(&b, 0),
                     nir_imm_int(&b, i * 4), .write_mask = 1, .align_mul = 4);
   nir_validate_shader(b.shader, "before msc sparse texel control");
   bool changed = nir_shader_instructions_pass(b.shader, msc_lower_sparse_texel,
                                               nir_metadata_none, NULL);
   CHECK(changed == !image);
   nir_validate_shader(b.shader, "after msc sparse texel control");
   unsigned sparse = 0, mirrors = 0, stores = 0;
   nir_foreach_function_impl(impl, b.shader) {
      nir_foreach_block(block, impl) {
         nir_foreach_instr(instr, block) {
            if (instr->type == nir_instr_type_tex) {
               sparse += nir_instr_as_tex(instr)->is_sparse;
            } else if (instr->type == nir_instr_type_intrinsic) {
               nir_intrinsic_instr *intr = nir_instr_as_intrinsic(instr);
               sparse += intr->intrinsic == nir_intrinsic_bindless_image_sparse_load;
               stores += intr->intrinsic == nir_intrinsic_store_ssbo;
               if (intr->intrinsic == nir_intrinsic_bindless_image_load &&
                   nir_intrinsic_image_dim(intr) == GLSL_SAMPLER_DIM_2D &&
                   nir_intrinsic_image_array(intr) &&
                   nir_intrinsic_format(intr) == PIPE_FORMAT_R8_UINT)
                  ++mirrors;
            }
         }
      }
   }
   CHECK(sparse == (unsigned)image);
   CHECK(mirrors == (unsigned)!image);
   CHECK(stores == 5);
   ralloc_free(b.shader);
   ++cases;
   return true;
}

int main(void)
{
   glsl_type_singleton_init_or_ref();
   bool ok = metadata_controls();
   for (unsigned storage = 0; ok && storage < 2; ++storage)
      ok = nir_control(storage, false, false) &&
           nir_control(storage, true, false) &&
           nir_control(storage, false, true);
   glsl_type_singleton_decref();
   printf("{\"cases\":%u,\"checks\":%u,\"passed\":%s,\"gpu_run\":false}\n",
          cases, checks, ok ? "true" : "false");
   return ok ? 0 : 1;
}
