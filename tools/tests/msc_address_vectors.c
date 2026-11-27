/* CPU regression for preserving physical memory access vectors.
 * Includes the actual lowering, validates NIR and emits public DXIL controls.
 * No Vulkan device, queue submission, game shader bytes, or pixel claim.
 * Assisted-by: LLM. SPDX-License-Identifier: MIT
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "nir.h"
#include "nir_builder.h"
#include "nir_to_dxil.h"
#include "dxil_nir.h"
#include "dxil_spirv_nir.h"
#include "util/blob.h"
#include "util/u_debug.h"

#define MSC_ADDRESS_RUNTIME_WORD 29
#define MSC_ADDRESS_CHUNK_OVERLAP 256
#define MSC_ADDRESS_RECORD_OFFSET 256
struct msc_address_record {
   uint64_t base, end, prefix_end;
   uint32_t heap_index, reserved;
};
#include "kk_msc_address_nir.h"

#ifndef MSC_ADDRESS_SEARCH_LOOPS
#define MSC_ADDRESS_SEARCH_LOOPS 2
#endif

static unsigned checks;
#define CHECK(x) do { checks++; if (!(x)) { fprintf(stderr, "%s:%u: %s\n", \
   __FILE__, __LINE__, #x); abort(); } } while (0)

enum operation { LOAD, STORE, CONSTANT, DEREF_LOAD, DEREF_STORE, ADD, CAS, BARRIER };
struct test_case {
   const char *name;
   enum operation op;
   unsigned components, bits, align, offset, mask;
   enum gl_access_qualifier access;
   bool divergent;
};
static const struct test_case cases[] = {
   {"load4x32", LOAD, 4,32,16,0,15,0,false},
   {"store4x32", STORE, 4,32,16,0,15,0,false},
   {"store3x32", STORE, 3,32,4,0,7,0,false},
   {"load4x64", LOAD, 4,64,8,0,15,0,false},
   {"load16x64", LOAD, 16,64,8,0,65535,0,false},
   {"load4x16", LOAD, 4,16,2,0,15,0,false},
   {"store_low_mask", STORE, 4,32,16,0,1,0,false},
   {"store_hole_mask", STORE, 4,32,16,0,5,0,false},
   {"store_high_mask", STORE, 4,32,16,0,8,0,false},
   {"constant4x32", CONSTANT, 4,32,16,0,15,0,false},
   {"volatile_load4", LOAD, 4,32,16,0,15,ACCESS_VOLATILE,false},
   {"coherent_store4", STORE, 4,32,16,0,15,ACCESS_COHERENT,false},
   {"offset_alignment", LOAD, 4,32,16,4,15,0,false},
   {"atomic_add", ADD, 1,32,4,0,1,ACCESS_COHERENT,false},
   {"atomic_cas", CAS, 1,32,4,0,1,ACCESS_VOLATILE,false},
   {"global_barrier", BARRIER, 1,32,4,0,1,ACCESS_COHERENT,false},
   {"unaligned_deref_load", DEREF_LOAD, 4,32,2,0,15,ACCESS_VOLATILE,false},
   {"unaligned_deref_masked_store", DEREF_STORE, 4,32,2,0,5,ACCESS_COHERENT,false},
   {"divergent_address", LOAD, 4,32,16,0,15,0,true},
};

struct stats { unsigned lookups, loads, stores, atomics, components, barriers; };
static unsigned count_loops(struct exec_list *list)
{
   unsigned count = 0;
   foreach_list_typed(nir_cf_node, node, node, list) {
      if (node->type == nir_cf_node_loop)
         count += 1 + count_loops(&nir_cf_node_as_loop(node)->body);
      if (node->type == nir_cf_node_if) {
         nir_if *branch = nir_cf_node_as_if(node);
         count += count_loops(&branch->then_list) + count_loops(&branch->else_list);
      }
   }
   return count;
}
static struct stats stats(nir_shader *s, const struct test_case *t, bool scalar)
{
   struct stats r = {0};
   nir_foreach_function_impl(impl, s) {
      nir_foreach_block(block, impl) {
         nir_foreach_instr(instr, block) {
            if (instr->type != nir_instr_type_intrinsic) continue;
            nir_intrinsic_instr *i = nir_instr_as_intrinsic(instr);
            CHECK(i->intrinsic != nir_intrinsic_load_global &&
                  i->intrinsic != nir_intrinsic_store_global &&
                  i->intrinsic != nir_intrinsic_global_atomic &&
                  i->intrinsic != nir_intrinsic_global_atomic_swap);
            if (i->intrinsic == nir_intrinsic_load_ubo &&
                nir_src_is_const(i->src[1]) &&
                nir_src_as_uint(i->src[1]) == MSC_ADDRESS_RUNTIME_WORD * 4) r.lookups++;
            if (i->intrinsic == nir_intrinsic_barrier) {
               CHECK(!(nir_intrinsic_memory_modes(i) & nir_var_mem_global));
               CHECK(nir_intrinsic_memory_modes(i) & nir_var_mem_ssbo);
               CHECK(nir_intrinsic_memory_semantics(i) == (NIR_MEMORY_ACQUIRE | NIR_MEMORY_RELEASE));
               CHECK(nir_intrinsic_memory_scope(i) == SCOPE_DEVICE);
               r.barriers++;
            }
            if (!nir_intrinsic_has_access(i) ||
                !(nir_intrinsic_access(i) & ACCESS_NON_UNIFORM)) continue;
            unsigned access = t->access | ACCESS_NON_UNIFORM;
            if (access & ACCESS_VOLATILE) access |= ACCESS_COHERENT;
            CHECK((nir_intrinsic_access(i) & access) == access);
            switch (i->intrinsic) {
            case nir_intrinsic_load_ssbo:
               r.loads++;
               r.components += i->def.num_components;
               if (scalar) CHECK(i->def.num_components == 1);
               CHECK(nir_intrinsic_align_mul(i) >= (t->align < 4 ? t->align : 4));
               break;
            case nir_intrinsic_store_ssbo:
               r.stores++;
               r.components += util_bitcount(nir_intrinsic_write_mask(i));
               if (scalar) CHECK(i->src[0].ssa->num_components == 1 &&
                                 nir_intrinsic_write_mask(i) == 1);
               CHECK(nir_intrinsic_write_mask(i) != 0);
               break;
            case nir_intrinsic_ssbo_atomic:
               CHECK(nir_intrinsic_atomic_op(i) == nir_atomic_op_iadd);
               r.atomics++; break;
            case nir_intrinsic_ssbo_atomic_swap:
               CHECK(nir_intrinsic_atomic_op(i) == nir_atomic_op_cmpxchg);
               r.atomics++; break;
            default: break;
            }
         }
      }
   }
   return r;
}
static nir_shader *build(const struct test_case *t, nir_shader_compiler_options *opts)
{
   nir_builder b = nir_builder_init_simple_shader(MESA_SHADER_COMPUTE,opts,"%s",t->name);
   b.shader->info.workgroup_size[0]=b.shader->info.workgroup_size[1]=b.shader->info.workgroup_size[2]=1;
   nir_def *addr = nir_imm_int64(&b,UINT64_C(0x100000000)+t->offset);
   if (t->divergent)
      addr = nir_iadd(&b,addr,nir_imul_imm(&b,nir_u2u64(&b,nir_load_local_invocation_index(&b)),16));
   nir_def *v[NIR_MAX_VEC_COMPONENTS];
   for (unsigned j=0;j<t->components;j++) v[j]=nir_imm_intN_t(&b,j+17,t->bits);
   nir_def *value=nir_vec(&b,v,t->components), *loaded=NULL;
   nir_deref_instr *deref=NULL;
   if (t->op==DEREF_LOAD || t->op==DEREF_STORE)
      deref=nir_build_deref_cast_with_alignment(&b,addr,nir_var_mem_global,
         glsl_vector_type(GLSL_TYPE_UINT,t->components),0,t->align,t->offset);
   switch (t->op) {
   case LOAD:
      loaded=nir_load_global(&b,t->components,t->bits,addr,.align_mul=t->align,
         .align_offset=t->offset,.access=t->access); break;
   case CONSTANT:
      loaded=nir_load_global_constant(&b,t->components,t->bits,addr,
         .align_mul=t->align,.align_offset=t->offset,.access=t->access); break;
   case STORE:
      nir_store_global(&b,value,addr,.align_mul=t->align,.align_offset=t->offset,
         .write_mask=t->mask,.access=t->access); break;
   case DEREF_LOAD:
      loaded=nir_load_deref_with_access(&b,deref,t->access); break;
   case DEREF_STORE:
      nir_store_deref_with_access(&b,deref,value,t->mask,t->access); break;
   case ADD:
      loaded=nir_global_atomic(&b,32,addr,value,.atomic_op=nir_atomic_op_iadd,.access=t->access); break;
   case CAS:
      loaded=nir_global_atomic_swap(&b,32,addr,value,nir_imm_int(&b,3),
         .atomic_op=nir_atomic_op_cmpxchg,.access=t->access); break;
   case BARRIER:
      nir_barrier(&b,.memory_modes=nir_var_mem_global,
         .memory_semantics=NIR_MEMORY_ACQUIRE|NIR_MEMORY_RELEASE,
         .memory_scope=SCOPE_DEVICE,.execution_scope=SCOPE_NONE);
      nir_store_global(&b,value,addr,.align_mul=4,.write_mask=1,.access=t->access); break;
   }
   if (loaded) {
      nir_def *sum=nir_imm_int(&b,0);
      for(unsigned j=0;j<loaded->num_components;j++)
         sum=nir_ixor(&b,sum,nir_u2u32(&b,nir_channel(&b,loaded,j)));
      nir_store_global(&b,sum,nir_imm_int64(&b,UINT64_C(0x200000000)),
         .align_mul=4,.write_mask=1,.access=t->access);
   }
   nir_validate_shader(b.shader,"address vectors original");
   return b.shader;
}
static void log_message(void *unused,const char *message)
{
   (void)unused; fprintf(stderr,"%s\n",message);
}
static void emit_dxil(nir_shader *s,const char *directory,const char *name)
{
   struct dxil_spirv_runtime_conf conf={0};
   conf.runtime_data_cbv.register_space=31;
   conf.push_constant_cbv.register_space=30;
   conf.first_vertex_and_base_instance_mode=DXIL_SPIRV_SYSVAL_TYPE_ZERO;
   conf.workgroup_id_mode=DXIL_SPIRV_SYSVAL_TYPE_RUNTIME_DATA;
   conf.lower_view_index=true; conf.shader_model_max=SHADER_MODEL_6_6;
   struct dxil_spirv_metadata metadata={0};
   dxil_spirv_nir_passes(s,&conf,&metadata);
   nir_shader_gather_info(s,nir_shader_get_entrypoint(s));
   struct nir_to_dxil_options options={
      .environment=DXIL_ENVIRONMENT_VULKAN,.shader_model_max=SHADER_MODEL_6_6,
      .validator_version_max=DXIL_VALIDATOR_1_8,.bindless_buffers_are_coherent=true};
   struct dxil_logger logger={.log=log_message};
   struct blob dxil;
   CHECK(nir_to_dxil(s,&options,&logger,&dxil));
   char path[4096]; CHECK(snprintf(path,sizeof(path),"%s/%s.dxil",directory,name)<sizeof(path));
   FILE *f=fopen(path,"wb"); CHECK(f);
   CHECK(fwrite(dxil.data,1,dxil.size,f)==dxil.size); CHECK(fclose(f)==0);
   printf("{\"kind\":\"dxil\",\"case\":\"%s\",\"bytes\":%zu}\n",name,dxil.size);
   blob_finish(&dxil);
}
int main(int argc,char **argv)
{
   if(argc!=2)return 2;
   glsl_type_singleton_init_or_ref();
   nir_shader_compiler_options opts;
   dxil_get_nir_compiler_options(&opts,SHADER_MODEL_6_6,16|32|64,16|32|64);
   unsigned before_sum=0,after_sum=0;
   for(unsigned n=0;n<ARRAY_SIZE(cases);n++) {
      const struct test_case *t=&cases[n];
      nir_shader *s=build(t,&opts);
      CHECK(msc_lower_buffer_addresses(s));
      nir_validate_shader(s,"address vectors lowered");
      struct stats before=stats(s,t,false);
      unsigned loads=0,stores=0,atomics=0;
      switch(t->op) {
      case LOAD: loads=MSC_ADDRESS_VECTOR_CANDIDATE?1:t->components; stores=1; break;
      case CONSTANT: loads=1; stores=1; break;
      case STORE: stores=MSC_ADDRESS_VECTOR_CANDIDATE && t->mask==BITFIELD_MASK(t->components) ?
         1:util_bitcount(t->mask); break;
      case DEREF_LOAD: loads=t->components*(t->bits/8)/t->align; stores=1; break;
      case DEREF_STORE: stores=util_bitcount(t->mask)*(t->bits/8)/t->align; break;
      case ADD: case CAS: atomics=1; stores=1; break;
      case BARRIER: stores=1; break;
      }
      CHECK(before.loads==loads); CHECK(before.stores==stores); CHECK(before.atomics==atomics);
      CHECK(before.lookups==loads+stores+atomics);
      CHECK(before.barriers==(t->op==BARRIER));
      CHECK(count_loops(&nir_shader_get_entrypoint(s)->body) == before.lookups * MSC_ADDRESS_SEARCH_LOOPS);
      before_sum+=before.lookups;
      NIR_PASS(_,s,nir_lower_io_to_scalar,nir_var_mem_ssbo,NULL,NULL);
      nir_validate_shader(s,"address vectors downstream scalar");
      struct stats after=stats(s,t,true);
      CHECK(before.lookups==after.lookups); CHECK(before.components==after.components);
      CHECK(after.atomics==before.atomics); CHECK(after.barriers==before.barriers);
      after_sum+=after.loads+after.stores+after.atomics;
      printf("{\"kind\":\"case\",\"case\":\"%s\",\"lookups\":%u,\"lowered_loads\":%u,\"lowered_stores\":%u,\"scalar_data_accesses\":%u}\n",
         t->name,before.lookups,before.loads,before.stores,after.loads+after.stores+after.atomics);
      /* Exercise the legal public emitter on aligned loads/stores/atomics and
       * retained 16/64-bit inputs. The full device pipeline separately owns
       * narrow unaligned SSBO expansion and resource-bounds lowering. */
      if(t->op!=DEREF_LOAD && t->op!=DEREF_STORE)
         emit_dxil(s,argv[1],t->name);
      ralloc_free(s);
   }
   printf("{\"kind\":\"summary\",\"candidate\":%s,\"cases\":%zu,\"checks\":%u,\"lookups\":%u,\"scalar_data_accesses\":%u,\"gpu_submissions\":0}\n",
      MSC_ADDRESS_VECTOR_CANDIDATE?"true":"false",ARRAY_SIZE(cases),checks,before_sum,after_sum);
   glsl_type_singleton_decref();
   return 0;
}
