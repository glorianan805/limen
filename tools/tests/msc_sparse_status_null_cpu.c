/* CPU controls for the actual 0105 metadata producer and sparse NIR pass.
 * No Metal, Vulkan loader, converter or device calls.
 * Assisted-by: LLM. SPDX-License-Identifier: MIT
 */
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include "nir_builder.h"
#include "compiler/glsl_types.h"

#define MSC_MIN_LOD_SLOT 1
#include "msc_sparse_address_helper.h"
#define KK_MSC_SPARSE_WITH_NIR
#include "kk_msc_sparse.h"

static unsigned checks, cases;
#define CHECK(x) do { ++checks; if (!(x)) { fprintf(stderr,"%s:%d: %s\n",__FILE__,__LINE__,#x); return false; } } while (0)

static bool metadata_controls(void)
{
   uint64_t sparse=0;
   CHECK(kk_msc_sparse_texel_pack(17,4095,4096,12,&sparse));
   CHECK((KK_MSC_SPARSE_DENSE_META&KK_MSC_SPARSE_SLOT_MASK)==0);
   CHECK(KK_MSC_SPARSE_DENSE_META!=0);
   uint64_t unused=0;
   CHECK(!kk_msc_sparse_texel_pack(17,4095,4096,1,&unused));
   const struct {bool valid;uint64_t old_metadata,wanted;} values[]={
      {false,0,0},{false,sparse,0},{true,0,KK_MSC_SPARSE_DENSE_META},
      {true,sparse,sparse},{false,KK_MSC_SPARSE_DENSE_META,0},
   };
   for(unsigned i=0;i<sizeof(values)/sizeof(values[0]);i++){
      CHECK(kk_msc_sparse_texel_metadata(values[i].valid,values[i].old_metadata)==values[i].wanted);
      cases++;
   }
   return true;
}

static bool fallback_control(uint64_t metadata,uint32_t expected)
{
   nir_shader_compiler_options options={0};
   nir_builder b=nir_builder_init_simple_shader(MESA_SHADER_COMPUTE,&options,
                                               "msc_sparse_null_cpu");
   b.shader->info.workgroup_size[0]=1;
   b.shader->info.workgroup_size[1]=1;
   b.shader->info.workgroup_size[2]=1;
   nir_def *zero=nir_imm_int(&b,0);
   nir_def *result=nir_bindless_image_sparse_load(&b,5,32,nir_imm_int(&b,17),
      nir_vec4(&b,zero,zero,zero,zero),zero,zero,
      .image_dim=GLSL_SAMPLER_DIM_BUF,.dest_type=nir_type_uint32,
      .format=PIPE_FORMAT_R32G32B32A32_UINT,.access=ACCESS_NON_WRITEABLE);
   nir_store_ssbo(&b,nir_channel(&b,result,4),zero,zero,.write_mask=1,.align_mul=4);
   CHECK(nir_shader_instructions_pass(b.shader,msc_lower_sparse_texel,nir_metadata_none,NULL));
   unsigned replaced=0;
   nir_foreach_function_impl(impl,b.shader){
      nir_foreach_block(block,impl){
         nir_foreach_instr_safe(instr,block){
            if(instr->type!=nir_instr_type_intrinsic)continue;
            nir_intrinsic_instr *intr=nir_instr_as_intrinsic(instr);
            if(intr->intrinsic!=nir_intrinsic_load_ssbo || intr->def.num_components!=2)continue;
            b.cursor=nir_before_instr(instr);
            nir_def *value=nir_imm_ivec2(&b,(uint32_t)metadata,(uint32_t)(metadata>>32));
            nir_def_rewrite_uses(&intr->def,value);
            nir_instr_remove(instr);
            replaced++;
         }
      }
   }
   CHECK(replaced==1);
   nir_validate_shader(b.shader,"actual sparse pass with constant CPU metadata");
   for(unsigned i=0;i<8;i++){
      bool progress=false;
      NIR_PASS(progress,b.shader,nir_opt_constant_folding);
      NIR_PASS(progress,b.shader,nir_opt_dead_cf);
      NIR_PASS(progress,b.shader,nir_opt_copy_prop);
      NIR_PASS(progress,b.shader,nir_opt_dce);
      if(!progress)break;
   }
   nir_validate_shader(b.shader,"constant dense/null sparse fallback");
   unsigned stores=0,loads=0;
   nir_foreach_function_impl(impl,b.shader){
      nir_foreach_block(block,impl){
         nir_foreach_instr(instr,block){
            if(instr->type!=nir_instr_type_intrinsic)continue;
            nir_intrinsic_instr *intr=nir_instr_as_intrinsic(instr);
            loads+=intr->intrinsic==nir_intrinsic_bindless_image_load ||
                   intr->intrinsic==nir_intrinsic_load_ssbo;
            if(intr->intrinsic==nir_intrinsic_store_ssbo){
               CHECK(nir_src_is_const(intr->src[0]));
               CHECK(nir_src_as_uint(intr->src[0])==expected);
               stores++;
            }
         }
      }
   }
   CHECK(stores==1);
   CHECK(loads==0);
   ralloc_free(b.shader);
   cases++;
   return true;
}

int main(void)
{
   glsl_type_singleton_init_or_ref();
   bool ok=metadata_controls() && fallback_control(0,0) &&
           fallback_control(KK_MSC_SPARSE_DENSE_META,1);
   glsl_type_singleton_decref();
   printf("{\"cases\":%u,\"checks\":%u,\"passed\":%s,\"gpu_run\":false,\"scope\":\"0105 metadata producer and actual NIR null/dense result\"}\n",
          cases,checks,ok?"true":"false");
   return ok?0:1;
}
