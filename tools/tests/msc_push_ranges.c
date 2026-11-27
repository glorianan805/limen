/* CPU-only qualification of the unchanged MSC push-constant preparation helper.
 * The input contains recorded pipeline-layout metadata, never game shader bodies.
 * Assisted-by: LLM. SPDX-License-Identifier: MIT
 */
#include "nir.h"
#include "nir_builder.h"
#include "vk_shader.h"
#include "kk_private.h"
#include "kk_msc_push.h"
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>

static const nir_shader_compiler_options options = {0};
static unsigned checks, cases, accepted, rejected;
static const char *current_case;
#define CHECK(x) do { checks++; if (!(x)) { \
   fprintf(stderr, "%s: check failed at %s:%u: %s\n", current_case, __FILE__, __LINE__, #x); \
   exit(1); } } while (0)

static void
run_load(const char *name, mesa_shader_stage stage,
         const VkPushConstantRange *ranges, unsigned count,
         unsigned base, uint32_t offset, bool dynamic, unsigned components,
         unsigned bit_size, unsigned before_range, bool want_accept,
         unsigned after_range)
{
   current_case = name;
   nir_builder b = nir_builder_init_simple_shader(stage, &options, "msc_push_ranges");
   nir_def *address = dynamic ? nir_undef(&b, 1, 32) : nir_imm_int(&b, offset);
   nir_def *value = nir_load_push_constant(&b, components, bit_size, address,
      .base = base, .range = before_range, .align_mul = 4, .align_offset = 0);
   nir_intrinsic_instr *load = nir_instr_as_intrinsic(nir_def_instr(value));
   struct vk_shader_compile_info info = {
      .stage = stage, .push_constant_range_count = count,
      .push_constant_ranges = ranges,
   };
   bool result = msc_prepare_push_constants(b.shader, &info);
   CHECK(result == want_accept);
   if (result) {
      /* Range repair must not alter the actual address or the load's shape. */
      CHECK(load->src[0].ssa == address);
      CHECK(nir_intrinsic_base(load) == base);
      CHECK(load->def.num_components == components);
      CHECK(load->def.bit_size == bit_size);
      CHECK(nir_intrinsic_align_mul(load) == 4);
      CHECK(nir_intrinsic_align_offset(load) == 0);
      CHECK(nir_intrinsic_range(load) == after_range);
      CHECK(after_range > 0);
      CHECK(base + after_range <= KK_MAX_PUSH_SIZE);
      nir_validate_shader(b.shader, "push range prepared");
      accepted++;
   } else {
      rejected++;
   }
   cases++;
   ralloc_free(b.shader);
}

static void
run_empty(const char *name, mesa_shader_stage stage,
          const VkPushConstantRange *ranges, unsigned count)
{
   current_case = name;
   nir_builder b = nir_builder_init_simple_shader(stage, &options, "msc_push_empty");
   struct vk_shader_compile_info info = {
      .stage = stage, .push_constant_range_count = count,
      .push_constant_ranges = ranges,
   };
   CHECK(msc_prepare_push_constants(b.shader, &info));
   nir_validate_shader(b.shader, "empty push shader prepared");
   accepted++;
   cases++;
   ralloc_free(b.shader);
}

static void
run_recorded_layouts(FILE *file)
{
   char label[128];
   unsigned stage, count, extent;
   while (fscanf(file, "%127s %u %u %u", label, &stage, &count, &extent) == 4) {
      current_case = label;
      CHECK(stage <= MESA_SHADER_COMPUTE);
      CHECK(count <= MESA_SHADER_STAGES);
      VkPushConstantRange ranges[MESA_SHADER_STAGES] = {0};
      for (unsigned i = 0; i < count; i++)
         CHECK(fscanf(file, "%u %u %u", &ranges[i].stageFlags,
                      &ranges[i].offset, &ranges[i].size) == 3);
      unsigned before = cases;
      run_empty(label, stage, ranges, count);
      if (!extent) {
         /* Empty or other-stage-only layouts cannot authorize a live load. */
         run_load(label, stage, ranges, count, 0, 0, false, 1, 32, 0, false, 0);
      } else {
         CHECK(extent >= 4 && extent <= KK_MAX_PUSH_SIZE);
         /* Zero range at the first/last address and nonzero base. */
         run_load(label, stage, ranges, count, 0, 0, false, 1, 32, 0, true, extent);
         run_load(label, stage, ranges, count, 0, extent - 4, false, 1, 32, 0, true, extent);
         run_load(label, stage, ranges, count, extent - 4, 0, false, 1, 32, 0, true, 4);
         /* Dynamic accesses require conservative layout bounds. */
         run_load(label, stage, ranges, count, 0, 0, true, 1, 32, 0, true, extent);
         /* Useful existing metadata survives; excessive metadata is clamped. */
         run_load(label, stage, ranges, count, 0, 0, false, 1, 32, 4, true, 4);
         run_load(label, stage, ranges, count, 0, 0, false, 1, 32, 4096, true, extent);
         /* A real layout is not enlarged to admit an out-of-bounds access. */
         run_load(label, stage, ranges, count, 0, extent, false, 1, 32, 0, false, 0);
         run_load(label, stage, ranges, count, extent, 0, false, 1, 32, 0, false, 0);
         run_load(label, stage, ranges, count, extent - 4, 0, false, 2, 32, 0, false, 0);
      }
      printf("{\"kind\":\"recorded_layout\",\"case\":\"%s\",\"stage\":%u,"
             "\"extent\":%u,\"controls\":%u,\"passed\":true}\n",
             label, stage, extent, cases - before);
   }
   current_case = "input_complete";
   CHECK(feof(file));
}

static void
run_boundaries(void)
{
   VkPushConstantRange offset = {VK_SHADER_STAGE_COMPUTE_BIT, 32, 16};
   run_load("nonzero_offset_absolute", MESA_SHADER_COMPUTE, &offset, 1,
            0, 32, false, 1, 32, 0, true, 48);
   run_load("nonzero_offset_base", MESA_SHADER_COMPUTE, &offset, 1,
            32, 0, false, 1, 32, 0, true, 16);
   run_load("nonzero_offset_last", MESA_SHADER_COMPUTE, &offset, 1,
            32, 12, false, 1, 32, 0, true, 16);
   run_load("nonzero_offset_past_end", MESA_SHADER_COMPUTE, &offset, 1,
            32, 16, false, 1, 32, 0, false, 0);

   VkPushConstantRange split[] = {
      {VK_SHADER_STAGE_VERTEX_BIT, 0, 16},
      {VK_SHADER_STAGE_FRAGMENT_BIT, 32, 32},
   };
   run_load("stage_vertex_extent", MESA_SHADER_VERTEX, split, 2,
            0, 12, false, 1, 32, 0, true, 16);
   run_load("stage_vertex_cannot_use_fragment_extent", MESA_SHADER_VERTEX, split, 2,
            0, 32, false, 1, 32, 0, false, 0);
   run_load("stage_fragment_nonzero_offset", MESA_SHADER_FRAGMENT, split, 2,
            32, 28, false, 1, 32, 0, true, 32);
   run_load("stage_compute_absent", MESA_SHADER_COMPUTE, split, 2,
            0, 0, false, 1, 32, 0, false, 0);

   VkPushConstantRange limit = {VK_SHADER_STAGE_COMPUTE_BIT, 0, KK_MAX_PUSH_SIZE};
   run_load("maximum_last_dword", MESA_SHADER_COMPUTE, &limit, 1,
            0, KK_MAX_PUSH_SIZE - 4, false, 1, 32, 0, true, KK_MAX_PUSH_SIZE);
   run_load("maximum_last_u64x2", MESA_SHADER_COMPUTE, &limit, 1,
            KK_MAX_PUSH_SIZE - 16, 0, false, 2, 64, 0, true, 16);
   run_load("constant_offset_wrap_rejected", MESA_SHADER_COMPUTE, &limit, 1,
            0, UINT32_MAX, false, 1, 32, 0, false, 0);
   run_load("base_wrap_rejected", MESA_SHADER_COMPUTE, &limit, 1,
            UINT32_MAX, 0, false, 1, 32, 0, false, 0);
   VkPushConstantRange invalid[] = {
      {VK_SHADER_STAGE_COMPUTE_BIT, KK_MAX_PUSH_SIZE + 1, 4},
      {VK_SHADER_STAGE_COMPUTE_BIT, 4, KK_MAX_PUSH_SIZE},
      {VK_SHADER_STAGE_COMPUTE_BIT, UINT32_MAX, UINT32_MAX},
   };
   for (unsigned i = 0; i < 3; i++)
      run_load("invalid_layout_extent_rejected", MESA_SHADER_COMPUTE, &invalid[i], 1,
               0, 0, false, 1, 32, 0, false, 0);
   run_load("missing_layout_rejected", MESA_SHADER_COMPUTE, NULL, 0,
            0, 0, false, 1, 32, 0, false, 0);
   run_empty("no_load_no_layout", MESA_SHADER_COMPUTE, NULL, 0);
}

int
main(int argc, char **argv)
{
   if (argc != 2) {
      fprintf(stderr, "usage: %s recorded-layout-cases.txt\n", argv[0]);
      return 2;
   }
   FILE *file = fopen(argv[1], "r");
   if (!file) { perror(argv[1]); return 2; }
   glsl_type_singleton_init_or_ref();
   run_recorded_layouts(file);
   fclose(file);
   unsigned recorded_cases = cases;
   run_boundaries();
   glsl_type_singleton_decref();
   printf("{\"kind\":\"summary\",\"passed\":true,\"checks\":%u,\"controls\":%u,"
          "\"recorded_layout_controls\":%u,\"synthetic_boundary_controls\":%u,"
          "\"accepted\":%u,\"rejected\":%u,"
          "\"gpu_submissions\":0,\"converter_calls\":0}\n",
          checks, cases, recorded_cases, cases - recorded_cases, accepted, rejected);
   return 0;
}
