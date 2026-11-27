/* Sparse status control derived from msc_sparse_texel_rebind.c.
 * Resident application data starts at zero, independently of residency.
 * A single view crosses mirror page 4095/4096 (row and array-layer edge).
 * Assisted-by: LLM. SPDX-License-Identifier: MIT
 */
#include <vulkan/vulkan.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define PAGE 65536u
#define BASE_PAGE 4095u
#define WORDS 256u
#define VK_CHECK(x) do { VkResult r=(x); if(r!=VK_SUCCESS) { \
   fprintf(stderr,"%s=%d at line %u\n",#x,r,__LINE__); exit(2); } } while(0)
#define REQUIRE(x) do { if(!(x)) { fprintf(stderr,"failed %s at line %u\n",#x,__LINE__); exit(2); } } while(0)
struct context {
   VkPhysicalDevice physical;
   VkDevice device;
   VkQueue queue;
   VkCommandBuffer cmd;
};
static void wait_fence(struct context *c,VkFence fence)
{
   VK_CHECK(vkWaitForFences(c->device,1,&fence,VK_TRUE,UINT64_C(10000000000)));
   vkDestroyFence(c->device,fence,NULL);
}
static VkFence fence(struct context *c)
{
   VkFence value;
   VkFenceCreateInfo info={.sType=VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
   VK_CHECK(vkCreateFence(c->device,&info,NULL,&value));
   return value;
}
static void begin(struct context *c)
{
   VK_CHECK(vkResetCommandBuffer(c->cmd,0));
   VkCommandBufferBeginInfo info={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
   VK_CHECK(vkBeginCommandBuffer(c->cmd,&info));
}
static void submit(struct context *c)
{
   VK_CHECK(vkEndCommandBuffer(c->cmd));
   VkSubmitInfo info={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,
      .commandBufferCount=1,.pCommandBuffers=&c->cmd};
   VkFence value=fence(c);
   VK_CHECK(vkQueueSubmit(c->queue,1,&info,value));
   wait_fence(c,value);
}
static void barrier(struct context *c,VkPipelineStageFlags src,VkAccessFlags access,
                    VkPipelineStageFlags dst,VkAccessFlags next)
{
   VkMemoryBarrier memory={.sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,
      .srcAccessMask=access,.dstAccessMask=next};
   vkCmdPipelineBarrier(c->cmd,src,dst,0,1,&memory,0,NULL,0,NULL);
}
static uint32_t memory_type(struct context *c,uint32_t bits,VkMemoryPropertyFlags wanted)
{
   VkPhysicalDeviceMemoryProperties props;
   vkGetPhysicalDeviceMemoryProperties(c->physical,&props);
   for(uint32_t i=0;i<props.memoryTypeCount;i++)
      if((bits&(1u<<i)) && (props.memoryTypes[i].propertyFlags&wanted)==wanted) return i;
   REQUIRE(0);return 0;
}
static VkDeviceMemory allocate(struct context *c,VkDeviceSize bytes,uint32_t bits,
                               VkMemoryPropertyFlags wanted)
{
   VkMemoryAllocateInfo info={.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
      .allocationSize=bytes,.memoryTypeIndex=memory_type(c,bits,wanted)};
   VkDeviceMemory memory;VK_CHECK(vkAllocateMemory(c->device,&info,NULL,&memory));
   return memory;
}
static VkBuffer make_buffer(struct context *c,VkDeviceSize bytes,VkBufferUsageFlags usage,
                            VkBufferCreateFlags flags)
{
   VkBufferCreateInfo info={.sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
      .size=bytes,.usage=usage,.flags=flags};
   VkBuffer value;VK_CHECK(vkCreateBuffer(c->device,&info,NULL,&value));return value;
}
static VkDeviceMemory host_buffer_memory(struct context *c,VkBuffer buffer)
{
   VkMemoryRequirements requirements;vkGetBufferMemoryRequirements(c->device,buffer,&requirements);
   VkDeviceMemory memory=allocate(c,requirements.size,requirements.memoryTypeBits,
      VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT|VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
   VK_CHECK(vkBindBufferMemory(c->device,buffer,memory,0));return memory;
}
static void sparse_bind(struct context *c,uint32_t count,VkSparseBufferMemoryBindInfo *bindings)
{
   VkBindSparseInfo info={.sType=VK_STRUCTURE_TYPE_BIND_SPARSE_INFO,
      .bufferBindCount=count,.pBufferBinds=bindings};
   VkFence value=fence(c);VK_CHECK(vkQueueBindSparse(c->queue,1,&info,value));wait_fence(c,value);
}
static VkBufferView view(struct context *c,VkBuffer buffer,VkFormat format,
                         VkDeviceSize offset,VkDeviceSize bytes)
{
   VkBufferViewCreateInfo info={.sType=VK_STRUCTURE_TYPE_BUFFER_VIEW_CREATE_INFO,
      .buffer=buffer,.format=format,.offset=offset,.range=bytes};
   VkBufferView value;VK_CHECK(vkCreateBufferView(c->device,&info,NULL,&value));return value;
}
static uint32_t seed(unsigned page,unsigned word)
{
   (void)page;
   (void)word;
   return 0;
}
static int unsupported(const char *reason)
{
   printf("{\"kind\":\"unsupported\",\"reason\":\"%s\"}\n",reason);return 77;
}
int main(int argc,char **argv)
{
   setvbuf(stdout,NULL,_IOLBF,0);
   if(argc!=5)return 2;
   unsigned rgba=(unsigned)strtoul(argv[2],NULL,10);
   unsigned storage=(unsigned)strtoul(argv[3],NULL,10);
   unsigned status=(unsigned)strtoul(argv[4],NULL,10);
   REQUIRE(rgba<=1 && storage<=1 && status==1);
   unsigned texel_bytes=rgba?16:4;
   VkFormat format=rgba?VK_FORMAT_R32G32B32A32_UINT:VK_FORMAT_R32_UINT;
   VkApplicationInfo app={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,.apiVersion=VK_API_VERSION_1_3};
   const char *portability=VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
   VkInstanceCreateInfo ici={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
      .pApplicationInfo=&app,.flags=VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,
      .enabledExtensionCount=1,.ppEnabledExtensionNames=&portability};
   VkInstance instance;VK_CHECK(vkCreateInstance(&ici,NULL,&instance));
   struct context c={0};uint32_t physical_count=1;
   VK_CHECK(vkEnumeratePhysicalDevices(instance,&physical_count,&c.physical));
   VkPhysicalDeviceDriverProperties driver={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
   VkPhysicalDeviceTexelBufferAlignmentPropertiesEXT alignment={
      .sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TEXEL_BUFFER_ALIGNMENT_PROPERTIES_EXT,.pNext=&driver};
   VkPhysicalDeviceProperties2 properties={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,.pNext=&alignment};
   vkGetPhysicalDeviceProperties2(c.physical,&properties);
   REQUIRE(driver.driverID==VK_DRIVER_ID_MESA_KOSMICKRISP);
   if(properties.properties.limits.sparseAddressSpaceSize <
      (VkDeviceSize)(BASE_PAGE+3)*PAGE)
      return unsupported("insufficient sparse address space for layer-boundary control");
   VkPhysicalDeviceTexelBufferAlignmentFeaturesEXT texel={
      .sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TEXEL_BUFFER_ALIGNMENT_FEATURES_EXT};
   VkPhysicalDeviceFeatures2 supported={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,.pNext=&texel};
   vkGetPhysicalDeviceFeatures2(c.physical,&supported);
   if(!supported.features.sparseBinding || !supported.features.sparseResidencyBuffer ||
      !supported.features.sparseResidencyAliased || !supported.features.shaderResourceResidency ||
      !supported.features.robustBufferAccess || !texel.texelBufferAlignment)
      return unsupported("required sparse, residency, robustness or texel-alignment feature absent");
   if(!alignment.uniformTexelBufferOffsetSingleTexelAlignment ||
      !alignment.storageTexelBufferOffsetSingleTexelAlignment)
      return unsupported("single-texel offset alignment absent");
   VkFormatProperties formats;vkGetPhysicalDeviceFormatProperties(c.physical,format,&formats);
   VkFormatFeatureFlags required=VK_FORMAT_FEATURE_STORAGE_TEXEL_BUFFER_BIT |
      (storage?0:VK_FORMAT_FEATURE_UNIFORM_TEXEL_BUFFER_BIT);
   if((formats.bufferFeatures&required)!=required)return unsupported("required typed texel format absent");
   uint32_t queue_count=0;vkGetPhysicalDeviceQueueFamilyProperties(c.physical,&queue_count,NULL);
   VkQueueFamilyProperties *queues=calloc(queue_count,sizeof(*queues));REQUIRE(queues);
   vkGetPhysicalDeviceQueueFamilyProperties(c.physical,&queue_count,queues);
   unsigned family=queue_count;
   for(unsigned i=0;i<queue_count;i++)
      if((queues[i].queueFlags&(VK_QUEUE_COMPUTE_BIT|VK_QUEUE_SPARSE_BINDING_BIT))==
         (VK_QUEUE_COMPUTE_BIT|VK_QUEUE_SPARSE_BINDING_BIT)){family=i;break;}
   free(queues);REQUIRE(family<queue_count);
   float priority=1;
   VkDeviceQueueCreateInfo qci={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
      .queueFamilyIndex=family,.queueCount=1,.pQueuePriorities=&priority};
   VkPhysicalDeviceFeatures enabled={.robustBufferAccess=VK_TRUE,.sparseBinding=VK_TRUE,
      .sparseResidencyBuffer=VK_TRUE,.sparseResidencyAliased=VK_TRUE,.shaderResourceResidency=VK_TRUE};
   texel=(VkPhysicalDeviceTexelBufferAlignmentFeaturesEXT){
      .sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TEXEL_BUFFER_ALIGNMENT_FEATURES_EXT,.texelBufferAlignment=VK_TRUE};
   const char *extension=VK_EXT_TEXEL_BUFFER_ALIGNMENT_EXTENSION_NAME;
   VkDeviceCreateInfo dci={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,.pNext=&texel,
      .queueCreateInfoCount=1,.pQueueCreateInfos=&qci,.pEnabledFeatures=&enabled,
      .enabledExtensionCount=1,.ppEnabledExtensionNames=&extension};
   VK_CHECK(vkCreateDevice(c.physical,&dci,NULL,&c.device));vkGetDeviceQueue(c.device,family,0,&c.queue);
   fprintf(stderr,"LIMEN_SPARSE_STATUS_TEXEL_FEATURES sparseBinding=1 sparseResidencyBuffer=1 sparseResidencyAliased=1 shaderResourceResidency=1 robustBufferAccess=1 texelBufferAlignment=1 all_other_features=0\n");
   printf("{\"kind\":\"profile\",\"resident_data_zero\":true,\"base_page\":4095,\"format\":%u,\"texel_bytes\":%u,\"storage\":%s,\"residency_instructions\":%s,\"nonresident_strict_advertised\":%s,\"queue_family\":%u,\"driver_id\":%u}\n",
      format,texel_bytes,storage?"true":"false",status?"true":"false",
      properties.properties.sparseProperties.residencyNonResidentStrict?"true":"false",family,driver.driverID);

   VkCommandPoolCreateInfo cpci={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
      .queueFamilyIndex=family,.flags=VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT};
   VkCommandPool commands;VK_CHECK(vkCreateCommandPool(c.device,&cpci,NULL,&commands));
   VkCommandBufferAllocateInfo cbai={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
      .commandPool=commands,.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,.commandBufferCount=1};
   VK_CHECK(vkAllocateCommandBuffers(c.device,&cbai,&c.cmd));
   VkBufferCreateFlags sparse=VK_BUFFER_CREATE_SPARSE_BINDING_BIT |
      VK_BUFFER_CREATE_SPARSE_RESIDENCY_BIT|VK_BUFFER_CREATE_SPARSE_ALIASED_BIT;
   VkBuffer source=make_buffer(&c,(BASE_PAGE+3)*PAGE,VK_BUFFER_USAGE_TRANSFER_DST_BIT |
      VK_BUFFER_USAGE_UNIFORM_TEXEL_BUFFER_BIT|VK_BUFFER_USAGE_STORAGE_TEXEL_BUFFER_BIT,sparse);
   VkBuffer alias=make_buffer(&c,PAGE,VK_BUFFER_USAGE_STORAGE_TEXEL_BUFFER_BIT,sparse);
   VkMemoryRequirements source_req,alias_req;
   vkGetBufferMemoryRequirements(c.device,source,&source_req);vkGetBufferMemoryRequirements(c.device,alias,&alias_req);
   REQUIRE(source_req.alignment==PAGE && alias_req.alignment==PAGE);
   VkDeviceMemory backing=allocate(&c,3*PAGE,source_req.memoryTypeBits&alias_req.memoryTypeBits,
      VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
   VkSparseMemoryBind source_binds[3];
   for(unsigned i=0;i<3;i++)source_binds[i]=(VkSparseMemoryBind){
      .resourceOffset=(VkDeviceSize)(BASE_PAGE+i)*PAGE,.size=PAGE,.memory=backing,.memoryOffset=(VkDeviceSize)i*PAGE};
   VkSparseMemoryBind alias_bind={.resourceOffset=0,.size=PAGE,.memory=backing,.memoryOffset=2*PAGE};
   VkSparseBufferMemoryBindInfo bindings[2]={{source,3,source_binds},{alias,1,&alias_bind}};
   sparse_bind(&c,2,bindings);
   VkBuffer staging=make_buffer(&c,3*PAGE,VK_BUFFER_USAGE_TRANSFER_SRC_BIT,0);
   VkBuffer output=make_buffer(&c,WORDS*4,VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,0);
   VkDeviceMemory staging_memory=host_buffer_memory(&c,staging),output_memory=host_buffer_memory(&c,output);
   uint32_t *initial,*actual;
   VK_CHECK(vkMapMemory(c.device,staging_memory,0,VK_WHOLE_SIZE,0,(void**)&initial));
   VK_CHECK(vkMapMemory(c.device,output_memory,0,VK_WHOLE_SIZE,0,(void**)&actual));
   for(unsigned p=0;p<3;p++)for(unsigned w=0;w<PAGE/4;w++)initial[p*(PAGE/4)+w]=seed(p,w);
   begin(&c);
   barrier(&c,VK_PIPELINE_STAGE_HOST_BIT,VK_ACCESS_HOST_WRITE_BIT,
      VK_PIPELINE_STAGE_TRANSFER_BIT,VK_ACCESS_TRANSFER_READ_BIT);
   VkBufferCopy copy={.dstOffset=(VkDeviceSize)BASE_PAGE*PAGE,.size=3*PAGE};vkCmdCopyBuffer(c.cmd,staging,source,1,&copy);
   barrier(&c,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_ACCESS_TRANSFER_WRITE_BIT,
      VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_ACCESS_SHADER_READ_BIT|VK_ACCESS_SHADER_WRITE_BIT);
   submit(&c);

   FILE *file=fopen(argv[1],"rb");REQUIRE(file);
   REQUIRE(fseek(file,0,SEEK_END)==0);long size=ftell(file);rewind(file);REQUIRE(size>0 && size%4==0);
   uint32_t *code=malloc((size_t)size);REQUIRE(code && fread(code,1,(size_t)size,file)==(size_t)size);
   fclose(file);
   VkShaderModuleCreateInfo smci={.sType=VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
      .codeSize=(size_t)size,.pCode=code};
   VkShaderModule shader;VK_CHECK(vkCreateShaderModule(c.device,&smci,NULL,&shader));free(code);
   VkDescriptorType input_type=storage?VK_DESCRIPTOR_TYPE_STORAGE_TEXEL_BUFFER:VK_DESCRIPTOR_TYPE_UNIFORM_TEXEL_BUFFER;
   VkDescriptorSetLayoutBinding layout_bindings[3]={
      {0,input_type,1,VK_SHADER_STAGE_COMPUTE_BIT,NULL},
      {1,VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,1,VK_SHADER_STAGE_COMPUTE_BIT,NULL},
      {2,VK_DESCRIPTOR_TYPE_STORAGE_TEXEL_BUFFER,1,VK_SHADER_STAGE_COMPUTE_BIT,NULL}};
   VkDescriptorSetLayoutCreateInfo slci={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
      .bindingCount=3,.pBindings=layout_bindings};
   VkDescriptorSetLayout set_layout;VK_CHECK(vkCreateDescriptorSetLayout(c.device,&slci,NULL,&set_layout));
   VkPushConstantRange push={VK_SHADER_STAGE_COMPUTE_BIT,0,16};
   VkPipelineLayoutCreateInfo plci={.sType=VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
      .setLayoutCount=1,.pSetLayouts=&set_layout,.pushConstantRangeCount=1,.pPushConstantRanges=&push};
   VkPipelineLayout layout;VK_CHECK(vkCreatePipelineLayout(c.device,&plci,NULL,&layout));
   VkComputePipelineCreateInfo pipeline_info={.sType=VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
      .layout=layout,.stage={.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
         .stage=VK_SHADER_STAGE_COMPUTE_BIT,.module=shader,.pName="main"}};
   VkPipeline pipeline;VK_CHECK(vkCreateComputePipelines(c.device,VK_NULL_HANDLE,1,&pipeline_info,NULL,&pipeline));
   VkDescriptorPoolSize pool_sizes[3]={{VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,1},
      {VK_DESCRIPTOR_TYPE_STORAGE_TEXEL_BUFFER,storage?2:1},
      {VK_DESCRIPTOR_TYPE_UNIFORM_TEXEL_BUFFER,1}};
   VkDescriptorPoolCreateInfo dpci={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
      .maxSets=1,.poolSizeCount=storage?2:3,.pPoolSizes=pool_sizes};
   VkDescriptorPool pool;VK_CHECK(vkCreateDescriptorPool(c.device,&dpci,NULL,&pool));
   VkDescriptorSetAllocateInfo dsai={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
      .descriptorPool=pool,.descriptorSetCount=1,.pSetLayouts=&set_layout};
   VkDescriptorSet set;VK_CHECK(vkAllocateDescriptorSets(c.device,&dsai,&set));
   VkBufferView views[2]={view(&c,source,format,(BASE_PAGE+1)*PAGE-2*texel_bytes,4*texel_bytes),
      view(&c,source,format,(BASE_PAGE+1)*PAGE-texel_bytes,6*texel_bytes)};
   VkBufferView alias_view=view(&c,alias,format,0,PAGE);
   VkDescriptorBufferInfo out_info={output,0,WORDS*4};
   VkWriteDescriptorSet writes[3]={
      {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=set,.dstBinding=0,
       .descriptorCount=1,.descriptorType=input_type,.pTexelBufferView=&views[0]},
      {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=set,.dstBinding=1,
       .descriptorCount=1,.descriptorType=VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,.pBufferInfo=&out_info},
      {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=set,.dstBinding=2,
       .descriptorCount=1,.descriptorType=VK_DESCRIPTOR_TYPE_STORAGE_TEXEL_BUFFER,.pTexelBufferView=&alias_view}};
   vkUpdateDescriptorSets(c.device,3,writes,0,NULL);
   unsigned failures=0,checked_total=0,guards_total=0,residency_total=0;
   const char *names[]={"mapped-offset","descriptor-update","unmapped-same-view","remapped-same-view","alias-write-visible"};
   for(unsigned phase=0;phase<5;phase++){
      unsigned count=phase?6:4,offset=(BASE_PAGE+1)*PAGE-(phase?texel_bytes:2*texel_bytes);
      if(phase==1){writes[0].pTexelBufferView=&views[1];vkUpdateDescriptorSets(c.device,1,writes,0,NULL);}
      if(phase==2 || phase==3){
         VkSparseMemoryBind rebind={.resourceOffset=(BASE_PAGE+1)*PAGE,.size=PAGE,
            .memory=phase==2?VK_NULL_HANDLE:backing,.memoryOffset=phase==2?0:2*PAGE};
         VkSparseBufferMemoryBindInfo rebind_info={source,1,&rebind};sparse_bind(&c,1,&rebind_info);
      }
      for(unsigned i=0;i<WORDS;i++)actual[i]=0xcafe0000u+i;
      begin(&c);
      barrier(&c,VK_PIPELINE_STAGE_HOST_BIT,VK_ACCESS_HOST_WRITE_BIT,
         VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_ACCESS_SHADER_READ_BIT|VK_ACCESS_SHADER_WRITE_BIT);
      vkCmdBindPipeline(c.cmd,VK_PIPELINE_BIND_POINT_COMPUTE,pipeline);
      vkCmdBindDescriptorSets(c.cmd,VK_PIPELINE_BIND_POINT_COMPUTE,layout,0,1,&set,0,NULL);
      uint32_t parameters[4]={0,count,2,0};
      if(phase==4){
         parameters[0]=1;vkCmdPushConstants(c.cmd,layout,VK_SHADER_STAGE_COMPUTE_BIT,0,16,parameters);
         vkCmdDispatch(c.cmd,1,1,1);
         barrier(&c,VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_ACCESS_SHADER_WRITE_BIT,
            VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_ACCESS_SHADER_READ_BIT|VK_ACCESS_SHADER_WRITE_BIT);
         parameters[0]=0;
      }
      vkCmdPushConstants(c.cmd,layout,VK_SHADER_STAGE_COMPUTE_BIT,0,16,parameters);
      vkCmdDispatch(c.cmd,1,1,1);
      barrier(&c,VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_ACCESS_SHADER_WRITE_BIT,
         VK_PIPELINE_STAGE_HOST_BIT,VK_ACCESS_HOST_READ_BIT);
      submit(&c);
      unsigned mismatches=0,checked=0,guards=0,residency_checks=0,undefined=0;
      for(unsigned i=0;i<count;i++){
         unsigned byte=offset+i*texel_bytes,virtual_page=byte/PAGE-BASE_PAGE,word=(byte%PAGE)/4;
         int physical_page=virtual_page==0?0:phase==2?-1:phase>=3?2:1;
         if(physical_page<0)undefined++;
         for(unsigned component=0;component<4;component++){
            if(physical_page<0)continue;
            uint32_t expected=component==3?1:0;
            if(rgba || component==0){
               expected=seed((unsigned)physical_page,word+component);
               if(phase==4 && physical_page==2 && word==2*texel_bytes/4)
                  expected=0xace10000u+component;
            }
            checked++;
            if(actual[4*i+component]!=expected){
               if(mismatches<12)fprintf(stderr,"phase=%u texel=%u component=%u actual=%08x expected=%08x\n",
                  phase,i,component,actual[4*i+component],expected);
               mismatches++;
            }
         }
         if(status){
            residency_checks++;uint32_t expected=physical_page>=0;
            if(actual[64+i]!=expected){
               if(mismatches<12)fprintf(stderr,"phase=%u texel=%u residency=%u expected=%u\n",phase,i,actual[64+i],expected);
               mismatches++;
            }
         }
      }
      checked++;if(actual[96]!=count)mismatches++;
      for(unsigned i=0;i<WORDS;i++){
         if(i<count*4 || (i>=64 && i<64+count) || i==96)continue;
         guards++;if(actual[i]!=0xcafe0000u+i)mismatches++;
      }
      checked_total+=checked;guards_total+=guards;residency_total+=residency_checks;failures+=mismatches;
      printf("{\"kind\":\"phase\",\"name\":\"%s\",\"view_offset\":%u,\"texel_count\":%u,\"checked_words\":%u,\"guard_words\":%u,\"residency_checks\":%u,\"undefined_hole_texels\":%u,\"descriptor_generation\":%u,\"mismatches\":%u}\n",
         names[phase],offset,count,checked,guards,residency_checks,undefined,phase?2:1,mismatches);
   }
   printf("{\"kind\":\"summary\",\"phases\":5,\"checked_words\":%u,\"guard_words\":%u,\"residency_checks\":%u,\"mismatches\":%u,\"output_verified\":%s,\"nonresident_zero_checked\":false}\n",
      checked_total,guards_total,residency_total,failures,failures?"false":"true");
   vkDestroyDescriptorPool(c.device,pool,NULL);vkDestroyPipeline(c.device,pipeline,NULL);
   vkDestroyPipelineLayout(c.device,layout,NULL);vkDestroyDescriptorSetLayout(c.device,set_layout,NULL);
   vkDestroyShaderModule(c.device,shader,NULL);
   vkDestroyBufferView(c.device,views[0],NULL);vkDestroyBufferView(c.device,views[1],NULL);
   vkDestroyBufferView(c.device,alias_view,NULL);
   vkUnmapMemory(c.device,staging_memory);vkUnmapMemory(c.device,output_memory);
   vkDestroyBuffer(c.device,staging,NULL);vkDestroyBuffer(c.device,output,NULL);
   vkDestroyBuffer(c.device,source,NULL);vkDestroyBuffer(c.device,alias,NULL);
   vkFreeMemory(c.device,staging_memory,NULL);vkFreeMemory(c.device,output_memory,NULL);
   vkFreeMemory(c.device,backing,NULL);vkDestroyCommandPool(c.device,commands,NULL);
   vkDestroyDevice(c.device,NULL);vkDestroyInstance(instance,NULL);
   return failures?1:0;
}
