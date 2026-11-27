/* CPU controls of production MSC key builders and bounded record storage.
 * Device/OS/converter identities are controlled input objects. No Metal device,
 * Vulkan instance, converter, shader compiler, draw or dispatch is created.
 * Assisted-by: LLM. SPDX-License-Identifier: MIT
 */
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <CommonCrypto/CommonDigest.h>
#include "kk_device.h"
#include "kk_msc.h"
#include "kk_instance.h"
#include "kk_physical_device.h"
#include "kk_descriptor_set_layout.h"
#include "kk_sampler.h"
#include "nir_builder.h"
#include "nir_serialize.h"
#include "vk_graphics_state.h"
#include "vk_pipeline.h"
#include "vk_shader.h"
#include "util/blob.h"
#include "util/disk_cache.h"
#include "util/mesa-blake3.h"
#include "util/u_debug.h"
#include "kk_msc_cache.h"
#include <stdio.h>

static unsigned checks, cases, invalidations, reuses;
static const char *case_name = "setup";
#define CHECK(x) do { checks++; if (!(x)) { \
   fprintf(stderr, "%s: check failed at line %u: %s\n", case_name, __LINE__, #x); \
   exit(1); } } while (0)

static uint8_t converter_digest[32] = {3, 5, 7};
static bool requested = true, strict_mode = true;
static NSString *test_os = @"Version 27.0.1 (Build 26A434)";
static NSString *test_architecture = @"applegpu_g18p";
bool kk_msc_requested(void) { return requested; }
bool kk_msc_strict(void) { return strict_mode; }
const unsigned char *kk_msc_identity(void) { return converter_digest; }

@interface TestProcessInfo : NSObject
+ (TestProcessInfo *)processInfo;
- (NSString *)operatingSystemVersionString;
@end
@implementation TestProcessInfo
+ (TestProcessInfo *)processInfo { return [[[self alloc] init] autorelease]; }
- (NSString *)operatingSystemVersionString { return test_os; }
@end
@interface TestArchitecture : NSObject
- (NSString *)name;
@end
@implementation TestArchitecture
- (NSString *)name { return test_architecture; }
@end
@interface TestMetal : NSObject
- (TestArchitecture *)architecture;
@end
@implementation TestMetal
- (TestArchitecture *)architecture { return [[[TestArchitecture alloc] init] autorelease]; }
@end

/* The generated blocks are exact slices of the supplied production sources. */
#include "msc_cache_identity_functions.inc"

static struct kk_instance instance;
static struct kk_physical_device pdev;
static struct kk_device device;
static const nir_shader_compiler_options nir_options = {0};

static void
msc_test_relation(const char *name, const void *first, const void *second, size_t size,
         bool same)
{
   case_name = name;
   bool equal = memcmp(first, second, size) == 0;
   CHECK(equal == same);
   char a[65] = {0}, b[65] = {0};
   CHECK(size <= 32);
   for (unsigned i = 0; i < size; i++) {
      snprintf(a + i * 2, 3, "%02x", ((const uint8_t *)first)[i]);
      snprintf(b + i * 2, 3, "%02x", ((const uint8_t *)second)[i]);
   }
   printf("{\"case\":\"%s\",\"relation\":\"%s\",\"first\":\"%s\",\"second\":\"%s\",\"passed\":true}\n",
          name, same ? "reuse" : "invalidate", a, b);
   cases++;
   if (same) reuses++; else invalidations++;
}

static nir_shader *
shader(mesa_shader_stage stage, unsigned value)
{
   nir_builder b = nir_builder_init_simple_shader(stage, &nir_options, "identity");
   nir_store_ssbo(&b, nir_imm_int(&b, value), nir_imm_int(&b, 0),
                  nir_imm_int(&b, 0), .write_mask = 1, .align_mul = 4);
   if (stage == MESA_SHADER_COMPUTE)
      b.shader->info.workgroup_size[0] = b.shader->info.workgroup_size[1] =
         b.shader->info.workgroup_size[2] = 1;
   nir_validate_shader(b.shader, "identity control");
   return b.shader;
}

static void
key(KKMSCCache *cache, struct vk_shader_compile_info *info,
    const struct vk_graphics_pipeline_state *state, uint8_t out[32])
{
   CHECK(msc_cache_key(cache, info, state, out));
}

static void
stage_relation(const char *name, KKMSCCache *cache,
               struct vk_shader_compile_info *info,
               const struct vk_graphics_pipeline_state *state,
               const uint8_t expected[32], bool same)
{
   uint8_t observed[32];
   key(cache, info, state, observed);
   msc_test_relation(name, expected, observed, 32, same);
   if (!same)
      CHECK([cache read:observed] == nil);
}

static void
namespace_relation(const char *name, KKMSCCache *original,
                   const uint8_t original_key[32], bool same)
{
   KKMSCCache *other = [[KKMSCCache alloc] initWithDevice:&device];
   CHECK(other && other->disk);
   msc_test_relation(name, original->identity, other->identity, 32, same);
   NSData *record = [other read:original_key];
   CHECK((record != nil) == same);
   [other release];
}

static void
store(KKMSCCache *cache, const uint8_t key_bytes[32], uint32_t kind)
{
   const uint8_t payload[] = {7, 11, 13, 17};
   struct kk_msc_cache_record record = {
      .kind = kind, .stage = MESA_SHADER_COMPUTE,
      .payload = kind == KK_MSC_CACHE_NEGATIVE ? NULL : payload,
      .payload_size = kind == KK_MSC_CACHE_NEGATIVE ? 0 : sizeof(payload),
      .rejection = kind == KK_MSC_CACHE_NEGATIVE ? KK_MSC_CACHE_REJECT_FP64 : 0,
   };
   if (kind == KK_MSC_CACHE_AIR) {
      strcpy(record.entry, "limen_msc_main");
      memset(record.attributes, 0xff, sizeof(record.attributes));
   }
   size_t size = 0;
   void *bytes = kk_msc_cache_encode(&record, key_bytes, &size);
   CHECK(bytes);
   [cache write:key_bytes data:bytes size:size];
   free(bytes);
}

static void
read_kind(KKMSCCache *cache, const uint8_t key_bytes[32], uint32_t kind)
{
   NSData *bytes = [cache read:key_bytes];
   struct kk_msc_cache_record record;
   CHECK(bytes);
   CHECK(kk_msc_cache_decode(bytes.bytes, bytes.length, key_bytes,
                             MESA_SHADER_COMPUTE, &record));
   CHECK(record.kind == kind);
   if (kind == KK_MSC_CACHE_NEGATIVE)
      CHECK(record.rejection == KK_MSC_CACHE_REJECT_FP64);
   else {
      const uint8_t payload[] = {7, 11, 13, 17};
      CHECK(record.payload_size == sizeof(payload) &&
            !memcmp(record.payload, payload, sizeof(payload)));
   }
}

static void
feature_profile_controls(KKMSCCache *original, struct vk_shader_compile_info *info,
                         nir_shader *negative_nir, bool verify)
{
   /* Identical shader/layout/robustness input under all four enabled-feature
    * profiles. Every record kind must stay in its own persistent namespace. */
   KKMSCCache *profiles[4] = {0};
   uint8_t keys[4][3][32];
   const uint32_t kinds[] = {KK_MSC_CACHE_AIR, KK_MSC_CACHE_DXIL, KK_MSC_CACHE_NEGATIVE};
   const char *kind_names[] = {"air", "dxil", "negative"};
   nir_shader *base_nir = info->nir;
   char name[112];
   for (unsigned profile = 0; profile < 4; profile++) {
      device.vk.enabled_features.customBorderColors = (profile & 1) != 0;
      device.vk.enabled_features.samplerFilterMinmax = (profile & 2) != 0;
      profiles[profile] = [[KKMSCCache alloc] initWithDevice:&device];
      CHECK(profiles[profile] && profiles[profile]->disk);
      key(profiles[profile], info, NULL, keys[profile][0]);
      msc_cache_kind_key(keys[profile][0], KK_MSC_CACHE_DXIL, keys[profile][1]);
      info->nir = negative_nir;
      key(profiles[profile], info, NULL, keys[profile][2]);
      info->nir = base_nir;
      if (profile == 0) {
         msc_test_relation("feature_profile_zero_preserves_namespace",
                           original->identity, profiles[0]->identity, 32, true);
      }
      for (unsigned previous = 0; previous < profile; previous++) {
         snprintf(name, sizeof(name), "feature_profile_%u_vs_%u_namespace", previous, profile);
         msc_test_relation(name, profiles[previous]->identity, profiles[profile]->identity, 32, false);
         for (unsigned kind = 0; kind < 3; kind++) {
            snprintf(name, sizeof(name), "feature_profile_%u_vs_%u_%s", previous, profile, kind_names[kind]);
            msc_test_relation(name, keys[previous][kind], keys[profile][kind], 32, false);
            CHECK([profiles[profile] read:keys[previous][kind]] == nil);
            CHECK([profiles[previous] read:keys[profile][kind]] == nil);
         }
      }
      for (unsigned kind = 0; kind < 3; kind++) {
         if (profile && !verify) {
            CHECK([profiles[profile] read:keys[profile][kind]] == nil);
            store(profiles[profile], keys[profile][kind], kinds[kind]);
         }
         read_kind(profiles[profile], keys[profile][kind], kinds[kind]);
      }
      disk_cache_wait_for_idle(profiles[profile]->disk);
   }
   /* Recreate each profile after other profiles have been used. The identity
    * and keys must be restored, and new NSCache objects must read disk records. */
   for (unsigned profile = 0; profile < 4; profile++) {
      device.vk.enabled_features.customBorderColors = (profile & 1) != 0;
      device.vk.enabled_features.samplerFilterMinmax = (profile & 2) != 0;
      KKMSCCache *restored = [[KKMSCCache alloc] initWithDevice:&device];
      CHECK(restored && restored->disk);
      snprintf(name, sizeof(name), "feature_profile_%u_restored_namespace", profile);
      msc_test_relation(name, profiles[profile]->identity, restored->identity, 32, true);
      uint8_t restored_keys[3][32];
      key(restored, info, NULL, restored_keys[0]);
      msc_cache_kind_key(restored_keys[0], KK_MSC_CACHE_DXIL, restored_keys[1]);
      info->nir = negative_nir;
      key(restored, info, NULL, restored_keys[2]);
      info->nir = base_nir;
      for (unsigned kind = 0; kind < 3; kind++) {
         snprintf(name, sizeof(name), "feature_profile_%u_restored_%s", profile, kind_names[kind]);
         msc_test_relation(name, keys[profile][kind], restored_keys[kind], 32, true);
         CHECK([restored->records objectForKey:[NSData dataWithBytes:restored_keys[kind] length:32]] == nil);
         read_kind(restored, restored_keys[kind], kinds[kind]);
      }
      [restored release];
      [profiles[profile] release];
   }
   device.vk.enabled_features.customBorderColors = false;
   device.vk.enabled_features.samplerFilterMinmax = false;
}

int
main(int argc, char **argv)
{
   CHECK(argc == 3 && (!strcmp(argv[2], "prime") || !strcmp(argv[2], "verify")));
   bool verify = !strcmp(argv[2], "verify");
   CHECK(setenv("MESA_SHADER_CACHE_DIR", argv[1], 1) == 0);
   CHECK(setenv("MESA_SHADER_CACHE_DISABLE", "false", 1) == 0);
   CHECK(setenv("MESA_DISK_CACHE_SINGLE_FILE", "false", 1) == 0);
   CHECK(setenv("MESA_DISK_CACHE_DATABASE", "false", 1) == 0);
   CHECK(setenv("MESA_DISK_CACHE_COMBINE_RW_WITH_RO_FOZ", "false", 1) == 0);
   CHECK(setenv("MESA_DISK_CACHE_MULTI_FILE", "true", 1) == 0);
   CHECK(unsetenv("LIMEN_KK_MSC_COMPILE_NONCE") == 0);
   glsl_type_singleton_init_or_ref();
   @autoreleasepool {
      instance.driver_build_sha[0] = 19;
      instance.driver_build_sha[VK_UUID_SIZE - 1] = 41;
      pdev.vk.instance = &instance.vk;
      pdev.vk.properties.deviceUUID[0] = 23;
      pdev.info.gpu_apple_family = 10;
      device.vk.physical = &pdev.vk;
      TestMetal *metal = [TestMetal new];
      device.mtl_handle = (void *)metal;
      kk_physical_device_init_pipeline_cache(&pdev);
      uint8_t pipeline_uuid[VK_UUID_SIZE];
      memcpy(pipeline_uuid, pdev.vk.properties.pipelineCacheUUID, sizeof(pipeline_uuid));
#define UUID_CASE(name, change, restore) do { \
      change; kk_physical_device_init_pipeline_cache(&pdev); \
      msc_test_relation(name, pipeline_uuid, pdev.vk.properties.pipelineCacheUUID, VK_UUID_SIZE, false); \
      restore; kk_physical_device_init_pipeline_cache(&pdev); \
      CHECK(!memcmp(pipeline_uuid, pdev.vk.properties.pipelineCacheUUID, VK_UUID_SIZE)); \
   } while (0)
      UUID_CASE("driver_build_first_byte", instance.driver_build_sha[0] ^= 1,
                instance.driver_build_sha[0] ^= 1);
      UUID_CASE("driver_build_last_byte", instance.driver_build_sha[15] ^= 1,
                instance.driver_build_sha[15] ^= 1);
      UUID_CASE("converter_digest_first_byte", converter_digest[0] ^= 1,
                converter_digest[0] ^= 1);
      UUID_CASE("converter_digest_last_byte", converter_digest[31] ^= 1,
                converter_digest[31] ^= 1);
      UUID_CASE("strict_selection", strict_mode = false, strict_mode = true);
      UUID_CASE("compiler_selection", requested = false, requested = true);
#undef UUID_CASE
      identity_changed_translator(&pdev);
      msc_test_relation("translator_patch_identity", pipeline_uuid,
               pdev.vk.properties.pipelineCacheUUID, VK_UUID_SIZE, false);
      kk_physical_device_init_pipeline_cache(&pdev);
      CHECK(!memcmp(pipeline_uuid, pdev.vk.properties.pipelineCacheUUID, VK_UUID_SIZE));

      struct kk_descriptor_set_layout *layout =
         calloc(1, sizeof(*layout) + sizeof(layout->binding[0]));
      CHECK(layout);
      layout->binding_count = 1;
      layout->non_variable_descriptor_buffer_size = 16;
      layout->binding[0].type = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER;
      layout->binding[0].array_size = 1;
      layout->binding[0].stride = 16;
      identity_hash_layout(layout);
      struct vk_descriptor_set_layout *sets[] = {&layout->vk};
      VkPushConstantRange push = {VK_SHADER_STAGE_COMPUTE_BIT, 0, 16};
      struct vk_pipeline_robustness_state robust = {0};
      nir_shader *nir = shader(MESA_SHADER_COMPUTE, 7);
      struct vk_shader_compile_info info = {
         .stage = MESA_SHADER_COMPUTE, .nir = nir,
         .set_layout_count = 1, .set_layouts = sets,
         .push_constant_range_count = 1, .push_constant_ranges = &push,
         .robustness = &robust,
      };
      KKMSCCache *cache = [[KKMSCCache alloc] initWithDevice:&device];
      CHECK(cache && cache->disk && !cache->disabled);
      uint8_t base[32], dxil[32], negative[32];
      key(cache, &info, NULL, base);
      msc_cache_kind_key(base, KK_MSC_CACHE_DXIL, dxil);
      msc_test_relation("dxil_kind_discriminator", base, dxil, 32, false);
      nir_shader *other_nir = shader(MESA_SHADER_COMPUTE, 11);
      info.nir = other_nir;
      key(cache, &info, NULL, negative);
      info.nir = nir;
      if (!verify) {
         CHECK([cache read:base] == nil && [cache read:dxil] == nil &&
               [cache read:negative] == nil);
         store(cache, base, KK_MSC_CACHE_AIR);
         store(cache, dxil, KK_MSC_CACHE_DXIL);
         store(cache, negative, KK_MSC_CACHE_NEGATIVE);
         disk_cache_wait_for_idle(cache->disk);
      } else {
         CHECK([cache->records objectForKey:[NSData dataWithBytes:base length:32]] == nil);
      }
      read_kind(cache, base, KK_MSC_CACHE_AIR);
      read_kind(cache, dxil, KK_MSC_CACHE_DXIL);
      read_kind(cache, negative, KK_MSC_CACHE_NEGATIVE);
      printf("{\"case\":\"%s\",\"kinds\":[\"air\",\"dxil\",\"negative\"],\"passed\":true}\n",
             verify ? "fresh_process_disk_reuse" : "cold_store_memory_reuse");
      stage_relation("identical_repeat", cache, &info, NULL, base, true);
      nir_shader *clone = nir_shader_clone(NULL, nir);
      CHECK(clone && clone != nir);
      info.nir = clone;
      stage_relation("equivalent_nir_new_allocation", cache, &info, NULL, base, true);
      info.nir = nir;
      ralloc_free(clone);

#define STAGE_CASE(name, change, restore) do { \
      change; stage_relation(name, cache, &info, NULL, base, false); restore; \
   } while (0)
      STAGE_CASE("shader_stage", info.stage = MESA_SHADER_VERTEX, info.stage = MESA_SHADER_COMPUTE);
      STAGE_CASE("stage_flags", info.flags ^= 1, info.flags ^= 1);
      STAGE_CASE("raytracing_flags", info.rt_flags ^= 1, info.rt_flags ^= 1);
      STAGE_CASE("next_stage_mask", info.next_stage_mask ^= 1, info.next_stage_mask ^= 1);
      STAGE_CASE("descriptor_set_count", info.set_layout_count = 0, info.set_layout_count = 1);
      STAGE_CASE("descriptor_set_presence", sets[0] = NULL, sets[0] = &layout->vk);
      STAGE_CASE("descriptor_layout_flags", layout->flags ^= 1, layout->flags ^= 1);
      STAGE_CASE("descriptor_layout_digest", layout->vk.blake3[31] ^= 1, layout->vk.blake3[31] ^= 1);
      STAGE_CASE("push_range_count", info.push_constant_range_count = 0, info.push_constant_range_count = 1);
      STAGE_CASE("push_stage", push.stageFlags = VK_SHADER_STAGE_VERTEX_BIT, push.stageFlags = VK_SHADER_STAGE_COMPUTE_BIT);
      STAGE_CASE("push_offset", push.offset = 4, push.offset = 0);
      STAGE_CASE("push_size", push.size = 32, push.size = 16);
      STAGE_CASE("robustness_presence", info.robustness = NULL, info.robustness = &robust);
#define ROBUST(field) STAGE_CASE("robustness_" #field, robust.field ^= 1, robust.field ^= 1)
      ROBUST(storage_buffers); ROBUST(uniform_buffers); ROBUST(vertex_inputs);
      ROBUST(images); ROBUST(null_uniform_buffer_descriptor); ROBUST(null_storage_buffer_descriptor);
#undef ROBUST
      /* This alternate NIR already owns a negative record; compare identity
       * and verify its separate record instead of expecting an empty cache. */
      msc_test_relation("shader_semantic_change", base, negative, 32, false);
      CHECK(setenv("LIMEN_KK_MSC_COMPILE_NONCE", "identity-control", 1) == 0);
      stage_relation("explicit_compile_nonce", cache, &info, NULL, base, false);
      CHECK(unsetenv("LIMEN_KK_MSC_COMPILE_NONCE") == 0);
#undef STAGE_CASE

      namespace_relation("new_cache_same_inputs", cache, base, true);
#define NAMESPACE_CASE(name, change, restore) do { \
      change; namespace_relation(name, cache, base, false); restore; \
   } while (0)
      NAMESPACE_CASE("namespace_pipeline_uuid", pdev.vk.properties.pipelineCacheUUID[15] ^= 1,
                     pdev.vk.properties.pipelineCacheUUID[15] ^= 1);
      NAMESPACE_CASE("namespace_device_uuid", pdev.vk.properties.deviceUUID[15] ^= 1,
                     pdev.vk.properties.deviceUUID[15] ^= 1);
      NAMESPACE_CASE("namespace_converter_digest", converter_digest[31] ^= 1, converter_digest[31] ^= 1);
      NAMESPACE_CASE("namespace_os_version", test_os = @"Version 27.0.2 (Build 26A435)",
                     test_os = @"Version 27.0.1 (Build 26A434)");
      NAMESPACE_CASE("namespace_architecture", test_architecture = @"applegpu_g19p",
                     test_architecture = @"applegpu_g18p");
#undef NAMESPACE_CASE

      feature_profile_controls(cache, &info, other_nir, verify);

      /* Production descriptor layout hashing, including sampler admission
       * distinctions, feeds the stage key tested above. */
      blake3_hash layout_key;
      memcpy(layout_key, layout->vk.blake3, sizeof(layout_key));
#define LAYOUT_CASE(name, change, restore) do { \
      change; identity_hash_layout(layout); \
      msc_test_relation(name, layout_key, layout->vk.blake3, sizeof(layout_key), false); \
      restore; identity_hash_layout(layout); \
      CHECK(!memcmp(layout_key, layout->vk.blake3, sizeof(layout_key))); \
   } while (0)
      LAYOUT_CASE("binding_type", layout->binding[0].type = VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,
                  layout->binding[0].type = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER);
      LAYOUT_CASE("binding_flags", layout->binding[0].flags = 1, layout->binding[0].flags = 0);
      LAYOUT_CASE("binding_array_size", layout->binding[0].array_size = 2, layout->binding[0].array_size = 1);
      LAYOUT_CASE("binding_offset", layout->binding[0].offset = 8, layout->binding[0].offset = 0);
      LAYOUT_CASE("binding_stride", layout->binding[0].stride = 8, layout->binding[0].stride = 16);
      LAYOUT_CASE("dynamic_buffer_index", layout->binding[0].dynamic_buffer_index = 1,
                  layout->binding[0].dynamic_buffer_index = 0);
      LAYOUT_CASE("dynamic_descriptor_count", layout->vk.dynamic_descriptor_count = 1,
                  layout->vk.dynamic_descriptor_count = 0);
      struct kk_sampler sampler = {0};
      struct kk_sampler *samplers[] = {&sampler};
      LAYOUT_CASE("immutable_sampler_presence", layout->binding[0].immutable_samplers = samplers,
                  layout->binding[0].immutable_samplers = NULL);
#undef LAYOUT_CASE
      layout->binding[0].immutable_samplers = samplers;
      identity_hash_layout(layout);
      memcpy(layout_key, layout->vk.blake3, sizeof(layout_key));
      sampler.has_border = true;
      identity_hash_layout(layout);
      msc_test_relation("immutable_border_admission", layout_key, layout->vk.blake3, 32, false);
      sampler.has_border = false; sampler.filter_flags = 1;
      identity_hash_layout(layout);
      msc_test_relation("immutable_filter_admission", layout_key, layout->vk.blake3, 32, false);
      sampler.filter_flags = 0;
      layout->binding[0].immutable_samplers = NULL;
      identity_hash_layout(layout);

      struct vk_vertex_input_state vi = {0};
      struct vk_input_assembly_state ia = {.primitive_topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST};
      struct vk_rasterization_state rs = {.polygon_mode = VK_POLYGON_MODE_FILL};
      struct vk_multisample_state ms = {.rasterization_samples = 4};
      struct vk_render_pass_state rp = {0};
      struct vk_multiview_state mv = {0};
      struct vk_color_blend_state cb = {0};
      struct vk_graphics_pipeline_state state = {
         .vi = &vi, .ia = &ia, .rs = &rs, .ms = &ms, .rp = &rp, .mv = &mv, .cb = &cb,
      };
      nir_shader *vs = shader(MESA_SHADER_VERTEX, 7);
      nir_shader *fs = shader(MESA_SHADER_FRAGMENT, 7);
      info.stage = MESA_SHADER_VERTEX; info.nir = vs;
      uint8_t vs_key[32], fs_key[32];
      key(cache, &info, &state, vs_key);
      info.stage = MESA_SHADER_FRAGMENT; info.nir = fs;
      key(cache, &info, &state, fs_key);
      ms.sample_shading_enable = true;
      stage_relation("fragment_sample_shading", cache, &info, &state, fs_key, false);
      info.stage = MESA_SHADER_VERTEX; info.nir = vs;
      stage_relation("vertex_reuses_after_fragment_shading", cache, &info, &state, vs_key, true);
      ms.sample_shading_enable = false; ms.rasterization_samples = 8;
      info.stage = MESA_SHADER_FRAGMENT; info.nir = fs;
      stage_relation("fragment_sample_count", cache, &info, &state, fs_key, false);
      info.stage = MESA_SHADER_VERTEX; info.nir = vs;
      stage_relation("vertex_reuses_after_sample_count", cache, &info, &state, vs_key, true);
      ms.rasterization_samples = 4;
      info.stage = MESA_SHADER_FRAGMENT; info.nir = fs;
      cb.logic_op_enable = true;
      stage_relation("stage_reuses_blend_only_change", cache, &info, &state, fs_key, true);
      cb.logic_op_enable = false;

      struct vk_features features = {0};
      blake3_hash outer;
      kk_hash_graphics_state(&pdev.vk, &state, &features, VK_SHADER_STAGE_FRAGMENT_BIT, outer);
#define FEATURE_CASE(field) do { \
      features.field = true; blake3_hash changed; \
      kk_hash_graphics_state(&pdev.vk, &state, &features, VK_SHADER_STAGE_FRAGMENT_BIT, changed); \
      msc_test_relation("outer_feature_" #field, outer, changed, 32, false); features.field = false; \
   } while (0)
      FEATURE_CASE(customBorderColors); FEATURE_CASE(nullDescriptor); FEATURE_CASE(minLod);
      FEATURE_CASE(samplerFilterMinmax); FEATURE_CASE(sparseBinding); FEATURE_CASE(pipelineStatisticsQuery);
#undef FEATURE_CASE
      cb.logic_op_enable = true;
      blake3_hash changed;
      kk_hash_graphics_state(&pdev.vk, &state, &features, VK_SHADER_STAGE_FRAGMENT_BIT, changed);
      msc_test_relation("outer_blend_changes_while_air_reuses", outer, changed, 32, false);
      cb.logic_op_enable = false;
      features.samplerFilterMinmax = true;
      kk_hash_graphics_state(&pdev.vk, NULL, &features, VK_SHADER_STAGE_COMPUTE_BIT, outer);
      pdev.info.gpu_apple_family = 9;
      kk_hash_graphics_state(&pdev.vk, NULL, &features, VK_SHADER_STAGE_COMPUTE_BIT, changed);
      msc_test_relation("outer_gpu_reduction_admission", outer, changed, 32, false);
      pdev.info.gpu_apple_family = 10;
      features.samplerFilterMinmax = false;
      read_kind(cache, base, KK_MSC_CACHE_AIR);
      read_kind(cache, dxil, KK_MSC_CACHE_DXIL);
      read_kind(cache, negative, KK_MSC_CACHE_NEGATIVE);
      [cache release]; [metal release];
      ralloc_free(nir); ralloc_free(other_nir); ralloc_free(vs); ralloc_free(fs);
      free(layout);
   }
   glsl_type_singleton_decref();
   printf("{\"kind\":\"summary\",\"phase\":\"%s\",\"passed\":true,\"cases\":%u,\"checks\":%u,"
          "\"invalidations\":%u,\"reuses\":%u,\"gpu_submissions\":0,\"converter_calls\":0}\n",
          argv[2], cases, checks, invalidations, reuses);
   return 0;
}
