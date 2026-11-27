/* Exhaustive packed unsigned-float checks against Mesa's independent unpacker.
 * Assisted-by: LLM. SPDX-License-Identifier: MIT
 */
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "nir.h"
#include "nir_builder.h"
#include "util/format/u_format.h"
#include "util/format_r11g11b10f.h"
#include "vulkan/util/vk_format.h"
#include "vertex-format-under-test.h"

static unsigned checks, patterns;
#define CHECK(x) do { checks++; if (!(x)) { fprintf(stderr,"%s:%u: %s\n", \
   __FILE__,__LINE__,#x); abort(); } } while (0)

static uint32_t float_bits(float value)
{
   uint32_t bits;memcpy(&bits,&value,sizeof(bits));return bits;
}

static void check_value(const struct msc_vertex_attribute *attribute,
                        uint32_t packed,unsigned component,float expected)
{
   static const nir_shader_compiler_options options={0};
   nir_builder b=nir_builder_init_simple_shader(MESA_SHADER_COMPUTE,&options,"packed vertex decode");
   b.shader->info.num_ssbos=1;
   const struct msc_vertex_channel *channel=&attribute->channel[component];
   uint32_t words[4];memcpy(words,channel,sizeof(words));
   nir_def *metadata=nir_imm_ivec4(&b,words[0],words[1],words[2],words[3]);
   nir_def *value=msc_vertex_convert(&b,nir_imm_int(&b,packed),metadata,
      nir_imm_int(&b,(channel->offset&3)*8),nir_type_float32,32);
   nir_store_ssbo(&b,value,nir_imm_int(&b,0),nir_imm_int(&b,0),
      .write_mask=1,.align_mul=4);
   nir_validate_shader(b.shader,"packed vertex decode before fold");
   while(nir_opt_constant_folding(b.shader)){}
   nir_validate_shader(b.shader,"packed vertex decode after fold");
   unsigned stores=0;
   nir_foreach_function_impl(impl,b.shader){
      nir_foreach_block(block,impl){
         nir_foreach_instr(instr,block){
            if(instr->type!=nir_instr_type_intrinsic)continue;
            nir_intrinsic_instr *intr=nir_instr_as_intrinsic(instr);
            if(intr->intrinsic!=nir_intrinsic_store_ssbo)continue;
            stores++;CHECK(nir_src_is_const(intr->src[0]));
            float actual=nir_src_as_float(intr->src[0]);
            if(isnan(expected))CHECK(isnan(actual));
            else if(float_bits(actual)!=float_bits(expected)){
               fprintf(stderr,"packed=%08x component=%u actual=%08x expected=%08x\n",
                  packed,component,float_bits(actual),float_bits(expected));
               CHECK(0);
            }else CHECK(1);
         }
      }
   }
   CHECK(stores==1);
   ralloc_free(b.shader);
}

int main(void)
{
   glsl_type_singleton_init_or_ref();
   struct msc_vertex_attribute attribute={0};
   CHECK(msc_vertex_format_channels(VK_FORMAT_B10G11R11_UFLOAT_PACK32,&attribute));
   CHECK(attribute.format_size==4);
   const unsigned widths[3]={11,11,10},shifts[3]={0,11,22};
   for(unsigned c=0;c<3;c++){
      CHECK(attribute.channel[c].offset==shifts[c]/8);
      CHECK(attribute.channel[c].encoding==(widths[c]|((shifts[c]%8)<<8)|(MSC_VERTEX_UFLOAT<<16)));
      CHECK(attribute.channel[c].scale==1.0f);
   }
   CHECK(attribute.channel[3].encoding==(MSC_VERTEX_CONSTANT<<16));
   CHECK(attribute.channel[3].constant==1);
   for(unsigned c=0;c<3;c++){
      uint32_t mask=((1u<<widths[c])-1u)<<shifts[c];
      for(unsigned bits=0;bits<(1u<<widths[c]);bits++){
         uint32_t packed=(0x91d33a57u&~mask)|(bits<<shifts[c]);
         float expected[3];r11g11b10f_to_float3(packed,expected);
         check_value(&attribute,packed,c,expected[c]);
         check_value(&attribute,packed,3,1.0f);
         patterns++;
      }
   }
   struct msc_vertex_attribute other={0};
   CHECK(!msc_vertex_format_channels(VK_FORMAT_E5B9G9R9_UFLOAT_PACK32,&other));
   CHECK(!msc_vertex_format_channels(VK_FORMAT_D32_SFLOAT,&other));
   CHECK(!msc_vertex_format_channels(VK_FORMAT_BC1_RGB_UNORM_BLOCK,&other));
   CHECK(msc_vertex_format_channels(VK_FORMAT_R32G32B32A32_SFLOAT,&other));
   CHECK(msc_vertex_format_channels(VK_FORMAT_A2B10G10R10_UNORM_PACK32,&other));
   printf("{\"patterns\":%u,\"nir_decodes\":%u,\"checks\":%u,\"output_verified\":false,\"gpu_submissions\":0}\n",
      patterns,2*patterns,checks);
   glsl_type_singleton_decref();
   return 0;
}
