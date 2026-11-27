/* Late update-after-bind descriptors must work when the application doesn't
 * re-record its command buffer. The observed-use option may re-encode inside
 * the driver. Only the sampler changes after vkEndCommandBuffer;
 * pipeline creation and recording happen before any custom sampler exists.
 * Assisted-by: LLM. SPDX-License-Identifier: MIT */
#define main texel_fixture_main
#include "msc_texel_buffers.c"
#undef main
#include <math.h>

#define ARMS 9u
#define WORDS 64u
#define REQUIRE(x) do { if(!(x)) { fprintf(stderr,"failed %s line=%u\n",#x,__LINE__); return 2; } } while(0)

static int submit_wait(VkDevice d,VkQueue q,VkCommandBuffer cmd) {
    VkSubmitInfo submit={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,.commandBufferCount=1,.pCommandBuffers=&cmd};
    VkFenceCreateInfo fi={.sType=VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    VkFence fence;CHECK(vkCreateFence(d,&fi,0,&fence));
    CHECK(vkQueueSubmit(q,1,&submit,fence));
    CHECK(vkWaitForFences(d,1,&fence,VK_TRUE,UINT64_C(10000000000)));
    vkDestroyFence(d,fence,0);return 0;
}
static uint32_t bits(unsigned kind,double value) {
    if(kind==1) return (uint32_t)value;
    if(kind==2) return (uint32_t)(int32_t)value;
    float f=(float)value;uint32_t word;memcpy(&word,&f,4);return word;
}
static void write_set(VkDevice d,VkDescriptorSet set,VkImageView view,VkSampler native,
                      VkSampler sampler,VkBuffer output,unsigned arm,unsigned separate,unsigned immutable) {
    VkDescriptorImageInfo images[2]={{native,view,VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL},
                                    {sampler,view,VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL}};
    VkDescriptorImageInfo texture={.imageView=view,.imageLayout=VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
    VkDescriptorBufferInfo out={output,arm*WORDS*4,WORDS*4};
    VkWriteDescriptorSet writes[3]={
        {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=set,.dstBinding=0,.descriptorCount=2,
         .descriptorType=separate?VK_DESCRIPTOR_TYPE_SAMPLER:VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,.pImageInfo=images},
        {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=set,.dstBinding=1,.descriptorCount=1,
         .descriptorType=VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,.pBufferInfo=&out},
        {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=set,.dstBinding=2,.descriptorCount=1,
         .descriptorType=VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE,.pImageInfo=&texture}};
    unsigned first=separate && immutable;
    vkUpdateDescriptorSets(d,(separate?3:2)-first,writes+first,0,0);
}
int main(int argc,char **argv) {
    if(argc!=6) return 2;
#ifdef LIMEN_USE_VOLK
    CHECK(volkInitialize());
#endif
    unsigned kind=(unsigned)strtoul(argv[2],0,10),separate=(unsigned)strtoul(argv[3],0,10),
             minlod=(unsigned)strtoul(argv[4],0,10),reduction=(unsigned)strtoul(argv[5],0,10);
    REQUIRE(kind<3 && separate<2 && minlod==0 && reduction==0);
    VkApplicationInfo app={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .pApplicationName="limen-lean-update-after-record",.apiVersion=VK_API_VERSION_1_3};
    const char *portability=VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
    VkInstanceCreateInfo ici={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,.pApplicationInfo=&app,
        .flags=VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,.enabledExtensionCount=1,.ppEnabledExtensionNames=&portability};
    VkInstance instance;CHECK(vkCreateInstance(&ici,0,&instance));
#ifdef LIMEN_USE_VOLK
    volkLoadInstance(instance);
#endif
    uint32_t count=1;VkPhysicalDevice physical;CHECK(vkEnumeratePhysicalDevices(instance,&count,&physical));REQUIRE(count==1);
    VkPhysicalDeviceDriverProperties driver={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
    VkPhysicalDeviceProperties2 props={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,.pNext=&driver};
    vkGetPhysicalDeviceProperties2(physical,&props);
    fprintf(stderr,"driverID=%u driverName=%s\n",driver.driverID,driver.driverName);
#ifdef LIMEN_USE_VOLK
    REQUIRE(driver.driverID==VK_DRIVER_ID_MESA_VENUS);
#else
    REQUIRE(driver.driverID==VK_DRIVER_ID_MESA_KOSMICKRISP);
#endif
    VkPhysicalDeviceRobustness2FeaturesEXT robustness={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ROBUSTNESS_2_FEATURES_EXT};
    VkPhysicalDeviceImageViewMinLodFeaturesEXT minimum={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_VIEW_MIN_LOD_FEATURES_EXT,.pNext=&robustness};
    VkPhysicalDeviceBorderColorSwizzleFeaturesEXT swizzle={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_BORDER_COLOR_SWIZZLE_FEATURES_EXT,.pNext=&minimum};
    VkPhysicalDeviceCustomBorderColorFeaturesEXT border={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_CUSTOM_BORDER_COLOR_FEATURES_EXT,.pNext=&swizzle};
    VkPhysicalDeviceVulkan12Features vulkan12={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,.pNext=&border};
    VkPhysicalDeviceFeatures2 features={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,.pNext=&vulkan12};
    vkGetPhysicalDeviceFeatures2(physical,&features);
    REQUIRE(border.customBorderColors && border.customBorderColorWithoutFormat && swizzle.borderColorSwizzle && vulkan12.samplerFilterMinmax && (!minlod||(minimum.minLod && robustness.robustImageAccess2)));
    REQUIRE(vulkan12.descriptorBindingSampledImageUpdateAfterBind);
    features.features=(VkPhysicalDeviceFeatures){0};
    vulkan12=(VkPhysicalDeviceVulkan12Features){.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,.pNext=&border,.samplerFilterMinmax=1,.descriptorBindingSampledImageUpdateAfterBind=1};
    border.customBorderColors=1;border.customBorderColorWithoutFormat=1;
    swizzle.borderColorSwizzle=1;swizzle.borderColorSwizzleFromImage=0;minimum.minLod=minlod;
    robustness=(VkPhysicalDeviceRobustness2FeaturesEXT){.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ROBUSTNESS_2_FEATURES_EXT,.robustImageAccess2=minlod};
    fprintf(stderr,"MSC_CUSTOM_BORDER_FEATURES customBorderColors=1 customBorderColorWithoutFormat=1 borderColorSwizzle=1 samplerFilterMinmax=1 minLod=%u robustImageAccess2=%u reduction=%u all_other_features=0\n",minlod,minlod,reduction);
    uint32_t families=0;vkGetPhysicalDeviceQueueFamilyProperties(physical,&families,0);
    VkQueueFamilyProperties *fp=calloc(families,sizeof(*fp));REQUIRE(fp);
    vkGetPhysicalDeviceQueueFamilyProperties(physical,&families,fp);
    uint32_t family=0;for(;family<families;family++) if((fp[family].queueFlags&(VK_QUEUE_COMPUTE_BIT|VK_QUEUE_GRAPHICS_BIT))==(VK_QUEUE_COMPUTE_BIT|VK_QUEUE_GRAPHICS_BIT)) break;
    free(fp);REQUIRE(family<families);
    float priority=1;
    VkDeviceQueueCreateInfo qi={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,.queueFamilyIndex=family,.queueCount=1,.pQueuePriorities=&priority};
    const char *extensions[]={VK_EXT_CUSTOM_BORDER_COLOR_EXTENSION_NAME,VK_EXT_BORDER_COLOR_SWIZZLE_EXTENSION_NAME,
        VK_EXT_IMAGE_VIEW_MIN_LOD_EXTENSION_NAME,VK_KHR_PUSH_DESCRIPTOR_EXTENSION_NAME,VK_EXT_ROBUSTNESS_2_EXTENSION_NAME};
    VkDeviceCreateInfo di={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,.pNext=&features,
        .queueCreateInfoCount=1,.pQueueCreateInfos=&qi,.enabledExtensionCount=5,.ppEnabledExtensionNames=extensions};
    VkDevice d;CHECK(vkCreateDevice(physical,&di,0,&d));
#ifdef LIMEN_USE_VOLK
    volkLoadDevice(d);
#endif
    VkQueue queue;vkGetDeviceQueue(d,family,0,&queue);
    PFN_vkCmdPushDescriptorSetKHR push=(PFN_vkCmdPushDescriptorSetKHR)vkGetDeviceProcAddr(d,"vkCmdPushDescriptorSetKHR");REQUIRE(push);
    double color[2][4]={{0.25,0.5,0.75,1},{0.75,0.625,0.5,0.375}};
    double border_a[4]={3,-2,0.5,1.5},border_b[4]={1.25,0.75,-0.25,2};
    if(reduction) {
        const double extremes[2][4]={{-2,0x1p80,-0x1p80,0.8},{0.8,-0x1p80,0x1p80,-2}};
        memcpy(color,extremes,sizeof(color));
    }
    if(kind) {
        for(unsigned mip=0;mip<2;mip++) for(unsigned c=0;c<4;c++) color[mip][c]=(kind==2?-1.0:1.0)*(11.0+7.0*c+40.0*mip);
        for(unsigned c=0;c<4;c++) {border_a[c]=(kind==2 && c%2==0?-1.0:1.0)*(17.0+24.0*c);border_b[c]=(kind==2 && c%2==0?-1.0:1.0)*(101.0+2.0*c);}
    }
    VkBuffer input,output;VkDeviceMemory input_memory,output_memory;
    if(buffer(physical,d,20*16,VK_BUFFER_USAGE_TRANSFER_SRC_BIT,&input,&input_memory) ||
       buffer(physical,d,ARMS*WORDS*4,VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,&output,&output_memory)) return 2;
    uint32_t *in,*out;
    CHECK(vkMapMemory(d,input_memory,0,VK_WHOLE_SIZE,0,(void**)&in));
    CHECK(vkMapMemory(d,output_memory,0,VK_WHOLE_SIZE,0,(void**)&out));
    for(unsigned i=0;i<20;i++) for(unsigned c=0;c<4;c++) in[i*4+c]=bits(kind,color[i>=16][c]);
    for(unsigned i=0;i<ARMS*WORDS;i++) out[i]=0xcccc0000u+i;
    VkFormat format=kind==0?VK_FORMAT_R32G32B32A32_SFLOAT:kind==1?VK_FORMAT_R32G32B32A32_UINT:VK_FORMAT_R32G32B32A32_SINT;
    VkFormatProperties2 format_props={.sType=VK_STRUCTURE_TYPE_FORMAT_PROPERTIES_2};
    vkGetPhysicalDeviceFormatProperties2(physical,format,&format_props);
    VkFormatFeatureFlags needed=VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT|VK_FORMAT_FEATURE_TRANSFER_DST_BIT;
    if(!kind) needed|=VK_FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_LINEAR_BIT;
    if(reduction) needed|=VK_FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_MINMAX_BIT;
    fprintf(stderr,"MSC_CUSTOM_BORDER_FORMAT format=%u optimal=0x%x required=0x%x\n",format,format_props.formatProperties.optimalTilingFeatures,needed);
    REQUIRE((format_props.formatProperties.optimalTilingFeatures&needed)==needed);
    VkImageCreateInfo image_ci={.sType=VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,.imageType=VK_IMAGE_TYPE_2D,.format=format,
        .extent={4,4,1},.mipLevels=2,.arrayLayers=1,.samples=VK_SAMPLE_COUNT_1_BIT,.tiling=VK_IMAGE_TILING_OPTIMAL,
        .usage=VK_IMAGE_USAGE_TRANSFER_DST_BIT|VK_IMAGE_USAGE_SAMPLED_BIT};
    VkImage image;CHECK(vkCreateImage(d,&image_ci,0,&image));
    VkMemoryRequirements req;vkGetImageMemoryRequirements(d,image,&req);
    VkPhysicalDeviceMemoryProperties memory_props;vkGetPhysicalDeviceMemoryProperties(physical,&memory_props);
    uint32_t mi=0;for(;mi<memory_props.memoryTypeCount;mi++) if(req.memoryTypeBits&(1u<<mi)) break;REQUIRE(mi<memory_props.memoryTypeCount);
    VkMemoryAllocateInfo ai={.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,.allocationSize=req.size,.memoryTypeIndex=mi};
    VkDeviceMemory image_memory;CHECK(vkAllocateMemory(d,&ai,0,&image_memory));CHECK(vkBindImageMemory(d,image,image_memory,0));
    VkSamplerReductionModeCreateInfo reduce={.sType=VK_STRUCTURE_TYPE_SAMPLER_REDUCTION_MODE_CREATE_INFO,
        .reductionMode=reduction==1?VK_SAMPLER_REDUCTION_MODE_MIN:reduction==2?VK_SAMPLER_REDUCTION_MODE_MAX:VK_SAMPLER_REDUCTION_MODE_WEIGHTED_AVERAGE};
    VkSamplerCreateInfo sci={.sType=VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,.pNext=&reduce,
        .magFilter=kind?VK_FILTER_NEAREST:VK_FILTER_LINEAR,.minFilter=kind?VK_FILTER_NEAREST:VK_FILTER_LINEAR,
        .mipmapMode=kind?VK_SAMPLER_MIPMAP_MODE_NEAREST:VK_SAMPLER_MIPMAP_MODE_LINEAR,
        .addressModeU=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,.addressModeV=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
        .addressModeW=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,.maxLod=1};
    VkSampler native,a,b,opaque,fixed;CHECK(vkCreateSampler(d,&sci,0,&native));
    /* Custom EXT colors are forbidden in immutable samplers (VUID 04009). */
    VkSampler immutable[2]={native,native};
    VkDescriptorSetLayout layouts[3];VkPipelineLayout pipelines_layout[3];
    for(unsigned i=0;i<3;i++) {
        VkDescriptorSetLayoutBinding bindings[3]={{0,separate?VK_DESCRIPTOR_TYPE_SAMPLER:VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,2,VK_SHADER_STAGE_COMPUTE_BIT,i==1?immutable:0},
            {1,VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,1,VK_SHADER_STAGE_COMPUTE_BIT,0},{2,VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE,1,VK_SHADER_STAGE_COMPUTE_BIT,0}};
        VkDescriptorBindingFlags binding_flags[3]={VK_DESCRIPTOR_BINDING_UPDATE_AFTER_BIND_BIT,0,VK_DESCRIPTOR_BINDING_UPDATE_AFTER_BIND_BIT};
        VkDescriptorSetLayoutBindingFlagsCreateInfo flags={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_BINDING_FLAGS_CREATE_INFO,
            .bindingCount=separate?3:2,.pBindingFlags=binding_flags};
        VkDescriptorSetLayoutCreateInfo li={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,.pNext=i==0?&flags:0,
            .flags=i==2?VK_DESCRIPTOR_SET_LAYOUT_CREATE_PUSH_DESCRIPTOR_BIT_KHR:i==0?VK_DESCRIPTOR_SET_LAYOUT_CREATE_UPDATE_AFTER_BIND_POOL_BIT:0,
            .bindingCount=separate?3:2,.pBindings=bindings};
        CHECK(vkCreateDescriptorSetLayout(d,&li,0,&layouts[i]));
        VkPipelineLayoutCreateInfo pi={.sType=VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,.setLayoutCount=1,.pSetLayouts=&layouts[i]};
        CHECK(vkCreatePipelineLayout(d,&pi,0,&pipelines_layout[i]));
    }
    VkDescriptorPoolSize sizes[3]={{separate?VK_DESCRIPTOR_TYPE_SAMPLER:VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,8},
        {VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,4},{VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE,4}};
    VkDescriptorPoolCreateInfo dpi={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,.flags=VK_DESCRIPTOR_POOL_CREATE_UPDATE_AFTER_BIND_BIT,.maxSets=4,.poolSizeCount=separate?3:2,.pPoolSizes=sizes};
    VkDescriptorPool pool;CHECK(vkCreateDescriptorPool(d,&dpi,0,&pool));
    VkDescriptorSetLayout set_layouts[4]={layouts[0],layouts[0],layouts[0],layouts[1]};
    VkDescriptorSetAllocateInfo dsai={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,.descriptorPool=pool,.descriptorSetCount=4,.pSetLayouts=set_layouts};
    VkDescriptorSet sets[4];CHECK(vkAllocateDescriptorSets(d,&dsai,sets));
    FILE *f=fopen(argv[1],"rb");REQUIRE(f);REQUIRE(!fseek(f,0,SEEK_END));long bytes=ftell(f);rewind(f);REQUIRE(bytes>0 && bytes%4==0);
    uint32_t *code=malloc((size_t)bytes);REQUIRE(code && fread(code,1,(size_t)bytes,f)==(size_t)bytes);fclose(f);
    VkShaderModuleCreateInfo smci={.sType=VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,.codeSize=(size_t)bytes,.pCode=code};
    VkShaderModule shader;CHECK(vkCreateShaderModule(d,&smci,0,&shader));free(code);
    VkPipeline pipelines[3];
    fprintf(stderr,"MSC_CUSTOM_BORDER_PHASE begin=pipelines\n");
    for(unsigned i=0;i<3;i++) {
        VkComputePipelineCreateInfo ci={.sType=VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,.layout=pipelines_layout[i],
            .stage={.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,.stage=VK_SHADER_STAGE_COMPUTE_BIT,.module=shader,.pName="main"}};
        CHECK(vkCreateComputePipelines(d,VK_NULL_HANDLE,1,&ci,0,&pipelines[i]));
    }
    fprintf(stderr,"MSC_CUSTOM_BORDER_PHASE end=pipelines\n");
    VkImageViewMinLodCreateInfoEXT view_lod={.sType=VK_STRUCTURE_TYPE_IMAGE_VIEW_MIN_LOD_CREATE_INFO_EXT,.minLod=(float)minlod};
    VkImageViewCreateInfo vi={.sType=VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,.pNext=minlod?&view_lod:0,.image=image,
        .viewType=VK_IMAGE_VIEW_TYPE_2D,.format=format,.subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,2,0,1}};
    VkImageView view;CHECK(vkCreateImageView(d,&vi,0,&view));
    write_set(d,sets[0],view,native,native,output,0,separate,0);
    VkCommandPoolCreateInfo cpi={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,.queueFamilyIndex=family};
    VkCommandPool commands;CHECK(vkCreateCommandPool(d,&cpi,0,&commands));
    VkCommandBufferAllocateInfo cai={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,.commandPool=commands,.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,.commandBufferCount=1};
    VkCommandBuffer cmd;CHECK(vkAllocateCommandBuffers(d,&cai,&cmd));
    VkCommandBufferBeginInfo bi={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
        .flags=getenv("LIMEN_UAB_ONE_TIME")?VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT:0};CHECK(vkBeginCommandBuffer(cmd,&bi));
    VkImageMemoryBarrier ib={.sType=VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,.dstAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT,
        .oldLayout=VK_IMAGE_LAYOUT_UNDEFINED,.newLayout=VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        .srcQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED,.dstQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED,
        .image=image,.subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,2,0,1}};
    vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,VK_PIPELINE_STAGE_TRANSFER_BIT,0,0,0,0,0,1,&ib);
    VkBufferImageCopy uploads[2]={
        {.imageSubresource={VK_IMAGE_ASPECT_COLOR_BIT,0,0,1},.imageExtent={4,4,1}},
        {.bufferOffset=16*16,.imageSubresource={VK_IMAGE_ASPECT_COLOR_BIT,1,0,1},.imageExtent={2,2,1}}};
    vkCmdCopyBufferToImage(cmd,input,image,VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,2,uploads);
    ib.srcAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT;ib.dstAccessMask=VK_ACCESS_SHADER_READ_BIT;ib.oldLayout=VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;ib.newLayout=VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL;
    vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,0,0,0,0,0,1,&ib);
    fprintf(stderr,"MSC_CUSTOM_BORDER_PHASE begin=dispatches\n");
    VkSampler pushed[5]={0};
    for(unsigned arm=0;arm<1;arm++) {
        unsigned i=arm>=4?2:arm==3?1:0;
        vkCmdBindPipeline(cmd,VK_PIPELINE_BIND_POINT_COMPUTE,pipelines[i]);
        if(arm<4) vkCmdBindDescriptorSets(cmd,VK_PIPELINE_BIND_POINT_COMPUTE,pipelines_layout[i],0,1,&sets[arm],0,0);
        else {
            VkDescriptorImageInfo images[2]={{native,view,VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL},{pushed[arm-4],view,VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL}};
            VkDescriptorImageInfo texture={.imageView=view,.imageLayout=VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
            VkDescriptorBufferInfo output_info={output,arm*WORDS*4,WORDS*4};
            VkWriteDescriptorSet writes[3]={
                {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstBinding=0,.descriptorCount=2,
                 .descriptorType=separate?VK_DESCRIPTOR_TYPE_SAMPLER:VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,.pImageInfo=images},
                {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstBinding=1,.descriptorCount=1,.descriptorType=VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,.pBufferInfo=&output_info},
                {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstBinding=2,.descriptorCount=1,.descriptorType=VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE,.pImageInfo=&texture}};
            push(cmd,VK_PIPELINE_BIND_POINT_COMPUTE,pipelines_layout[i],0,separate?3:2,writes);
        }
        vkCmdDispatch(cmd,4,1,1);
    }
    VkMemoryBarrier host={.sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,.srcAccessMask=VK_ACCESS_SHADER_WRITE_BIT,.dstAccessMask=VK_ACCESS_HOST_READ_BIT};
    vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_PIPELINE_STAGE_HOST_BIT,0,1,&host,0,0,0,0);
    CHECK(vkEndCommandBuffer(cmd));
    fprintf(stderr,"MSC_LEAN_UPDATE_AFTER_RECORD begin=late-custom-samplers\n");
    VkSamplerBorderColorComponentMappingCreateInfoEXT mapping={.sType=VK_STRUCTURE_TYPE_SAMPLER_BORDER_COLOR_COMPONENT_MAPPING_CREATE_INFO_EXT,.pNext=&reduce,
        .components={VK_COMPONENT_SWIZZLE_B,VK_COMPONENT_SWIZZLE_R,VK_COMPONENT_SWIZZLE_A,VK_COMPONENT_SWIZZLE_G}};
    VkSamplerCustomBorderColorCreateInfoEXT cb={.sType=VK_STRUCTURE_TYPE_SAMPLER_CUSTOM_BORDER_COLOR_CREATE_INFO_EXT,.pNext=&mapping,.format=VK_FORMAT_UNDEFINED};
    for(unsigned c=0;c<4;c++) cb.customBorderColor.uint32[c]=bits(kind,border_a[c]);
    sci.pNext=&cb;sci.addressModeU=sci.addressModeV=sci.addressModeW=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_BORDER;
    sci.borderColor=kind?VK_BORDER_COLOR_INT_CUSTOM_EXT:VK_BORDER_COLOR_FLOAT_CUSTOM_EXT;CHECK(vkCreateSampler(d,&sci,0,&a));
    cb.pNext=&reduce;for(unsigned c=0;c<4;c++) cb.customBorderColor.uint32[c]=bits(kind,border_b[c]);CHECK(vkCreateSampler(d,&sci,0,&b));
    sci.addressModeU=sci.addressModeV=sci.addressModeW=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_BORDER;
    sci.pNext=&reduce;sci.borderColor=kind?VK_BORDER_COLOR_INT_OPAQUE_BLACK:VK_BORDER_COLOR_FLOAT_OPAQUE_BLACK;CHECK(vkCreateSampler(d,&sci,0,&opaque));
    sci.borderColor=kind?VK_BORDER_COLOR_INT_OPAQUE_WHITE:VK_BORDER_COLOR_FLOAT_OPAQUE_WHITE;CHECK(vkCreateSampler(d,&sci,0,&fixed));
    VkDescriptorImageInfo late_images[2]={{native,view,VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL},{b,view,VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL}};
    VkWriteDescriptorSet late={.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=sets[0],.dstBinding=0,.descriptorCount=2,
        .descriptorType=separate?VK_DESCRIPTOR_TYPE_SAMPLER:VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,.pImageInfo=late_images};
    vkUpdateDescriptorSets(d,1,&late,0,0);
    if(submit_wait(d,queue,cmd)) return 2;
    const char *repeat_env=getenv("LIMEN_LEAN_TEST_RESUBMITS");
    unsigned repeats=repeat_env?strtoul(repeat_env,0,10):1;
    REQUIRE(repeats>=1 && repeats<=10000);
    for(unsigned repeat=1;repeat<repeats;repeat++)
        if(submit_wait(d,queue,cmd)) return 2;
    fprintf(stderr,"MSC_CUSTOM_BORDER_RESUBMITS count=%u\n",repeats);
    fprintf(stderr,"MSC_CUSTOM_BORDER_PHASE end=dispatches\n");
    unsigned failures=0;
    const unsigned arm_kind[ARMS]={1,0,2,2,0,1,2,3,0};
    const char *names[ARMS]={"source-after-rewrite-B","copied-A-before-source-rewrite","overwritten-native","destination-immutable-native","push-A","push-B","push-native","push-opaque-black","push-A-again"};
    double mapped_a[4]={border_a[2],border_a[0],border_a[3],border_a[1]};
    for(unsigned arm=0;arm<1;arm++) {
        unsigned errors=0;double border_value[4];
        for(unsigned c=0;c<4;c++) border_value[c]=arm_kind[arm]==0?mapped_a[c]:arm_kind[arm]==1?border_b[c]:arm_kind[arm]==3?(c==3):arm_kind[arm]==4?1:color[minlod][c];
        for(unsigned x=0;x<4;x++) for(unsigned c=0;c<8;c++) {
            double expected;
            if(c>=4) expected=minlod?0:(x==0 && arm_kind[arm]!=2?border_value[2]:color[0][2]);
            else {
                double weight=arm_kind[arm]==2?0:x==0?1:kind?0:x==2?0.5:x==3?0.75:0;
                expected=(1-weight)*color[minlod][c]+weight*border_value[c];
                if(reduction && weight>0 && weight<1) expected=reduction==1?fmin(color[minlod][c],border_value[c]):fmax(color[minlod][c],border_value[c]);
            }
            uint32_t got=out[arm*WORDS+x*8+c],want=bits(kind,expected);
            int match=got==want;
            if(!kind) {float actual;memcpy(&actual,&got,4);match=isfinite(actual)&&fabs((double)actual-expected)<=0.00002;}
            if(!match) {if(errors<8) printf("mismatch arm=%s word=%u got=%08x expected=%08x\n",names[arm],x*8+c,got,want);errors++;}
        }
        for(unsigned j=32;j<WORDS;j++) if(out[arm*WORDS+j]!=(0xcccc0000u+arm*WORDS+j)) errors++;
        printf("{\"kind\":\"case\",\"name\":\"%s\",\"defined_words\":32,\"guard_words\":32,\"mismatches\":%u}\n",names[arm],errors);failures+=errors;
    }
    for(unsigned j=WORDS;j<ARMS*WORDS;j++) if(out[j]!=(0xcccc0000u+j)) failures++;
    for(unsigned i=0;i<3;i++) {vkDestroyPipeline(d,pipelines[i],0);vkDestroyPipelineLayout(d,pipelines_layout[i],0);vkDestroyDescriptorSetLayout(d,layouts[i],0);}
    vkDestroyCommandPool(d,commands,0);vkDestroyShaderModule(d,shader,0);vkDestroyDescriptorPool(d,pool,0);
    vkDestroySampler(d,fixed,0);vkDestroySampler(d,opaque,0);vkDestroySampler(d,b,0);vkDestroySampler(d,a,0);vkDestroySampler(d,native,0);
    vkDestroyImageView(d,view,0);vkDestroyImage(d,image,0);vkFreeMemory(d,image_memory,0);
    vkUnmapMemory(d,input_memory);vkUnmapMemory(d,output_memory);
    vkDestroyBuffer(d,input,0);vkDestroyBuffer(d,output,0);vkFreeMemory(d,input_memory,0);vkFreeMemory(d,output_memory,0);
    vkDestroyDevice(d,0);vkDestroyInstance(instance,0);
    printf("{\"kind\":\"summary\",\"cases\":1,\"defined_words\":32,\"guard_words\":544,\"mismatches\":%u}\n",failures);
    return failures?1:0;
}
