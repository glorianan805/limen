/* SPDX-License-Identifier: MIT
 * Assisted-by: LLM
 */
#include <vulkan/vulkan.h>
#include <inttypes.h>
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define WORDS 64u
#define SENTINEL UINT32_C(0x7fc15a5a)
#define MARKER UINT32_C(0x51a7c0de)
#define VK_CHECK(x) do { VkResult r_=(x); if(r_!=VK_SUCCESS) { \
    fprintf(stderr,"%s=%d at line %u\n",#x,r_,__LINE__); exit(2); } } while(0)
#define REQUIRE(x) do { if(!(x)) { \
    fprintf(stderr,"failed %s at line %u\n",#x,__LINE__); exit(2); } } while(0)

struct context {
    VkPhysicalDevice physical;
    VkDevice device;
    VkQueue queue;
    VkCommandBuffer command;
};

static int unsupported(const char *reason)
{
    printf("{\"kind\":\"unsupported\",\"reason\":\"%s\"}\n",reason);
    return 77;
}

static uint32_t memory_type(struct context *c,uint32_t bits,VkMemoryPropertyFlags wanted)
{
    VkPhysicalDeviceMemoryProperties properties;
    vkGetPhysicalDeviceMemoryProperties(c->physical,&properties);
    for(uint32_t i=0;i<properties.memoryTypeCount;i++)
        if((bits&(1u<<i)) && (properties.memoryTypes[i].propertyFlags&wanted)==wanted)
            return i;
    REQUIRE(0);
    return 0;
}

static VkDeviceMemory allocate(struct context *c,VkDeviceSize size,uint32_t bits,
                               VkMemoryPropertyFlags wanted)
{
    VkMemoryAllocateInfo info={.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize=size,.memoryTypeIndex=memory_type(c,bits,wanted)};
    VkDeviceMemory memory;
    VK_CHECK(vkAllocateMemory(c->device,&info,NULL,&memory));
    return memory;
}

static VkBuffer host_buffer(struct context *c,VkDeviceSize size,VkBufferUsageFlags usage,
                            VkDeviceMemory *memory,void **mapped)
{
    VkBufferCreateInfo info={.sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
        .size=size,.usage=usage,.sharingMode=VK_SHARING_MODE_EXCLUSIVE};
    VkBuffer buffer;
    VK_CHECK(vkCreateBuffer(c->device,&info,NULL,&buffer));
    VkMemoryRequirements requirements;
    vkGetBufferMemoryRequirements(c->device,buffer,&requirements);
    *memory=allocate(c,requirements.size,requirements.memoryTypeBits,
        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT|VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
    VK_CHECK(vkBindBufferMemory(c->device,buffer,*memory,0));
    VK_CHECK(vkMapMemory(c->device,*memory,0,VK_WHOLE_SIZE,0,mapped));
    return buffer;
}

static VkFence make_fence(struct context *c)
{
    VkFenceCreateInfo info={.sType=VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    VkFence fence;
    VK_CHECK(vkCreateFence(c->device,&info,NULL,&fence));
    return fence;
}

static void wait_fence(struct context *c,VkFence fence)
{
    VK_CHECK(vkWaitForFences(c->device,1,&fence,VK_TRUE,UINT64_C(10000000000)));
    vkDestroyFence(c->device,fence,NULL);
}

static void begin(struct context *c)
{
    VK_CHECK(vkResetCommandBuffer(c->command,0));
    VkCommandBufferBeginInfo info={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    VK_CHECK(vkBeginCommandBuffer(c->command,&info));
}

static void submit(struct context *c)
{
    VK_CHECK(vkEndCommandBuffer(c->command));
    VkSubmitInfo info={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,
        .commandBufferCount=1,.pCommandBuffers=&c->command};
    VkFence fence=make_fence(c);
    VK_CHECK(vkQueueSubmit(c->queue,1,&info,fence));
    wait_fence(c,fence);
}

static void memory_barrier(struct context *c,VkPipelineStageFlags source_stage,
                           VkAccessFlags source_access,VkPipelineStageFlags destination_stage,
                           VkAccessFlags destination_access)
{
    VkMemoryBarrier barrier={.sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,
        .srcAccessMask=source_access,.dstAccessMask=destination_access};
    vkCmdPipelineBarrier(c->command,source_stage,destination_stage,0,1,&barrier,0,NULL,0,NULL);
}

static void bind_tiles(struct context *c,VkImage image,VkExtent3D granularity,
                       VkDeviceMemory backing,VkDeviceSize page,int original,int forced,
                       uint32_t metadata_count,const VkSparseMemoryBind *metadata)
{
    VkSparseImageMemoryBind tiles[2];
    for(unsigned i=0;i<2;i++)
        tiles[i]=(VkSparseImageMemoryBind){
            .subresource={VK_IMAGE_ASPECT_COLOR_BIT,i+1,0},
            .offset={0,0,0},.extent=granularity,
            .memory=(i?forced:original)?backing:VK_NULL_HANDLE,
            .memoryOffset=(VkDeviceSize)i*page};
    VkSparseImageMemoryBindInfo images={.image=image,.bindCount=2,.pBinds=tiles};
    VkSparseImageOpaqueMemoryBindInfo opaque={
        .image=image,.bindCount=metadata_count,.pBinds=metadata};
    VkBindSparseInfo info={.sType=VK_STRUCTURE_TYPE_BIND_SPARSE_INFO,
        .imageBindCount=1,.pImageBinds=&images,
        .imageOpaqueBindCount=metadata_count?1u:0u,
        .pImageOpaqueBinds=metadata_count?&opaque:NULL};
    VkFence fence=make_fence(c);
    VK_CHECK(vkQueueBindSparse(c->queue,1,&info,fence));
    wait_fence(c,fence);
}

static VkShaderModule shader_module(struct context *c,const char *path)
{
    FILE *file=fopen(path,"rb");
    REQUIRE(file);
    REQUIRE(fseek(file,0,SEEK_END)==0);
    long size=ftell(file);
    rewind(file);
    REQUIRE(size>0 && size%4==0);
    uint32_t *code=malloc((size_t)size);
    REQUIRE(code && fread(code,1,(size_t)size,file)==(size_t)size);
    fclose(file);
    VkShaderModuleCreateInfo info={.sType=VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        .codeSize=(size_t)size,.pCode=code};
    VkShaderModule module;
    VK_CHECK(vkCreateShaderModule(c->device,&info,NULL,&module));
    free(code);
    return module;
}

int main(int argc,char **argv)
{
    setvbuf(stdout,NULL,_IOLBF,0);
    if(argc!=3 || (strcmp(argv[2],"0") && strcmp(argv[2],"1")))
        return 2;
    const unsigned status=(unsigned)(argv[2][0]-'0');
    const VkFormat format=VK_FORMAT_R32G32B32A32_SFLOAT;
    const VkImageUsageFlags usage=VK_IMAGE_USAGE_SAMPLED_BIT|VK_IMAGE_USAGE_TRANSFER_DST_BIT;
    const VkImageCreateFlags sparse_flags=
        VK_IMAGE_CREATE_SPARSE_BINDING_BIT|VK_IMAGE_CREATE_SPARSE_RESIDENCY_BIT;
    VkApplicationInfo app={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .pApplicationName="Limen sparse sampler/view LOD control",.apiVersion=VK_API_VERSION_1_3};
    const char *portability=VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
    VkInstanceCreateInfo instance_info={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        .pApplicationInfo=&app,.flags=VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,
        .enabledExtensionCount=1,.ppEnabledExtensionNames=&portability};
    VkInstance instance;
    VK_CHECK(vkCreateInstance(&instance_info,NULL,&instance));
    struct context c={0};
    uint32_t physical_count=1;
    VK_CHECK(vkEnumeratePhysicalDevices(instance,&physical_count,&c.physical));
    REQUIRE(physical_count==1);

    VkPhysicalDeviceDriverProperties driver={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
    VkPhysicalDeviceProperties2 properties={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
        .pNext=&driver};
    vkGetPhysicalDeviceProperties2(c.physical,&properties);
    REQUIRE(driver.driverID==VK_DRIVER_ID_MESA_KOSMICKRISP);
    VkPhysicalDeviceImageViewMinLodFeaturesEXT minlod={
        .sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_VIEW_MIN_LOD_FEATURES_EXT};
    VkPhysicalDeviceFeatures2 supported={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
        .pNext=&minlod};
    vkGetPhysicalDeviceFeatures2(c.physical,&supported);
    if(!minlod.minLod || !supported.features.sparseBinding ||
       !supported.features.sparseResidencyImage2D || !supported.features.shaderResourceResidency) {
        vkDestroyInstance(instance,NULL);
        return unsupported("required minLod, sparseBinding, sparseResidencyImage2D or shaderResourceResidency absent");
    }

    uint32_t sparse_count=0;
    vkGetPhysicalDeviceSparseImageFormatProperties(c.physical,format,VK_IMAGE_TYPE_2D,
        VK_SAMPLE_COUNT_1_BIT,usage,VK_IMAGE_TILING_OPTIMAL,&sparse_count,NULL);
    VkSparseImageFormatProperties *formats=calloc(sparse_count?sparse_count:1,sizeof(*formats));
    REQUIRE(formats);
    vkGetPhysicalDeviceSparseImageFormatProperties(c.physical,format,VK_IMAGE_TYPE_2D,
        VK_SAMPLE_COUNT_1_BIT,usage,VK_IMAGE_TILING_OPTIMAL,&sparse_count,formats);
    VkExtent3D granularity={0};
    for(unsigned i=0;i<sparse_count;i++)
        if(formats[i].aspectMask==VK_IMAGE_ASPECT_COLOR_BIT)
            granularity=formats[i].imageGranularity;
    free(formats);
    VkImageFormatProperties image_limits;
    VkResult format_result=vkGetPhysicalDeviceImageFormatProperties(c.physical,format,
        VK_IMAGE_TYPE_2D,VK_IMAGE_TILING_OPTIMAL,usage,sparse_flags,&image_limits);
    if(!granularity.width || !granularity.height || granularity.depth!=1 ||
       format_result==VK_ERROR_FORMAT_NOT_SUPPORTED) {
        vkDestroyInstance(instance,NULL);
        return unsupported("RGBA32Float sparse 2D image format unavailable");
    }
    VK_CHECK(format_result);
    if(granularity.width>image_limits.maxExtent.width/8 ||
       granularity.height>image_limits.maxExtent.height/8 || image_limits.maxMipLevels<3) {
        vkDestroyInstance(instance,NULL);
        return unsupported("image cannot hold two independently bound mip levels above the tail");
    }
    uint32_t width=8*granularity.width,height=8*granularity.height;

    uint32_t queue_count=0;
    vkGetPhysicalDeviceQueueFamilyProperties(c.physical,&queue_count,NULL);
    VkQueueFamilyProperties *queues=calloc(queue_count,sizeof(*queues));
    REQUIRE(queues);
    vkGetPhysicalDeviceQueueFamilyProperties(c.physical,&queue_count,queues);
    uint32_t family=queue_count;
    for(unsigned i=0;i<queue_count;i++)
        if((queues[i].queueFlags&(VK_QUEUE_COMPUTE_BIT|VK_QUEUE_SPARSE_BINDING_BIT))==
           (VK_QUEUE_COMPUTE_BIT|VK_QUEUE_SPARSE_BINDING_BIT)) {
            family=i;
            break;
        }
    free(queues);
    if(family==queue_count) {
        vkDestroyInstance(instance,NULL);
        return unsupported("no common compute and sparse binding queue");
    }

    float priority=1;
    VkDeviceQueueCreateInfo queue_info={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex=family,.queueCount=1,.pQueuePriorities=&priority};
    VkPhysicalDeviceFeatures enabled={.sparseBinding=VK_TRUE,
        .sparseResidencyImage2D=VK_TRUE,.shaderResourceResidency=VK_TRUE};
    minlod=(VkPhysicalDeviceImageViewMinLodFeaturesEXT){
        .sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_VIEW_MIN_LOD_FEATURES_EXT,.minLod=VK_TRUE};
    const char *extension=VK_EXT_IMAGE_VIEW_MIN_LOD_EXTENSION_NAME;
    VkDeviceCreateInfo device_info={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .pNext=&minlod,.queueCreateInfoCount=1,.pQueueCreateInfos=&queue_info,
        .pEnabledFeatures=&enabled,.enabledExtensionCount=1,.ppEnabledExtensionNames=&extension};
    VK_CHECK(vkCreateDevice(c.physical,&device_info,NULL,&c.device));
    vkGetDeviceQueue(c.device,family,0,&c.queue);
    fprintf(stderr,"MSC_SAMPLER_SPARSE_FEATURES minLod=1 sparseBinding=1 sparseResidencyImage2D=1 shaderResourceResidency=1 all_other_features=0\n");

    VkImageCreateInfo image_info={.sType=VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
        .flags=sparse_flags,.imageType=VK_IMAGE_TYPE_2D,.format=format,
        .extent={width,height,1},.mipLevels=3,.arrayLayers=1,
        .samples=VK_SAMPLE_COUNT_1_BIT,.tiling=VK_IMAGE_TILING_OPTIMAL,
        .usage=usage,.sharingMode=VK_SHARING_MODE_EXCLUSIVE,.initialLayout=VK_IMAGE_LAYOUT_UNDEFINED};
    VkImage image;
    VK_CHECK(vkCreateImage(c.device,&image_info,NULL,&image));
    VkMemoryRequirements memory;
    vkGetImageMemoryRequirements(c.device,image,&memory);
    uint32_t requirement_count=0;
    vkGetImageSparseMemoryRequirements(c.device,image,&requirement_count,NULL);
    REQUIRE(requirement_count>0 && requirement_count<=8);
    VkSparseImageMemoryRequirements requirements[8];
    vkGetImageSparseMemoryRequirements(c.device,image,&requirement_count,requirements);
    const VkSparseImageMemoryRequirements *color=NULL;
    for(unsigned i=0;i<requirement_count;i++)
        if(requirements[i].formatProperties.aspectMask==VK_IMAGE_ASPECT_COLOR_BIT)
            color=&requirements[i];
    if(!color || color->imageMipTailFirstLod<=2) {
        vkDestroyImage(c.device,image,NULL);
        vkDestroyDevice(c.device,NULL);
        vkDestroyInstance(instance,NULL);
        return unsupported("selected mips are not independently tile-bindable outside the mip tail");
    }
    REQUIRE(color->formatProperties.imageGranularity.width==granularity.width &&
            color->formatProperties.imageGranularity.height==granularity.height);
    VkDeviceMemory backing=allocate(&c,2*memory.alignment,memory.memoryTypeBits,
        VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
    VkSparseMemoryBind metadata[8];
    VkDeviceMemory metadata_memory[8];
    uint32_t metadata_count=0;
    for(unsigned i=0;i<requirement_count;i++) {
        if(requirements[i].formatProperties.aspectMask!=VK_IMAGE_ASPECT_METADATA_BIT)
            continue;
        VkDeviceMemory allocated=allocate(&c,requirements[i].imageMipTailSize,
            memory.memoryTypeBits,VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
        metadata_memory[metadata_count]=allocated;
        metadata[metadata_count++]=(VkSparseMemoryBind){
            .resourceOffset=requirements[i].imageMipTailOffset,
            .size=requirements[i].imageMipTailSize,.memory=allocated,
            .flags=VK_SPARSE_MEMORY_BIND_METADATA_BIT};
    }
    printf("{\"kind\":\"profile\",\"driver_id\":%u,\"status_consumed\":%s,"
           "\"format\":%u,\"width\":%u,\"height\":%u,\"granularity\":[%u,%u],"
           "\"sparse_page_bytes\":%" PRIu64 ",\"mip_tail_first\":%u,"
           "\"base_mip\":1,\"view_min_lod\":2,\"sampler_max_lod\":0.25,"
           "\"metadata_bindings\":%u,\"queue_family\":%u,"
           "\"nonresident_strict_advertised\":%s}\n",
           (unsigned)driver.driverID,status?"true":"false",(unsigned)format,width,height,
           granularity.width,granularity.height,(uint64_t)memory.alignment,
           color->imageMipTailFirstLod,metadata_count,family,
           properties.properties.sparseProperties.residencyNonResidentStrict?"true":"false");

    VkCommandPoolCreateInfo pool_info={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
        .queueFamilyIndex=family,.flags=VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT};
    VkCommandPool command_pool;
    VK_CHECK(vkCreateCommandPool(c.device,&pool_info,NULL,&command_pool));
    VkCommandBufferAllocateInfo command_info={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        .commandPool=command_pool,.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,.commandBufferCount=1};
    VK_CHECK(vkAllocateCommandBuffers(c.device,&command_info,&c.command));
    bind_tiles(&c,image,granularity,backing,memory.alignment,1,1,metadata_count,metadata);

    VkDeviceSize tile_bytes=(VkDeviceSize)granularity.width*granularity.height*16;
    VkDeviceMemory staging_memory,output_memory;
    float *staging_values;
    uint32_t *actual;
    VkBuffer staging=host_buffer(&c,2*tile_bytes,VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
        &staging_memory,(void **)&staging_values);
    VkBuffer output=host_buffer(&c,WORDS*4,VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
        &output_memory,(void **)&actual);
    const float colors[2][4]={{0.25f,0.375f,0.5f,0.625f},{0.75f,0.625f,0.5f,0.375f}};
    for(unsigned mip=0;mip<2;mip++)
        for(VkDeviceSize texel=0;texel<tile_bytes/16;texel++)
            memcpy(&staging_values[mip*(tile_bytes/4)+4*texel],colors[mip],16);
    begin(&c);
    memory_barrier(&c,VK_PIPELINE_STAGE_HOST_BIT,VK_ACCESS_HOST_WRITE_BIT,
        VK_PIPELINE_STAGE_TRANSFER_BIT,VK_ACCESS_TRANSFER_READ_BIT);
    VkImageMemoryBarrier image_barrier={.sType=VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
        .srcAccessMask=0,.dstAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT,
        .oldLayout=VK_IMAGE_LAYOUT_UNDEFINED,.newLayout=VK_IMAGE_LAYOUT_GENERAL,
        .srcQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED,.dstQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED,
        .image=image,.subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,3,0,1}};
    vkCmdPipelineBarrier(c.command,VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,VK_PIPELINE_STAGE_TRANSFER_BIT,
        0,0,NULL,0,NULL,1,&image_barrier);
    VkBufferImageCopy copies[2];
    for(unsigned i=0;i<2;i++)
        copies[i]=(VkBufferImageCopy){.bufferOffset=i*tile_bytes,
            .imageSubresource={VK_IMAGE_ASPECT_COLOR_BIT,i+1,0,1},
            .imageOffset={0,0,0},.imageExtent=granularity};
    vkCmdCopyBufferToImage(c.command,staging,image,VK_IMAGE_LAYOUT_GENERAL,2,copies);
    memory_barrier(&c,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_ACCESS_TRANSFER_WRITE_BIT,
        VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_ACCESS_SHADER_READ_BIT);
    submit(&c);

    VkImageView views[2];
    for(unsigned i=0;i<2;i++) {
        VkImageViewMinLodCreateInfoEXT view_min={.sType=VK_STRUCTURE_TYPE_IMAGE_VIEW_MIN_LOD_CREATE_INFO_EXT,
            .minLod=i?0.0f:2.0f};
        VkImageViewCreateInfo view_info={.sType=VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
            .pNext=&view_min,.image=image,.viewType=VK_IMAGE_VIEW_TYPE_2D,.format=format,
            .subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,1,2,0,1}};
        VK_CHECK(vkCreateImageView(c.device,&view_info,NULL,&views[i]));
    }
    VkSamplerCreateInfo sampler_info={.sType=VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
        .magFilter=VK_FILTER_NEAREST,.minFilter=VK_FILTER_NEAREST,
        .mipmapMode=VK_SAMPLER_MIPMAP_MODE_NEAREST,
        .addressModeU=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
        .addressModeV=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
        .addressModeW=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
        .minLod=0.0f,.maxLod=0.25f};
    VkSampler sampler;
    VK_CHECK(vkCreateSampler(c.device,&sampler_info,NULL,&sampler));
    VkDescriptorSetLayoutBinding bindings[2]={
        {0,VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,2,VK_SHADER_STAGE_COMPUTE_BIT,NULL},
        {1,VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,1,VK_SHADER_STAGE_COMPUTE_BIT,NULL}};
    VkDescriptorSetLayoutCreateInfo set_info={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
        .bindingCount=2,.pBindings=bindings};
    VkDescriptorSetLayout set_layout;
    VK_CHECK(vkCreateDescriptorSetLayout(c.device,&set_info,NULL,&set_layout));
    VkPushConstantRange push={VK_SHADER_STAGE_COMPUTE_BIT,0,8};
    VkPipelineLayoutCreateInfo layout_info={.sType=VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        .setLayoutCount=1,.pSetLayouts=&set_layout,.pushConstantRangeCount=1,.pPushConstantRanges=&push};
    VkPipelineLayout layout;
    VK_CHECK(vkCreatePipelineLayout(c.device,&layout_info,NULL,&layout));
    VkDescriptorPoolSize sizes[2]={{VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,2},
        {VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,1}};
    VkDescriptorPoolCreateInfo descriptor_info={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
        .maxSets=1,.poolSizeCount=2,.pPoolSizes=sizes};
    VkDescriptorPool descriptor_pool;
    VK_CHECK(vkCreateDescriptorPool(c.device,&descriptor_info,NULL,&descriptor_pool));
    VkDescriptorSetAllocateInfo allocation={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
        .descriptorPool=descriptor_pool,.descriptorSetCount=1,.pSetLayouts=&set_layout};
    VkDescriptorSet descriptors;
    VK_CHECK(vkAllocateDescriptorSets(c.device,&allocation,&descriptors));
    VkDescriptorImageInfo image_descriptors[2]={
        {sampler,views[0],VK_IMAGE_LAYOUT_GENERAL},{sampler,views[1],VK_IMAGE_LAYOUT_GENERAL}};
    VkDescriptorBufferInfo buffer_descriptor={output,0,WORDS*4};
    VkWriteDescriptorSet writes[2]={
        {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=descriptors,.dstBinding=0,
         .descriptorCount=2,.descriptorType=VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
         .pImageInfo=image_descriptors},
        {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=descriptors,.dstBinding=1,
         .descriptorCount=1,.descriptorType=VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
         .pBufferInfo=&buffer_descriptor}};
    vkUpdateDescriptorSets(c.device,2,writes,0,NULL);
    VkShaderModule shader=shader_module(&c,argv[1]);
    VkComputePipelineCreateInfo pipeline_info={.sType=VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
        .layout=layout,.stage={.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
            .stage=VK_SHADER_STAGE_COMPUTE_BIT,.module=shader,.pName="main"}};
    VkPipeline pipeline=VK_NULL_HANDLE;
    VkResult pipeline_result=vkCreateComputePipelines(c.device,VK_NULL_HANDLE,1,
        &pipeline_info,NULL,&pipeline);
    printf("{\"kind\":\"pipeline\",\"created\":%s,\"vk_result\":%d}\n",
        pipeline_result==VK_SUCCESS?"true":"false",pipeline_result);
    int outcome=2;
    if(pipeline_result!=VK_SUCCESS)
        goto cleanup;

    const char *names[4]={"both-resident","forced-only","original-only","restored"};
    const char *cases[4]={"forced-lod","forced-grad","original-lod","original-grad"};
    const int mapping[4][2]={{1,1},{0,1},{1,0},{1,1}};
    unsigned failures=0,color_total=0,residency_total=0,guards_total=0,marker_total=0;
    const float gradient[2]={2.0f/width,2.0f/height};
    for(unsigned phase=0;phase<4;phase++) {
        if(phase)
            bind_tiles(&c,image,granularity,backing,memory.alignment,
                mapping[phase][0],mapping[phase][1],0,NULL);
        for(unsigned i=0;i<WORDS;i++)
            actual[i]=SENTINEL;
        begin(&c);
        memory_barrier(&c,VK_PIPELINE_STAGE_HOST_BIT,VK_ACCESS_HOST_WRITE_BIT,
            VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_ACCESS_SHADER_READ_BIT|VK_ACCESS_SHADER_WRITE_BIT);
        vkCmdBindPipeline(c.command,VK_PIPELINE_BIND_POINT_COMPUTE,pipeline);
        vkCmdBindDescriptorSets(c.command,VK_PIPELINE_BIND_POINT_COMPUTE,layout,0,1,&descriptors,0,NULL);
        vkCmdPushConstants(c.command,layout,VK_SHADER_STAGE_COMPUTE_BIT,0,sizeof(gradient),gradient);
        vkCmdDispatch(c.command,1,1,1);
        memory_barrier(&c,VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_ACCESS_SHADER_WRITE_BIT,
            VK_PIPELINE_STAGE_HOST_BIT,VK_ACCESS_HOST_READ_BIT);
        submit(&c);

        unsigned mismatches=0,color_checks=0,residency_checks=0,guards=0;
        for(unsigned i=0;i<4;i++) {
            unsigned mip=i<2?1u:0u;
            if(mapping[phase][mip]) {
                for(unsigned component=0;component<4;component++) {
                    float observed;
                    memcpy(&observed,&actual[i*8+component],sizeof(observed));
                    color_checks++;
                    if(!isfinite(observed) || fabsf(observed-colors[mip][component])>0.000001f) {
                        fprintf(stderr,"phase=%s case=%s component=%u observed=%.9g expected=%.9g\n",
                            names[phase],cases[i],component,observed,colors[mip][component]);
                        mismatches++;
                    }
                }
            }
            if(status) {
                residency_checks++;
                if(actual[i*8+4]!=(uint32_t)mapping[phase][mip]) {
                    fprintf(stderr,"phase=%s case=%s residency=%u expected=%u\n",
                        names[phase],cases[i],actual[i*8+4],(unsigned)mapping[phase][mip]);
                    mismatches++;
                }
            } else if(actual[i*8+4]!=1u) {
                fprintf(stderr,"phase=%s case=%s colour-mode marker=%u expected=1\n",
                    names[phase],cases[i],actual[i*8+4]);
                mismatches++;
            }
        }
        for(unsigned i=0;i<WORDS;i++) {
            int written=i==63 || (i<32 && i%8<5);
            if(!written) {
                guards++;
                if(actual[i]!=SENTINEL)
                    mismatches++;
            }
        }
        if(actual[63]!=MARKER)
            mismatches++;
        marker_total++;
        color_total+=color_checks;
        residency_total+=residency_checks;
        guards_total+=guards;
        failures+=mismatches;
        printf("{\"kind\":\"phase\",\"name\":\"%s\",\"original_bound\":%s,\"forced_bound\":%s,"
               "\"color_checks\":%u,\"residency_checks\":%u,\"guard_checks\":%u,"
               "\"marker_checks\":1,\"undefined_color_words\":%u,\"mismatches\":%u,\"samples\":[",
               names[phase],mapping[phase][0]?"true":"false",mapping[phase][1]?"true":"false",
               color_checks,residency_checks,guards,16-color_checks,mismatches);
        for(unsigned i=0;i<4;i++)
            printf("%s{\"case\":\"%s\",\"color_bits\":[%u,%u,%u,%u],\"residency\":%u}",
                i?",":"",cases[i],actual[i*8],actual[i*8+1],actual[i*8+2],actual[i*8+3],actual[i*8+4]);
        printf("]}\n");
    }
    printf("{\"kind\":\"summary\",\"phases\":4,\"pipelines\":1,\"descriptor_generations\":1,"
           "\"color_checks\":%u,\"residency_checks\":%u,\"guard_checks\":%u,\"marker_checks\":%u,"
           "\"mismatches\":%u,\"output_verified\":%s,\"nonresident_zero_checked\":false}\n",
           color_total,residency_total,guards_total,marker_total,failures,failures?"false":"true");
    outcome=failures?1:0;

cleanup:
    VK_CHECK(vkDeviceWaitIdle(c.device));
    if(pipeline)
        vkDestroyPipeline(c.device,pipeline,NULL);
    vkDestroyShaderModule(c.device,shader,NULL);
    vkDestroyDescriptorPool(c.device,descriptor_pool,NULL);
    vkDestroyPipelineLayout(c.device,layout,NULL);
    vkDestroyDescriptorSetLayout(c.device,set_layout,NULL);
    vkDestroySampler(c.device,sampler,NULL);
    for(unsigned i=0;i<2;i++)
        vkDestroyImageView(c.device,views[i],NULL);
    vkUnmapMemory(c.device,staging_memory);
    vkUnmapMemory(c.device,output_memory);
    vkDestroyBuffer(c.device,staging,NULL);
    vkDestroyBuffer(c.device,output,NULL);
    vkFreeMemory(c.device,staging_memory,NULL);
    vkFreeMemory(c.device,output_memory,NULL);
    vkDestroyImage(c.device,image,NULL);
    vkFreeMemory(c.device,backing,NULL);
    for(unsigned i=0;i<metadata_count;i++)
        vkFreeMemory(c.device,metadata_memory[i],NULL);
    vkDestroyCommandPool(c.device,command_pool,NULL);
    vkDestroyDevice(c.device,NULL);
    vkDestroyInstance(instance,NULL);
    return outcome;
}
