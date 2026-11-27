/* CPU regression for diagnostic-independent MSC cache keys.
 * Uses the production key function and production NIR serializer.
 * No Vulkan/Metal device, converter or GPU work.
 * Assisted-by: LLM. SPDX-License-Identifier: MIT
 */
#include <CommonCrypto/CommonDigest.h>
#include "kk_descriptor_set_layout.h"
#include "nir_builder.h"
#include "nir_serialize.h"
#include "vk_graphics_state.h"
#include "vk_shader.h"
#include "vk_pipeline.h"
#include "util/blob.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct { uint8_t identity[32]; } KKMSCCache;
#include "msc_diagnostic_cache_key_functions.inc"

static unsigned checks;
#define CHECK(x) do { checks++; if (!(x)) { \
   fprintf(stderr, "check failed at line %u: %s\n", __LINE__, #x); exit(1); \
} } while (0)
static const nir_shader_compiler_options options = {0};

static nir_shader *
make_shader(mesa_shader_stage stage, unsigned value)
{
   nir_builder b = nir_builder_init_simple_shader(stage, &options, "diagnostic-key");
   nir_store_ssbo(&b, nir_imm_int(&b, value), nir_imm_int(&b, 0),
                  nir_imm_int(&b, 0), .write_mask = 1, .align_mul = 4);
   if (stage == MESA_SHADER_COMPUTE)
      b.shader->info.workgroup_size[0] = b.shader->info.workgroup_size[1] =
         b.shader->info.workgroup_size[2] = 1;
   nir_validate_shader(b.shader, "diagnostic cache key");
   return b.shader;
}

static void
check_keys(const char *name, const uint8_t a[32], const uint8_t b[32], bool same)
{
   CHECK((memcmp(a, b, 32) == 0) == same);
   char ah[65], bh[65];
   for (unsigned i = 0; i < 32; i++) {
      snprintf(ah + i * 2, 3, "%02x", a[i]);
      snprintf(bh + i * 2, 3, "%02x", b[i]);
   }
   printf("{\"case\":\"%s\",\"same\":%s,\"first\":\"%s\",\"second\":\"%s\",\"passed\":true}\n",
          name, same ? "true" : "false", ah, bh);
}

static void
run_stage(mesa_shader_stage stage)
{
   KKMSCCache cache = { .identity = {0x31, 0xb3, 0xb1} };
   struct kk_descriptor_set_layout layout = {0};
   layout.flags = 2;
   memset(layout.vk.blake3, 0x5a, sizeof(layout.vk.blake3));
   struct vk_descriptor_set_layout *layouts[] = { &layout.vk };
   VkPushConstantRange push = { .stageFlags = VK_SHADER_STAGE_ALL, .offset = 0, .size = 16 };
   struct vk_pipeline_robustness_state rs = {0};
   struct vk_multisample_state ms = { .rasterization_samples = 1 };
   struct vk_graphics_pipeline_state state = { .ms = &ms };
   const struct vk_graphics_pipeline_state *g = stage == MESA_SHADER_COMPUTE ? NULL : &state;
   struct vk_shader_compile_info info = {
      .stage = stage, .flags = 0, .nir = make_shader(stage, 7),
      .set_layout_count = 1, .set_layouts = layouts,
      .push_constant_range_count = 1, .push_constant_ranges = &push,
      .robustness = &rs,
   };
   const uint8_t diagnostic_a[] = {3, 2, 35, 7, 0, 0, 1, 0, 'm', 'a', 'i', 'n', 0};
   const uint8_t diagnostic_b[] = {3, 2, 35, 7, 0, 0, 1, 0, 'a', 'l', 't', 0};
   uint8_t old_plain[32], old_a[32], fixed_plain[32], fixed_a[32], actual[32];
   CHECK(baseline_msc_cache_key(&cache, &info, g, old_plain));
   CHECK(msc_cache_key(&cache, &info, g, fixed_plain));
   check_keys("no-diagnostics-preserves-key", old_plain, fixed_plain, true);
   info.nir->limen_msc_source = (void *)diagnostic_a;
   info.nir->limen_msc_source_size = sizeof(diagnostic_a);
   CHECK(baseline_msc_cache_key(&cache, &info, g, old_a));
   CHECK(msc_cache_key(&cache, &info, g, fixed_a));
   check_keys("baseline-diagnostic-toggle-fragments-cache", old_plain, old_a, false);
   check_keys("fixed-diagnostic-toggle-reuses-key", fixed_plain, fixed_a, true);
   CHECK(info.nir->limen_msc_source == diagnostic_a);
   CHECK(info.nir->limen_msc_source_size == sizeof(diagnostic_a));

   for (unsigned strip = 0; strip <= 1; strip++) {
      struct blob blob;
      blob_init(&blob);
      nir_serialize(&blob, info.nir, strip);
      struct blob_reader reader;
      blob_reader_init(&reader, blob.data, blob.size);
      nir_shader *roundtrip = nir_deserialize(NULL, &options, &reader);
      CHECK(roundtrip && !reader.overrun);
      CHECK(reader.current == reader.end);
      CHECK(roundtrip->limen_msc_source_size == sizeof(diagnostic_a));
      CHECK(memcmp(roundtrip->limen_msc_source, diagnostic_a, sizeof(diagnostic_a)) == 0);
      ralloc_free(roundtrip);
      blob_finish(&blob);
   }

   info.nir->limen_msc_source = (void *)diagnostic_b;
   info.nir->limen_msc_source_size = sizeof(diagnostic_b);
   CHECK(msc_cache_key(&cache, &info, g, actual));
   check_keys("diagnostic-payload-change-reuses-key", fixed_plain, actual, true);
   nir_shader *original = info.nir;
   info.nir = make_shader(stage, 9);
   CHECK(msc_cache_key(&cache, &info, g, actual));
   check_keys("specialized-semantic-NIR-change-invalidates", fixed_plain, actual, false);
   ralloc_free(info.nir);
   info.nir = original;
   info.flags ^= 1;
   CHECK(msc_cache_key(&cache, &info, g, actual));
   check_keys("compile-flags-invalidate", fixed_plain, actual, false);
   info.flags ^= 1;
   info.next_stage_mask ^= 1;
   CHECK(msc_cache_key(&cache, &info, g, actual));
   check_keys("next-stage-mask-invalidates", fixed_plain, actual, false);
   info.next_stage_mask ^= 1;
   layout.vk.blake3[0] ^= 1;
   CHECK(msc_cache_key(&cache, &info, g, actual));
   check_keys("descriptor-layout-invalidates", fixed_plain, actual, false);
   layout.vk.blake3[0] ^= 1;
   push.size += 4;
   CHECK(msc_cache_key(&cache, &info, g, actual));
   check_keys("push-layout-invalidates", fixed_plain, actual, false);
   push.size -= 4;
   rs.storage_buffers = VK_PIPELINE_ROBUSTNESS_BUFFER_BEHAVIOR_ROBUST_BUFFER_ACCESS_2;
   CHECK(msc_cache_key(&cache, &info, g, actual));
   check_keys("robustness-invalidates", fixed_plain, actual, false);
   rs.storage_buffers = 0;
   ms.rasterization_samples = 4;
   CHECK(msc_cache_key(&cache, &info, g, actual));
   check_keys("sample-count-affects-fragment-only", fixed_plain, actual, stage != MESA_SHADER_FRAGMENT);
   ms.rasterization_samples = 1;
   cache.identity[0] ^= 1;
   CHECK(msc_cache_key(&cache, &info, g, actual));
   check_keys("compiler-namespace-invalidates", fixed_plain, actual, false);
   info.nir->limen_msc_source = NULL;
   info.nir->limen_msc_source_size = 0;
   ralloc_free(info.nir);
}

int main(void)
{
   unsetenv("LIMEN_KK_MSC_COMPILE_NONCE");
   run_stage(MESA_SHADER_VERTEX);
   run_stage(MESA_SHADER_FRAGMENT);
   run_stage(MESA_SHADER_COMPUTE);
   printf("{\"passed\":true,\"checks\":%u,\"stages\":3,\"gpu_submissions\":0,\"converter_calls\":0}\n", checks);
   return 0;
}
