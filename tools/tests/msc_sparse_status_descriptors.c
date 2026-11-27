/* Focused sparse texel descriptor ABI control, derived from the v1 status fixture.
 * Copy high-page metadata; snapshot four pushed views in one command buffer;
 * overwrite an unmapped sparse view with dense and null views.
 * Null data/query zeros are normative Vulkan checks. Null residency false is
 * Limen/MSL parity policy, not a claimed Vulkan conformance oracle.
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
#define CASES 8u
#define COUNT 2u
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
static int unsupported(const char *reason)
{
   printf("{\"kind\":\"unsupported\",\"reason\":\"%s\"}\n",reason);
   return 77;
}
static int has_extension(VkPhysicalDevice physical,const char *name)
{
   uint32_t count=0;
   VK_CHECK(vkEnumerateDeviceExtensionProperties(physical,NULL,&count,NULL));
   VkExtensionProperties *extensions=calloc(count,sizeof(*extensions));
   REQUIRE(extensions);
   VK_CHECK(vkEnumerateDeviceExtensionProperties(physical,NULL,&count,extensions));
   int found=0;
   for(uint32_t i=0;i<count;i++)found|=!strcmp(extensions[i].extensionName,name);
   free(extensions);
   return found;
}
static void write_input(struct context *c,VkDescriptorSet set,
                        VkDescriptorType type,VkBufferView input)
{
   VkWriteDescriptorSet write={.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
      .dstSet=set,.dstBinding=0,.descriptorCount=1,.descriptorType=type,
      .pTexelBufferView=&input};
   vkUpdateDescriptorSets(c->device,1,&write,0,NULL);
}
static void copy_input(struct context *c,VkDescriptorSet dst,VkDescriptorSet src)
{
   VkCopyDescriptorSet copy={.sType=VK_STRUCTURE_TYPE_COPY_DESCRIPTOR_SET,
      .srcSet=src,.srcBinding=0,.dstSet=dst,.dstBinding=0,.descriptorCount=1};
   vkUpdateDescriptorSets(c->device,0,NULL,1,&copy);
}
static void dispatch(struct context *c,VkPipelineLayout layout)
{
   uint32_t parameters[4]={0,COUNT,0,0};
   vkCmdPushConstants(c->cmd,layout,VK_SHADER_STAGE_COMPUTE_BIT,0,16,parameters);
   vkCmdDispatch(c->cmd,1,1,1);
}
static unsigned check_slice(const uint32_t *actual,unsigned index,
                            unsigned *words_total,unsigned *guards_total,
                            unsigned *residency_total)
{
   const char *names[CASES]={"copy-mapped-high-page","copy-unmapped-high-page",
      "copy-sparse-to-dense","copy-sparse-to-null","push-mapped-high-page",
      "push-unmapped-high-page","push-sparse-to-dense","push-sparse-to-null"};
   unsigned kind=index%4;
   unsigned failures=0,words=0,guards=0;
   for(unsigned i=0;i<COUNT;i++){
      if(kind!=1){
         for(unsigned component=0;component<4;component++){
            uint32_t expected=kind==2?0xdede0004u+i*4+component:0;
            words++;
            if(actual[i*4+component]!=expected){
               fprintf(stderr,"case=%s texel=%u component=%u actual=%08x expected=%08x\n",
                  names[index],i,component,actual[i*4+component],expected);
               failures++;
            }
         }
      }
      uint32_t expected_status=(kind==1 || kind==3)?0:1;
      if(actual[64+i]!=expected_status){
         fprintf(stderr,"case=%s texel=%u status=%u expected=%u\n",
            names[index],i,actual[64+i],expected_status);
         failures++;
      }
   }
   words++;
   unsigned expected_size=kind==3?0:COUNT;
   if(actual[96]!=expected_size){
      fprintf(stderr,"case=%s size=%u expected=%u\n",names[index],actual[96],expected_size);
      failures++;
   }
   for(unsigned i=0;i<WORDS;i++){
      if(i<COUNT*4 || (i>=64 && i<64+COUNT) || i==96)continue;
      guards++;
      if(actual[i]!=0xcafe0000u+index*WORDS+i)failures++;
   }
   *words_total+=words;*guards_total+=guards;*residency_total+=COUNT;
   printf("{\"kind\":\"case\",\"name\":\"%s\",\"defined_words\":%u,\"guard_words\":%u,\"residency_checks\":2,\"undefined_texels\":%u,\"residency\":[%u,%u],\"size\":%u,\"mismatches\":%u,\"residency_semantics\":\"%s\"}\n",
      names[index],words,guards,kind==1?COUNT:0,actual[64],actual[65],actual[96],failures,
       kind==3?"limen_msl_null_parity":"vulkan_mapped_residency");
   return failures;
}
int main(int argc,char **argv)
{
   setvbuf(stdout,NULL,_IOLBF,0);
   if(argc!=3)return 2;
   unsigned storage=(unsigned)strtoul(argv[2],NULL,10);
   REQUIRE(storage<=1);
   const VkFormat format=VK_FORMAT_R32G32B32A32_UINT;
   const VkDescriptorType input_type=storage?VK_DESCRIPTOR_TYPE_STORAGE_TEXEL_BUFFER:
      VK_DESCRIPTOR_TYPE_UNIFORM_TEXEL_BUFFER;
   VkApplicationInfo app={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,.apiVersion=VK_API_VERSION_1_3};
   const char *portability=VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
   VkInstanceCreateInfo ici={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
      .pApplicationInfo=&app,.flags=VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,
      .enabledExtensionCount=1,.ppEnabledExtensionNames=&portability};
   VkInstance instance;VK_CHECK(vkCreateInstance(&ici,NULL,&instance));
   struct context c={0};uint32_t physical_count=1;
   VK_CHECK(vkEnumeratePhysicalDevices(instance,&physical_count,&c.physical));
   VkPhysicalDevicePushDescriptorPropertiesKHR pushed={
      .sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PUSH_DESCRIPTOR_PROPERTIES_KHR};
   VkPhysicalDeviceDriverProperties driver={
      .sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES,.pNext=&pushed};
   VkPhysicalDeviceTexelBufferAlignmentPropertiesEXT alignment={
      .sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TEXEL_BUFFER_ALIGNMENT_PROPERTIES_EXT,.pNext=&driver};
   VkPhysicalDeviceProperties2 props={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,.pNext=&alignment};
   vkGetPhysicalDeviceProperties2(c.physical,&props);
   REQUIRE(driver.driverID==VK_DRIVER_ID_MESA_KOSMICKRISP);
   if(props.properties.limits.sparseAddressSpaceSize<(VkDeviceSize)(BASE_PAGE+2)*PAGE)
      return unsupported("insufficient sparse address space");
   const char *extensions[]={VK_EXT_TEXEL_BUFFER_ALIGNMENT_EXTENSION_NAME,
      VK_EXT_ROBUSTNESS_2_EXTENSION_NAME,VK_KHR_PUSH_DESCRIPTOR_EXTENSION_NAME};
   for(unsigned i=0;i<3;i++)
      if(!has_extension(c.physical,extensions[i]))return unsupported(extensions[i]);
   VkPhysicalDeviceTexelBufferAlignmentFeaturesEXT texel={
      .sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TEXEL_BUFFER_ALIGNMENT_FEATURES_EXT};
   VkPhysicalDeviceRobustness2FeaturesEXT robust={
      .sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ROBUSTNESS_2_FEATURES_EXT,.pNext=&texel};
   VkPhysicalDeviceFeatures2 supported={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,.pNext=&robust};
   vkGetPhysicalDeviceFeatures2(c.physical,&supported);
   if(!supported.features.sparseBinding || !supported.features.sparseResidencyBuffer ||
      !supported.features.shaderResourceResidency || !supported.features.robustBufferAccess ||
      !texel.texelBufferAlignment || !robust.nullDescriptor || pushed.maxPushDescriptors<3)
      return unsupported("required sparse, residency, null or push feature absent");
   if(!alignment.uniformTexelBufferOffsetSingleTexelAlignment ||
      !alignment.storageTexelBufferOffsetSingleTexelAlignment)
      return unsupported("single-texel offset alignment absent");
   VkFormatProperties formats;vkGetPhysicalDeviceFormatProperties(c.physical,format,&formats);
   VkFormatFeatureFlags required=VK_FORMAT_FEATURE_STORAGE_TEXEL_BUFFER_BIT |
      (storage?0:VK_FORMAT_FEATURE_UNIFORM_TEXEL_BUFFER_BIT);
   if((formats.bufferFeatures&required)!=required)return unsupported("RGBA32_UINT texel format absent");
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
      .sparseResidencyBuffer=VK_TRUE,.shaderResourceResidency=VK_TRUE};
   texel=(VkPhysicalDeviceTexelBufferAlignmentFeaturesEXT){
      .sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TEXEL_BUFFER_ALIGNMENT_FEATURES_EXT,.texelBufferAlignment=VK_TRUE};
   robust=(VkPhysicalDeviceRobustness2FeaturesEXT){
      .sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ROBUSTNESS_2_FEATURES_EXT,.pNext=&texel,.nullDescriptor=VK_TRUE};
   VkDeviceCreateInfo dci={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,.pNext=&robust,
      .queueCreateInfoCount=1,.pQueueCreateInfos=&qci,.pEnabledFeatures=&enabled,
      .enabledExtensionCount=3,.ppEnabledExtensionNames=extensions};
   VK_CHECK(vkCreateDevice(c.physical,&dci,NULL,&c.device));
   vkGetDeviceQueue(c.device,family,0,&c.queue);
   PFN_vkCmdPushDescriptorSetKHR push_descriptor=
      (PFN_vkCmdPushDescriptorSetKHR)vkGetDeviceProcAddr(c.device,"vkCmdPushDescriptorSetKHR");
   REQUIRE(push_descriptor);
   fprintf(stderr,"LIMEN_SPARSE_STATUS_DESCRIPTOR_FEATURES sparseBinding=1 sparseResidencyBuffer=1 shaderResourceResidency=1 robustBufferAccess=1 texelBufferAlignment=1 nullDescriptor=1 push_descriptor_extension=1 all_other_features=0\n");
   printf("{\"kind\":\"profile\",\"format\":%u,\"storage\":%s,\"first_pages\":[4095,4096],\"resident_data_zero\":true,\"null_descriptor\":true,\"push_snapshots_in_one_command_buffer\":4,\"copy_operations\":5,\"push_operations\":5,\"nonresident_strict_advertised\":%s,\"driver_id\":%u}\n",
      format,storage?"true":"false",props.properties.sparseProperties.residencyNonResidentStrict?"true":"false",driver.driverID);
   VkCommandPoolCreateInfo cpci={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
      .queueFamilyIndex=family,.flags=VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT};
   VkCommandPool commands;VK_CHECK(vkCreateCommandPool(c.device,&cpci,NULL,&commands));
   VkCommandBufferAllocateInfo cbai={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
      .commandPool=commands,.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,.commandBufferCount=1};
   VK_CHECK(vkAllocateCommandBuffers(c.device,&cbai,&c.cmd));
   VkBuffer source=make_buffer(&c,(VkDeviceSize)(BASE_PAGE+2)*PAGE,
      VK_BUFFER_USAGE_TRANSFER_DST_BIT|VK_BUFFER_USAGE_UNIFORM_TEXEL_BUFFER_BIT|
      VK_BUFFER_USAGE_STORAGE_TEXEL_BUFFER_BIT,
      VK_BUFFER_CREATE_SPARSE_BINDING_BIT|VK_BUFFER_CREATE_SPARSE_RESIDENCY_BIT);
   VkMemoryRequirements source_req;vkGetBufferMemoryRequirements(c.device,source,&source_req);
   REQUIRE(source_req.alignment==PAGE);
   VkDeviceMemory backing=allocate(&c,PAGE,source_req.memoryTypeBits,VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
   VkSparseMemoryBind source_bind={.resourceOffset=(VkDeviceSize)BASE_PAGE*PAGE,
      .size=PAGE,.memory=backing};
   VkSparseBufferMemoryBindInfo sparse_info={source,1,&source_bind};
   sparse_bind(&c,1,&sparse_info);
   VkBuffer dense=make_buffer(&c,PAGE,VK_BUFFER_USAGE_UNIFORM_TEXEL_BUFFER_BIT|
      VK_BUFFER_USAGE_STORAGE_TEXEL_BUFFER_BIT,0);
   VkDeviceSize align=props.properties.limits.minStorageBufferOffsetAlignment;
   REQUIRE(align && (align&(align-1))==0);
   VkDeviceSize slice_size=(WORDS*4+align-1)&~(align-1);
   REQUIRE(slice_size<=PAGE);
   VkBuffer output=make_buffer(&c,CASES*slice_size,VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,0);
   VkDeviceMemory dense_memory=host_buffer_memory(&c,dense),output_memory=host_buffer_memory(&c,output);
   uint32_t *dense_data,*actual;
   VK_CHECK(vkMapMemory(c.device,dense_memory,0,VK_WHOLE_SIZE,0,(void**)&dense_data));
   VK_CHECK(vkMapMemory(c.device,output_memory,0,VK_WHOLE_SIZE,0,(void**)&actual));
   for(unsigned i=0;i<PAGE/4;i++)dense_data[i]=0xdede0000u+i;
   for(unsigned i=0;i<CASES;i++)for(unsigned w=0;w<WORDS;w++)
      actual[i*(slice_size/4)+w]=0xcafe0000u+i*WORDS+w;
   fprintf(stderr,"LIMEN_SPARSE_STATUS_PHASE begin=fill\n");
   begin(&c);
   vkCmdFillBuffer(c.cmd,source,(VkDeviceSize)BASE_PAGE*PAGE,PAGE,0);
   barrier(&c,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_ACCESS_TRANSFER_WRITE_BIT,
      VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_ACCESS_SHADER_READ_BIT);
   submit(&c);
   fprintf(stderr,"LIMEN_SPARSE_STATUS_PHASE end=fill\n");
   VkBufferView views[4]={view(&c,source,format,(VkDeviceSize)BASE_PAGE*PAGE+16,COUNT*16),
      view(&c,source,format,(VkDeviceSize)(BASE_PAGE+1)*PAGE+32,COUNT*16),
      view(&c,dense,format,16,COUNT*16),VK_NULL_HANDLE};
   FILE *file=fopen(argv[1],"rb");REQUIRE(file);
   REQUIRE(fseek(file,0,SEEK_END)==0);long size=ftell(file);rewind(file);
   REQUIRE(size>0 && size%4==0);
   uint32_t *code=malloc((size_t)size);REQUIRE(code && fread(code,1,(size_t)size,file)==(size_t)size);
   fclose(file);
   VkShaderModuleCreateInfo smci={.sType=VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
      .codeSize=(size_t)size,.pCode=code};
   VkShaderModule shader;VK_CHECK(vkCreateShaderModule(c.device,&smci,NULL,&shader));free(code);
   VkDescriptorSetLayoutBinding bindings[3]={
      {0,input_type,1,VK_SHADER_STAGE_COMPUTE_BIT,NULL},
      {1,VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,1,VK_SHADER_STAGE_COMPUTE_BIT,NULL},
      {2,VK_DESCRIPTOR_TYPE_STORAGE_TEXEL_BUFFER,1,VK_SHADER_STAGE_COMPUTE_BIT,NULL}};
   VkDescriptorSetLayout set_layout[2];VkPipelineLayout layout[2];VkPipeline pipeline[2];
   for(unsigned pushed_set=0;pushed_set<2;pushed_set++){
      VkDescriptorSetLayoutCreateInfo slci={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
         .flags=pushed_set?VK_DESCRIPTOR_SET_LAYOUT_CREATE_PUSH_DESCRIPTOR_BIT_KHR:0,
         .bindingCount=3,.pBindings=bindings};
      VK_CHECK(vkCreateDescriptorSetLayout(c.device,&slci,NULL,&set_layout[pushed_set]));
      VkPushConstantRange push={VK_SHADER_STAGE_COMPUTE_BIT,0,16};
      VkPipelineLayoutCreateInfo plci={.sType=VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
         .setLayoutCount=1,.pSetLayouts=&set_layout[pushed_set],.pushConstantRangeCount=1,.pPushConstantRanges=&push};
      VK_CHECK(vkCreatePipelineLayout(c.device,&plci,NULL,&layout[pushed_set]));
      VkComputePipelineCreateInfo pci={.sType=VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
         .layout=layout[pushed_set],.stage={.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
            .stage=VK_SHADER_STAGE_COMPUTE_BIT,.module=shader,.pName="main"}};
      fprintf(stderr,"LIMEN_SPARSE_STATUS_PHASE begin=%s\n",pushed_set?"push_pipeline":"ordinary_pipeline");
      VK_CHECK(vkCreateComputePipelines(c.device,VK_NULL_HANDLE,1,&pci,NULL,&pipeline[pushed_set]));
      fprintf(stderr,"LIMEN_SPARSE_STATUS_PHASE end=%s\n",pushed_set?"push_pipeline":"ordinary_pipeline");
   }
   VkDescriptorPoolSize pool_sizes[3]={{VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,2},
      {VK_DESCRIPTOR_TYPE_STORAGE_TEXEL_BUFFER,storage?4:2},{VK_DESCRIPTOR_TYPE_UNIFORM_TEXEL_BUFFER,2}};
   VkDescriptorPoolCreateInfo dpci={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
      .maxSets=2,.poolSizeCount=storage?2:3,.pPoolSizes=pool_sizes};
   VkDescriptorPool pool;VK_CHECK(vkCreateDescriptorPool(c.device,&dpci,NULL,&pool));
   VkDescriptorSetLayout layouts[2]={set_layout[0],set_layout[0]};VkDescriptorSet sets[2];
   VkDescriptorSetAllocateInfo dsai={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
      .descriptorPool=pool,.descriptorSetCount=2,.pSetLayouts=layouts};
   VK_CHECK(vkAllocateDescriptorSets(c.device,&dsai,sets));
   VkDescriptorBufferInfo output_info={output,0,WORDS*4};
   VkWriteDescriptorSet writes[3]={
      {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=sets[1],.dstBinding=0,
       .descriptorCount=1,.descriptorType=input_type,.pTexelBufferView=&views[1]},
      {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=sets[1],.dstBinding=1,
       .descriptorCount=1,.descriptorType=VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,.pBufferInfo=&output_info},
      {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=sets[1],.dstBinding=2,
       .descriptorCount=1,.descriptorType=VK_DESCRIPTOR_TYPE_STORAGE_TEXEL_BUFFER,.pTexelBufferView=&views[2]}};
   vkUpdateDescriptorSets(c.device,3,writes,0,NULL);
   fprintf(stderr,"LIMEN_SPARSE_STATUS_PHASE begin=dispatches\n");
   for(unsigned i=0;i<4;i++){
      if(i==3){write_input(&c,sets[0],input_type,views[1]);copy_input(&c,sets[1],sets[0]);}
      write_input(&c,sets[0],input_type,views[i]);copy_input(&c,sets[1],sets[0]);
      output_info.offset=i*slice_size;vkUpdateDescriptorSets(c.device,1,&writes[1],0,NULL);
      begin(&c);
      barrier(&c,VK_PIPELINE_STAGE_HOST_BIT,VK_ACCESS_HOST_WRITE_BIT,
         VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_ACCESS_SHADER_READ_BIT|VK_ACCESS_SHADER_WRITE_BIT);
      vkCmdBindPipeline(c.cmd,VK_PIPELINE_BIND_POINT_COMPUTE,pipeline[0]);
      vkCmdBindDescriptorSets(c.cmd,VK_PIPELINE_BIND_POINT_COMPUTE,layout[0],0,1,&sets[1],0,NULL);
      dispatch(&c,layout[0]);
      barrier(&c,VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_ACCESS_SHADER_WRITE_BIT,
         VK_PIPELINE_STAGE_HOST_BIT,VK_ACCESS_HOST_READ_BIT);
      submit(&c);
   }
   begin(&c);
   barrier(&c,VK_PIPELINE_STAGE_HOST_BIT,VK_ACCESS_HOST_WRITE_BIT,
      VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_ACCESS_SHADER_READ_BIT|VK_ACCESS_SHADER_WRITE_BIT);
   vkCmdBindPipeline(c.cmd,VK_PIPELINE_BIND_POINT_COMPUTE,pipeline[1]);
   for(unsigned i=0;i<3;i++)writes[i].dstSet=VK_NULL_HANDLE;
   for(unsigned i=0;i<4;i++){
      if(i==3){
         writes[0].pTexelBufferView=&views[1];
         push_descriptor(c.cmd,VK_PIPELINE_BIND_POINT_COMPUTE,layout[1],0,1,writes);
      }
      output_info.offset=(i+4)*slice_size;writes[0].pTexelBufferView=&views[i];
      push_descriptor(c.cmd,VK_PIPELINE_BIND_POINT_COMPUTE,layout[1],0,i?2:3,writes);
      dispatch(&c,layout[1]);
   }
   barrier(&c,VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_ACCESS_SHADER_WRITE_BIT,
      VK_PIPELINE_STAGE_HOST_BIT,VK_ACCESS_HOST_READ_BIT);
   submit(&c);
   fprintf(stderr,"LIMEN_SPARSE_STATUS_PHASE end=dispatches\n");
   unsigned failures=0,words=0,guards=0,residency=0;
   for(unsigned i=0;i<CASES;i++)failures+=check_slice(actual+i*(slice_size/4),i,&words,&guards,&residency);
   printf("{\"kind\":\"summary\",\"cases\":8,\"defined_words\":%u,\"guard_words\":%u,\"residency_checks\":%u,\"mismatches\":%u,\"output_verified\":%s,\"nonresident_zero_checked\":false,\"descriptor_templates_executed\":false,\"normative_residency_checks\":12,\"null_parity_checks\":4,\"null_residency_policy\":\"limen_msl_false_not_vulkan_conformance\"}\n",
      words,guards,residency,failures,failures?"false":"true");
   vkDestroyDescriptorPool(c.device,pool,NULL);
   for(unsigned i=0;i<2;i++){
      vkDestroyPipeline(c.device,pipeline[i],NULL);vkDestroyPipelineLayout(c.device,layout[i],NULL);
      vkDestroyDescriptorSetLayout(c.device,set_layout[i],NULL);
   }
   vkDestroyShaderModule(c.device,shader,NULL);
   for(unsigned i=0;i<3;i++)vkDestroyBufferView(c.device,views[i],NULL);
   vkUnmapMemory(c.device,dense_memory);vkUnmapMemory(c.device,output_memory);
   vkDestroyBuffer(c.device,source,NULL);vkDestroyBuffer(c.device,dense,NULL);vkDestroyBuffer(c.device,output,NULL);
   vkFreeMemory(c.device,backing,NULL);vkFreeMemory(c.device,dense_memory,NULL);vkFreeMemory(c.device,output_memory,NULL);
   vkDestroyCommandPool(c.device,commands,NULL);vkDestroyDevice(c.device,NULL);vkDestroyInstance(instance,NULL);
   return failures?1:0;
}
