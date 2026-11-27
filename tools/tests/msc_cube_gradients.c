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

#define SIDE 64u
#define LEVELS 7u
#define LAYERS 12u
#define CASES 72u
#define WORDS 880u
#define SENTINEL UINT32_C(0x7fc15a5a)
#define MARKER UINT32_C(0x51a7c0de)
#define REQUIRE(x) do { if (!(x)) { fprintf(stderr,"failed %s at %u\n",#x,__LINE__); exit(2); } } while (0)
#define VK_CHECK(x) do { VkResult r_=(x); if (r_!=VK_SUCCESS) { fprintf(stderr,"%s=%d at %u\n",#x,r_,__LINE__); exit(2); } } while (0)

struct context { VkPhysicalDevice physical; VkDevice device; VkQueue queue; VkCommandBuffer command; };

static VkDeviceMemory allocate(struct context *c, VkMemoryRequirements req, VkMemoryPropertyFlags flags)
{
    VkPhysicalDeviceMemoryProperties p;
    vkGetPhysicalDeviceMemoryProperties(c->physical,&p);
    uint32_t type=p.memoryTypeCount;
    for (uint32_t i=0;i<p.memoryTypeCount;i++)
        if ((req.memoryTypeBits&(1u<<i)) && (p.memoryTypes[i].propertyFlags&flags)==flags) { type=i; break; }
    REQUIRE(type<p.memoryTypeCount);
    VkMemoryAllocateInfo info={.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize=req.size,.memoryTypeIndex=type};
    VkDeviceMemory memory;
    VK_CHECK(vkAllocateMemory(c->device,&info,NULL,&memory));
    return memory;
}

static VkBuffer host_buffer(struct context *c, VkDeviceSize size, VkBufferUsageFlags usage,
                            VkDeviceMemory *memory, void **map)
{
    VkBufferCreateInfo info={.sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,.size=size,
        .usage=usage,.sharingMode=VK_SHARING_MODE_EXCLUSIVE};
    VkBuffer buffer;
    VK_CHECK(vkCreateBuffer(c->device,&info,NULL,&buffer));
    VkMemoryRequirements req;
    vkGetBufferMemoryRequirements(c->device,buffer,&req);
    *memory=allocate(c,req,VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT|VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
    VK_CHECK(vkBindBufferMemory(c->device,buffer,*memory,0));
    VK_CHECK(vkMapMemory(c->device,*memory,0,VK_WHOLE_SIZE,0,map));
    return buffer;
}

static void begin(struct context *c)
{
    VK_CHECK(vkResetCommandBuffer(c->command,0));
    VkCommandBufferBeginInfo info={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    VK_CHECK(vkBeginCommandBuffer(c->command,&info));
}

static void barrier(struct context *c, VkPipelineStageFlags source, VkAccessFlags source_access,
                    VkPipelineStageFlags target, VkAccessFlags target_access)
{
    VkMemoryBarrier b={.sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,
        .srcAccessMask=source_access,.dstAccessMask=target_access};
    vkCmdPipelineBarrier(c->command,source,target,0,1,&b,0,NULL,0,NULL);
}

static void submit(struct context *c)
{
    VK_CHECK(vkEndCommandBuffer(c->command));
    VkFenceCreateInfo fi={.sType=VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    VkFence fence;
    VK_CHECK(vkCreateFence(c->device,&fi,NULL,&fence));
    VkSubmitInfo info={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,.commandBufferCount=1,.pCommandBuffers=&c->command};
    VK_CHECK(vkQueueSubmit(c->queue,1,&info,fence));
    VK_CHECK(vkWaitForFences(c->device,1,&fence,VK_TRUE,UINT64_C(10000000000)));
    vkDestroyFence(c->device,fence,NULL);
}

static VkShaderModule shader(struct context *c, const char *path)
{
    FILE *f=fopen(path,"rb");
    REQUIRE(f && fseek(f,0,SEEK_END)==0);
    long size=ftell(f);
    REQUIRE(size>0 && size%4==0);
    rewind(f);
    uint32_t *code=malloc((size_t)size);
    REQUIRE(code && fread(code,1,(size_t)size,f)==(size_t)size);
    fclose(f);
    VkShaderModuleCreateInfo info={.sType=VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        .codeSize=(size_t)size,.pCode=code};
    VkShaderModule module;
    VK_CHECK(vkCreateShaderModule(c->device,&info,NULL,&module));
    free(code);
    return module;
}

static int unsupported(VkInstance instance, const char *reason)
{
    printf("{\"kind\":\"unsupported\",\"reason\":\"%s\"}\n",reason);
    vkDestroyInstance(instance,NULL);
    return 77;
}

int main(int argc,char **argv)
{
    setvbuf(stdout,NULL,_IOLBF,0);
    if (argc!=4) return 2;
    unsigned anisotropy=(unsigned)strtoul(argv[2],NULL,10);
    float bias=strtof(argv[3],NULL);
    REQUIRE((anisotropy==1 || anisotropy==4) && (bias==0 || bias==2));
    VkApplicationInfo app={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .pApplicationName="Limen cube gradients and live image minimum",.apiVersion=VK_API_VERSION_1_3};
    const char *portability=VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
    VkInstanceCreateInfo ii={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        .flags=VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,.pApplicationInfo=&app,
        .enabledExtensionCount=1,.ppEnabledExtensionNames=&portability};
    VkInstance instance;
    VK_CHECK(vkCreateInstance(&ii,NULL,&instance));
    struct context c={0};
    uint32_t count=1;
    VK_CHECK(vkEnumeratePhysicalDevices(instance,&count,&c.physical));
    REQUIRE(count==1);
    VkPhysicalDeviceDriverProperties driver={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
    VkPhysicalDeviceProperties2 properties={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,.pNext=&driver};
    vkGetPhysicalDeviceProperties2(c.physical,&properties);
    REQUIRE(driver.driverID==VK_DRIVER_ID_MESA_KOSMICKRISP);
    VkPhysicalDeviceImageViewMinLodFeaturesEXT minlod={
        .sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_VIEW_MIN_LOD_FEATURES_EXT};
    VkPhysicalDeviceFeatures2 features={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,.pNext=&minlod};
    vkGetPhysicalDeviceFeatures2(c.physical,&features);
    if (!minlod.minLod || !features.features.imageCubeArray || !features.features.samplerAnisotropy ||
        properties.properties.limits.maxSamplerAnisotropy<4)
        return unsupported(instance,"required cube array, anisotropy or minLod feature unavailable");
    VkFormatProperties format_properties;
    vkGetPhysicalDeviceFormatProperties(c.physical,VK_FORMAT_R32G32B32A32_SFLOAT,&format_properties);
    VkFormatFeatureFlags wanted=VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT|VK_FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_LINEAR_BIT;
    if ((format_properties.optimalTilingFeatures&wanted)!=wanted)
        return unsupported(instance,"RGBA32Float sampled linear format unavailable");
    uint32_t queue_count=0;
    vkGetPhysicalDeviceQueueFamilyProperties(c.physical,&queue_count,NULL);
    VkQueueFamilyProperties *queues=calloc(queue_count,sizeof(*queues));
    REQUIRE(queues);
    vkGetPhysicalDeviceQueueFamilyProperties(c.physical,&queue_count,queues);
    uint32_t family=queue_count;
    for (unsigned i=0;i<queue_count;i++) if (queues[i].queueFlags&VK_QUEUE_COMPUTE_BIT) { family=i; break; }
    free(queues);
    REQUIRE(family<queue_count);
    float priority=1;
    VkDeviceQueueCreateInfo qi={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex=family,.queueCount=1,.pQueuePriorities=&priority};
    VkPhysicalDeviceFeatures enabled={.imageCubeArray=VK_TRUE,.samplerAnisotropy=VK_TRUE};
    minlod.minLod=VK_TRUE;
    const char *extension=VK_EXT_IMAGE_VIEW_MIN_LOD_EXTENSION_NAME;
    VkDeviceCreateInfo di={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,.pNext=&minlod,
        .queueCreateInfoCount=1,.pQueueCreateInfos=&qi,.pEnabledFeatures=&enabled,
        .enabledExtensionCount=1,.ppEnabledExtensionNames=&extension};
    VK_CHECK(vkCreateDevice(c.physical,&di,NULL,&c.device));
    vkGetDeviceQueue(c.device,family,0,&c.queue);
    fprintf(stderr,"MSC_CUBE_FEATURES minLod=1 imageCubeArray=1 samplerAnisotropy=1 all_other_features=0\n");
    VkCommandPoolCreateInfo pi={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
        .queueFamilyIndex=family,.flags=VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT};
    VkCommandPool pool;
    VK_CHECK(vkCreateCommandPool(c.device,&pi,NULL,&pool));
    VkCommandBufferAllocateInfo ai={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        .commandPool=pool,.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,.commandBufferCount=1};
    VK_CHECK(vkAllocateCommandBuffers(c.device,&ai,&c.command));
    VkDeviceSize staging_bytes=0;
    for (unsigned mip=0;mip<LEVELS;mip++) staging_bytes+=(VkDeviceSize)(SIDE>>mip)*(SIDE>>mip)*LAYERS*16;
    VkDeviceMemory staging_memory,output_memory;
    float *upload;
    uint32_t *actual;
    VkBuffer staging=host_buffer(&c,staging_bytes*2,VK_BUFFER_USAGE_TRANSFER_SRC_BIT,&staging_memory,(void **)&upload);
    VkBuffer output=host_buffer(&c,WORDS*4,VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,&output_memory,(void **)&actual);
    VkImage images[2];
    VkDeviceMemory image_memory[2];
    for (unsigned pattern=0;pattern<2;pattern++) {
        VkImageCreateInfo image_info={.sType=VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
            .flags=VK_IMAGE_CREATE_CUBE_COMPATIBLE_BIT,.imageType=VK_IMAGE_TYPE_2D,
            .format=VK_FORMAT_R32G32B32A32_SFLOAT,.extent={SIDE,SIDE,1},.mipLevels=LEVELS,
            .arrayLayers=LAYERS,.samples=VK_SAMPLE_COUNT_1_BIT,.tiling=VK_IMAGE_TILING_OPTIMAL,
            .usage=VK_IMAGE_USAGE_SAMPLED_BIT|VK_IMAGE_USAGE_TRANSFER_DST_BIT,
            .sharingMode=VK_SHARING_MODE_EXCLUSIVE,.initialLayout=VK_IMAGE_LAYOUT_UNDEFINED};
        VK_CHECK(vkCreateImage(c.device,&image_info,NULL,&images[pattern]));
        VkMemoryRequirements req;
        vkGetImageMemoryRequirements(c.device,images[pattern],&req);
        image_memory[pattern]=allocate(&c,req,VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
        VK_CHECK(vkBindImageMemory(c.device,images[pattern],image_memory[pattern],0));
        VkBufferImageCopy copies[LEVELS];
        VkDeviceSize offset=pattern*staging_bytes;
        for (unsigned mip=0;mip<LEVELS;mip++) {
            unsigned side=SIDE>>mip;
            copies[mip]=(VkBufferImageCopy){.bufferOffset=offset,
                .imageSubresource={VK_IMAGE_ASPECT_COLOR_BIT,mip,0,LAYERS},.imageExtent={side,side,1}};
            for (unsigned layer=0;layer<LAYERS;layer++) for (unsigned y=0;y<side;y++) for (unsigned x=0;x<side;x++) {
                float u=((float)x+0.5f)/side,v=((float)y+0.5f)/side;
                float *pixel=upload+offset/4+4*((layer*side+y)*side+x);
                pixel[0]=0.0625f*(layer/6+1)+0.03125f*(layer%6)+0.015625f*mip+
                    (pattern?(u*u+v*v):0);
                pixel[1]=0.125f+0.03125f*mip+(pattern?0.0625f*u+0.03125f*v:0);
                pixel[2]=0.0625f*(layer+1)+(pattern?0.125f*u*v:0);
                pixel[3]=1;
            }
            offset+=(VkDeviceSize)side*side*LAYERS*16;
        }
        begin(&c);
        barrier(&c,VK_PIPELINE_STAGE_HOST_BIT,VK_ACCESS_HOST_WRITE_BIT,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_ACCESS_TRANSFER_READ_BIT);
        VkImageMemoryBarrier ib={.sType=VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,.dstAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT,
            .oldLayout=VK_IMAGE_LAYOUT_UNDEFINED,.newLayout=VK_IMAGE_LAYOUT_GENERAL,
            .srcQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED,.dstQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED,
            .image=images[pattern],.subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,LEVELS,0,LAYERS}};
        vkCmdPipelineBarrier(c.command,VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,VK_PIPELINE_STAGE_TRANSFER_BIT,0,0,NULL,0,NULL,1,&ib);
        vkCmdCopyBufferToImage(c.command,staging,images[pattern],VK_IMAGE_LAYOUT_GENERAL,LEVELS,copies);
        barrier(&c,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_ACCESS_TRANSFER_WRITE_BIT,VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_ACCESS_SHADER_READ_BIT);
        submit(&c);
    }
    VkSamplerCreateInfo si={.sType=VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
        .magFilter=VK_FILTER_LINEAR,.minFilter=VK_FILTER_LINEAR,.mipmapMode=VK_SAMPLER_MIPMAP_MODE_LINEAR,
        .addressModeU=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,.addressModeV=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
        .addressModeW=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,.minLod=0.25f,.maxLod=0.25f,
        .mipLodBias=bias,.anisotropyEnable=anisotropy>1,.maxAnisotropy=(float)anisotropy};
    VkSampler sampler;
    VK_CHECK(vkCreateSampler(c.device,&si,NULL,&sampler));
    VkDescriptorSetLayoutBinding bindings[3]={
        {0,VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,1,VK_SHADER_STAGE_COMPUTE_BIT,NULL},
        {1,VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,1,VK_SHADER_STAGE_COMPUTE_BIT,NULL},
        {2,VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,1,VK_SHADER_STAGE_COMPUTE_BIT,NULL}};
    VkDescriptorSetLayoutCreateInfo li={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,.bindingCount=3,.pBindings=bindings};
    VkDescriptorSetLayout set_layout;
    VK_CHECK(vkCreateDescriptorSetLayout(c.device,&li,NULL,&set_layout));
    VkPipelineLayoutCreateInfo pli={.sType=VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,.setLayoutCount=1,.pSetLayouts=&set_layout};
    VkPipelineLayout layout;
    VK_CHECK(vkCreatePipelineLayout(c.device,&pli,NULL,&layout));
    VkDescriptorPoolSize sizes[2]={{VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,2},{VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,1}};
    VkDescriptorPoolCreateInfo dpi={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,.maxSets=1,.poolSizeCount=2,.pPoolSizes=sizes};
    VkDescriptorPool descriptor_pool;
    VK_CHECK(vkCreateDescriptorPool(c.device,&dpi,NULL,&descriptor_pool));
    VkDescriptorSetAllocateInfo dai={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,.descriptorPool=descriptor_pool,.descriptorSetCount=1,.pSetLayouts=&set_layout};
    VkDescriptorSet descriptors;
    VK_CHECK(vkAllocateDescriptorSets(c.device,&dai,&descriptors));
    VkDescriptorBufferInfo bi={output,0,WORDS*4};
    VkWriteDescriptorSet buffer_write={.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=descriptors,
        .dstBinding=2,.descriptorCount=1,.descriptorType=VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,.pBufferInfo=&bi};
    vkUpdateDescriptorSets(c.device,1,&buffer_write,0,NULL);
    VkShaderModule module=shader(&c,argv[1]);
    VkComputePipelineCreateInfo pci={.sType=VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,.layout=layout,
        .stage={.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,.stage=VK_SHADER_STAGE_COMPUTE_BIT,.module=module,.pName="main"}};
    VkPipeline pipeline;
    VK_CHECK(vkCreateComputePipelines(c.device,VK_NULL_HANDLE,1,&pci,NULL,&pipeline));
    printf("{\"kind\":\"profile\",\"driver_id\":%u,\"anisotropy\":%u,\"sampler_bias\":%.9g,\"sampler_min_lod\":0.25,\"sampler_max_lod\":0.25,\"cases\":72,\"pipeline_count\":1}\n",
        (unsigned)driver.driverID,anisotropy,bias);
    const char *names[5]={"original-flat","forced-integer","forced-fractional","base-mip-one","restored-flat"};
    const float minima[5]={0,2,2.125f,2.125f,0};
    const unsigned bases[5]={0,0,0,1,0},patterns[5]={0,1,1,1,0};
    unsigned failures=0;
    for (unsigned phase=0;phase<5;phase++) {
        VkImageView views[2];
        VkDescriptorImageInfo image_descriptors[2];
        VkWriteDescriptorSet image_writes[2];
        for (unsigned type=0;type<2;type++) {
            VkImageViewMinLodCreateInfoEXT ml={.sType=VK_STRUCTURE_TYPE_IMAGE_VIEW_MIN_LOD_CREATE_INFO_EXT,.minLod=minima[phase]};
            VkImageViewCreateInfo vi={.sType=VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,.pNext=&ml,
                .image=images[patterns[phase]],.viewType=type?VK_IMAGE_VIEW_TYPE_CUBE_ARRAY:VK_IMAGE_VIEW_TYPE_CUBE,
                .format=VK_FORMAT_R32G32B32A32_SFLOAT,
                .subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,bases[phase],LEVELS-bases[phase],0,type?12u:6u}};
            VK_CHECK(vkCreateImageView(c.device,&vi,NULL,&views[type]));
            image_descriptors[type]=(VkDescriptorImageInfo){sampler,views[type],VK_IMAGE_LAYOUT_GENERAL};
            image_writes[type]=(VkWriteDescriptorSet){.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=descriptors,
                .dstBinding=type,.descriptorCount=1,.descriptorType=VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,.pImageInfo=&image_descriptors[type]};
        }
        vkUpdateDescriptorSets(c.device,2,image_writes,0,NULL);
        for (unsigned i=0;i<WORDS;i++) actual[i]=SENTINEL;
        begin(&c);
        barrier(&c,VK_PIPELINE_STAGE_HOST_BIT,VK_ACCESS_HOST_WRITE_BIT,VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_ACCESS_SHADER_WRITE_BIT);
        vkCmdBindPipeline(c.command,VK_PIPELINE_BIND_POINT_COMPUTE,pipeline);
        vkCmdBindDescriptorSets(c.command,VK_PIPELINE_BIND_POINT_COMPUTE,layout,0,1,&descriptors,0,NULL);
        vkCmdDispatch(c.command,CASES,1,1);
        barrier(&c,VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_ACCESS_SHADER_WRITE_BIT,VK_PIPELINE_STAGE_HOST_BIT,VK_ACCESS_HOST_READ_BIT);
        submit(&c);
        unsigned bad=0,guards=0;
        for (unsigned i=0;i<WORDS;i++) if (i!=879 && (i>=CASES*12 || i%12>=8)) { guards++; if (actual[i]!=SENTINEL) bad++; }
        if (actual[879]!=MARKER) bad++;
        failures+=bad;
        printf("{\"kind\":\"phase\",\"name\":\"%s\",\"base_mip\":%u,\"view_min_lod\":%.9g,\"pattern\":%u,\"guards\":%u,\"guard_mismatches\":%u,\"marker\":%u,\"samples\":[",
            names[phase],bases[phase],minima[phase],patterns[phase],guards,bad,actual[879]);
        for (unsigned i=0;i<CASES;i++) {
            printf("%s[",i?",":"");
            for (unsigned word=0;word<8;word++) printf("%s%u",word?",":"",actual[i*12+word]);
            printf("]");
        }
        printf("]}\n");
        for (unsigned type=0;type<2;type++) vkDestroyImageView(c.device,views[type],NULL);
    }
    printf("{\"kind\":\"summary\",\"phases\":5,\"pipelines\":1,\"components\":2880,\"guards\":1515,\"marker_checks\":5,\"guard_mismatches\":%u}\n",failures);
    VK_CHECK(vkDeviceWaitIdle(c.device));
    vkDestroyPipeline(c.device,pipeline,NULL);
    vkDestroyShaderModule(c.device,module,NULL);
    vkDestroyDescriptorPool(c.device,descriptor_pool,NULL);
    vkDestroyPipelineLayout(c.device,layout,NULL);
    vkDestroyDescriptorSetLayout(c.device,set_layout,NULL);
    vkDestroySampler(c.device,sampler,NULL);
    vkUnmapMemory(c.device,staging_memory);
    vkUnmapMemory(c.device,output_memory);
    vkDestroyBuffer(c.device,staging,NULL);
    vkDestroyBuffer(c.device,output,NULL);
    vkFreeMemory(c.device,staging_memory,NULL);
    vkFreeMemory(c.device,output_memory,NULL);
    for (unsigned i=0;i<2;i++) { vkDestroyImage(c.device,images[i],NULL); vkFreeMemory(c.device,image_memory[i],NULL); }
    vkDestroyCommandPool(c.device,pool,NULL);
    vkDestroyDevice(c.device,NULL);
    vkDestroyInstance(instance,NULL);
    return failures?1:0;
}
