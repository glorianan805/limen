/* CPU regression for the MSC clone-only descriptor pointer adapter.
 * No Vulkan device, converter invocation, GPU work, or game shader bytes.
 * Assisted-by: LLM. SPDX-License-Identifier: MIT
 */
#include "nir.h"
#include "nir_builder.h"
#include "nir_serialize.h"
#include "util/blob.h"
#include "kk_msc_buffer_pointers.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static const nir_shader_compiler_options options = {0};
static unsigned checks;
#define CHECK(x) do { checks++; if (!(x)) { fprintf(stderr, "check failed %s:%u: %s\n", \
   __FILE__, __LINE__, #x); abort(); } } while (0)

static nir_def *
resource(nir_builder *b, unsigned binding, unsigned index, bool ubo)
{
   return nir_vulkan_resource_index(b, 4, 32, nir_imm_int(b, index),
      .desc_set = 0, .binding = binding,
      .desc_type = ubo ? nir_descriptor_type_uniform_buffer :
                         nir_descriptor_type_storage_buffer);
}

static nir_def *
descriptor(nir_builder *b, nir_def *index, bool ubo)
{
   return nir_load_vulkan_descriptor(b, 4, 32, index,
      .desc_type = ubo ? nir_descriptor_type_uniform_buffer :
                         nir_descriptor_type_storage_buffer);
}

static nir_deref_instr *
cast_array(nir_builder *b, nir_def *value, bool ubo)
{
   return nir_build_deref_cast_with_alignment(b, value,
      ubo ? nir_var_mem_ubo : nir_var_mem_ssbo,
      glsl_array_type(glsl_uint_type(), 0, 4), 0, 4, 0);
}

static nir_def *
choose(nir_builder *b, nir_def *a, nir_def *c, bool phi)
{
   nir_def *condition = nir_ine_imm(b, nir_load_local_invocation_index(b), 0);
   if (!phi) return nir_bcsel(b, condition, a, c);
   nir_push_if(b, condition);
   nir_push_else(b, NULL);
   nir_pop_if(b, NULL);
   return nir_if_phi(b, a, c);
}

static void
consume(nir_builder *b, nir_def *value)
{
   nir_store_ssbo(b, value, nir_imm_int(b, 0), nir_imm_int(b, 0),
      .write_mask = 1, .align_mul = 4, .align_offset = 0);
}

static nir_shader *
shader(bool ubo, unsigned selection, bool phi, bool reindex, int delta, bool length,
       unsigned comparison)
{
   nir_builder b = nir_builder_init_simple_shader(MESA_SHADER_COMPUTE, &options, "pointer_shape");
   b.shader->info.workgroup_size[0] = 1;
   b.shader->info.workgroup_size[1] = 1;
   b.shader->info.workgroup_size[2] = 1;
   nir_def *a = resource(&b, 1, 2, ubo);
   nir_def *c = selection ? resource(&b, 3, 5, ubo) : NULL;
   if (selection == 1) a = choose(&b, a, c, phi);
   if (reindex)
      a = nir_vulkan_resource_reindex(&b, 32, a, nir_imm_int(&b, delta),
         .desc_type = ubo ? nir_descriptor_type_uniform_buffer :
                            nir_descriptor_type_storage_buffer);
   nir_deref_instr *ptr = cast_array(&b, descriptor(&b, a, ubo), ubo);
   if (selection == 2) {
      nir_deref_instr *other = cast_array(&b, descriptor(&b, c, ubo), ubo);
      ptr = cast_array(&b, choose(&b, &ptr->def, &other->def, phi), ubo);
   }
   if (comparison) {
      nir_def *same = nir_build_addr_ieq(&b, &ptr->def, &ptr->def,
                                        nir_address_format_64bit_bounded_global);
      if (comparison == 1) consume(&b, nir_b2i32(&b, same));
   }
   if (comparison == 1) {
      /* The result is live: the unsupported operation must remain a rejection. */
   } else if (length) {
      consume(&b, nir_deref_buffer_array_length(&b, 32, &ptr->def));
   } else {
      consume(&b, nir_load_deref(&b, nir_build_deref_array_imm(&b, ptr, 4)));
   }
   nir_validate_shader(b.shader, "test original");
   return b.shader;
}

static bool
constant_selector(nir_builder *b, nir_intrinsic_instr *intr, void *value)
{
   if (intr->intrinsic != nir_intrinsic_load_local_invocation_index) return false;
   b->cursor = nir_before_instr(&intr->instr);
   nir_def_replace(&intr->def, nir_imm_int(b, *(unsigned *)value));
   return true;
}

static void
simplify(nir_shader *nir)
{
   bool progress;
   do {
      progress = false;
      NIR_PASS(progress, nir, nir_opt_copy_prop);
      NIR_PASS(progress, nir, nir_opt_constant_folding);
      NIR_PASS(progress, nir, nir_opt_dead_cf);
      NIR_PASS(progress, nir, nir_opt_dce);
      NIR_PASS(progress, nir, nir_opt_algebraic);
   } while (progress);
}

static void
check_original(nir_shader *original, struct blob *before)
{
   struct blob after;
   blob_init(&after);
   nir_serialize(&after, original, false);
   CHECK(before->size == after.size);
   CHECK(memcmp(before->data, after.data, before->size) == 0);
   blob_finish(&after);
}

static bool
stub_descriptor(nir_builder *b, nir_intrinsic_instr *intr, void *unused)
{
   (void)unused;
   if (intr->intrinsic == nir_intrinsic_vulkan_resource_index) {
      b->cursor = nir_before_instr(&intr->instr);
      nir_def_replace(&intr->def, nir_vec2(b,
         nir_imm_int(b, 1000 + nir_intrinsic_binding(intr)), nir_imm_int(b, 64)));
      return true;
   }
   if (intr->intrinsic == nir_intrinsic_load_vulkan_descriptor) {
      nir_def_replace(&intr->def, intr->src[0].ssa);
      return true;
   }
   return false;
}

static bool
stub_buffer_size(nir_builder *b, nir_intrinsic_instr *intr, void *size)
{
   if (intr->intrinsic != nir_intrinsic_get_ssbo_size) return false;
   b->cursor = nir_before_instr(&intr->instr);
   nir_def_replace(&intr->def, nir_imm_int(b, *(unsigned *)size));
   return true;
}

static void
check_array_length(nir_shader *nir)
{
   const unsigned sizes[] = {136, 32};
   const unsigned lengths[] = {18, 0};
   for (unsigned i = 0; i < 2; i++) {
      nir_shader *copy = nir_shader_clone(NULL, nir);
      unsigned size = sizes[i], stores = 0;
      nir_shader_intrinsics_pass(copy, stub_buffer_size, nir_metadata_control_flow, &size);
      simplify(copy);
      nir_foreach_block(block, nir_shader_get_entrypoint(copy)) {
         nir_foreach_instr(instr, block) {
            if (instr->type != nir_instr_type_intrinsic) continue;
            nir_intrinsic_instr *intr = nir_instr_as_intrinsic(instr);
            if (intr->intrinsic != nir_intrinsic_store_ssbo) continue;
            stores++;
            CHECK(nir_src_is_const(intr->src[0]));
            CHECK(nir_src_as_uint(intr->src[0]) == lengths[i]);
         }
      }
      CHECK(stores == 1);
      ralloc_free(copy);
   }
}

static void
run_case(const char *name, bool ubo, unsigned selection, bool phi, bool reindex,
         int delta, bool length, unsigned selector, bool dead_comparison)
{
   nir_shader *original = shader(ubo, selection, phi, reindex, delta, length,
                                 dead_comparison ? 2 : 0);
   struct blob before;
   blob_init(&before);
   nir_serialize(&before, original, false);
   nir_shader *nir = nir_shader_clone(NULL, original);
   const char *reason = NULL;
   CHECK(msc_lower_buffer_pointer_shapes(nir, &reason));
   check_original(original, &before);
   nir_lower_explicit_io(nir, nir_var_mem_ubo | nir_var_mem_ssbo,
                        nir_address_format_32bit_index_offset);
   nir_shader_intrinsics_pass(nir, constant_selector, nir_metadata_control_flow, &selector);
   simplify(nir);
   nir_validate_shader(nir, "test lowered");
   unsigned origins = 0, loads = 0, sizes = 0;
   unsigned expected_binding = selection && !selector ? 3 : 1;
   unsigned expected_index = (selection && !selector ? 5 : 2) + (reindex ? delta : 0);
   nir_foreach_block(block, nir_shader_get_entrypoint(nir)) {
      nir_foreach_instr(instr, block) {
         if (instr->type == nir_instr_type_deref) {
            CHECK(!nir_deref_mode_is_in_set(nir_instr_as_deref(instr),
                                           nir_var_mem_ubo | nir_var_mem_ssbo));
         }
         if (instr->type != nir_instr_type_intrinsic) continue;
         nir_intrinsic_instr *intr = nir_instr_as_intrinsic(instr);
         CHECK(intr->intrinsic != nir_intrinsic_vulkan_resource_reindex);
         if (intr->intrinsic == nir_intrinsic_vulkan_resource_index) {
            origins++;
            CHECK(intr->def.num_components == 2);
            CHECK(nir_intrinsic_desc_set(intr) == 0);
            CHECK(nir_intrinsic_binding(intr) == expected_binding);
            CHECK(nir_src_is_const(intr->src[0]));
            CHECK(nir_src_as_uint(intr->src[0]) == expected_index);
         }
         if (intr->intrinsic == nir_intrinsic_load_vulkan_descriptor)
            CHECK(intr->def.num_components == 2 && intr->src[0].ssa->num_components == 2);
      }
   }
   CHECK(origins == 1);
   /* Model the actual descriptor pair with a nonzero dynamic byte offset.
    * This checks the carrier preserves the offset through both pointer merges
    * and descriptor reindexing, before explicit load/array-length lowering. */
   nir_shader_intrinsics_pass(nir, stub_descriptor, nir_metadata_control_flow, NULL);
   simplify(nir);
   nir_foreach_block(block, nir_shader_get_entrypoint(nir)) {
      nir_foreach_instr(instr, block) {
         if (instr->type != nir_instr_type_intrinsic) continue;
         nir_intrinsic_instr *intr = nir_instr_as_intrinsic(instr);
         if (intr->intrinsic == nir_intrinsic_load_ubo || intr->intrinsic == nir_intrinsic_load_ssbo) {
            loads++;
            CHECK(nir_src_is_const(intr->src[0]));
            CHECK(nir_src_as_uint(intr->src[0]) == 1000 + expected_binding);
            CHECK(nir_src_is_const(intr->src[1]));
            CHECK(nir_src_as_uint(intr->src[1]) == 80);
         }
         if (intr->intrinsic == nir_intrinsic_get_ssbo_size) {
            sizes++;
            CHECK(nir_src_is_const(intr->src[0]));
            CHECK(nir_src_as_uint(intr->src[0]) == 1000 + expected_binding);
         }
      }
   }
   CHECK(loads == !length);
   CHECK(sizes == length);
   if (length) check_array_length(nir);
   printf("%s: passed\n", name);
   blob_finish(&before);
   ralloc_free(nir);
   ralloc_free(original);
}

static void
run_write_access(bool atomic)
{
   nir_builder b = nir_builder_init_simple_shader(MESA_SHADER_COMPUTE, &options, "pointer_write");
   nir_def *desc = descriptor(&b, resource(&b, 1, 2, false), false);
   nir_deref_instr *ptr = nir_build_deref_cast_with_alignment(&b, desc,
      nir_var_mem_ssbo, glsl_uint_type(), 4, 4, 0);
   ptr = nir_build_deref_ptr_as_array(&b, ptr, nir_imm_int(&b, 5));
   if (atomic) {
      consume(&b, nir_deref_atomic(&b, 32, &ptr->def, nir_imm_int(&b, 7),
                                  .atomic_op = nir_atomic_op_iadd));
   } else {
      nir_store_deref(&b, ptr, nir_imm_int(&b, 9), 1);
   }
   nir_validate_shader(b.shader, "write original");
   const char *reason = NULL;
   CHECK(msc_lower_buffer_pointer_shapes(b.shader, &reason));
   nir_lower_explicit_io(b.shader, nir_var_mem_ssbo, nir_address_format_32bit_index_offset);
   nir_shader_intrinsics_pass(b.shader, stub_descriptor, nir_metadata_control_flow, NULL);
   simplify(b.shader);
   nir_validate_shader(b.shader, "write lowered");
   unsigned accesses = 0;
   nir_foreach_block(block, nir_shader_get_entrypoint(b.shader)) {
      nir_foreach_instr(instr, block) {
         if (instr->type != nir_instr_type_intrinsic) continue;
         nir_intrinsic_instr *intr = nir_instr_as_intrinsic(instr);
         if (intr->intrinsic != (atomic ? nir_intrinsic_ssbo_atomic : nir_intrinsic_store_ssbo))
            continue;
         accesses++;
         unsigned buffer = atomic ? 0 : 1, offset = atomic ? 1 : 2;
         CHECK(nir_src_is_const(intr->src[buffer]));
         CHECK(nir_src_as_uint(intr->src[buffer]) == 1001);
         CHECK(nir_src_is_const(intr->src[offset]));
         CHECK(nir_src_as_uint(intr->src[offset]) == 84);
      }
   }
   CHECK(accesses == 1);
   printf("%s: passed\n", atomic ? "ssbo_atomic_ptr_as_array" : "ssbo_store_ptr_as_array");
   ralloc_free(b.shader);
}

int
main(void)
{
   glsl_type_singleton_init_or_ref();
   run_case("ubo_basic_offset", true, 0, false, false, 0, false, 1, false);
   run_case("ssbo_basic_offset", false, 0, false, false, 0, false, 1, false);
   run_case("ssbo_array_length", false, 0, false, false, 0, true, 1, false);
   run_case("descriptor_reindex_forward", false, 0, false, true, 3, false, 1, false);
   run_case("descriptor_reindex_backward", false, 0, false, true, -1, false, 1, false);
   run_case("dead_pointer_comparison", false, 0, false, false, 0, false, 1, true);
   for (unsigned phi = 0; phi < 2; phi++) {
      for (unsigned selector = 0; selector < 2; selector++) {
         char name[80];
         snprintf(name, sizeof(name), "descriptor_%s_%u_reindex", phi ? "phi" : "select", selector);
         run_case(name, false, 1, phi, true, 2, false, selector, false);
         snprintf(name, sizeof(name), "pointer_%s_%u_cast", phi ? "phi" : "select", selector);
         run_case(name, false, 2, phi, false, 0, false, selector, false);
         snprintf(name, sizeof(name), "pointer_%s_%u_length", phi ? "phi" : "select", selector);
         run_case(name, false, 2, phi, false, 0, true, selector, false);
      }
   }
   run_write_access(false);
   run_write_access(true);
   nir_shader *comparison = shader(false, 0, false, false, 0, false, true);
   const char *reason = NULL;
   CHECK(!msc_lower_buffer_pointer_shapes(comparison, &reason));
   CHECK(reason && !strcmp(reason, "MSC descriptor pointer comparison or arithmetic unsupported"));
   ralloc_free(comparison);
   glsl_type_singleton_decref();
   printf("{\"cases\":21,\"checks\":%u,\"gpu_submissions\":0,\"converter_calls\":0}\n", checks);
   return 0;
}
