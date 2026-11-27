/* SPDX-License-Identifier: MIT */
#define main geometry_fixture_main
#include "kosmickrisp_geometry_shader.c"
#undef main
#include <inttypes.h>
#include <math.h>
#include <time.h>

#define CHECK(call) do { VkResult result_ = (call); if (result_ != VK_SUCCESS) { \
    fprintf(stderr, "%s=%d at %d\n", #call, result_, __LINE__); exit(2); } } while (0)
#define REQUIRE(condition) do { if (!(condition)) { \
    fprintf(stderr, "%s at %d\n", #condition, __LINE__); exit(2); } } while (0)

struct buffer {
    VkBuffer handle;
    VkDeviceMemory memory;
    uint32_t *map;
};
struct image {
    VkImage handle;
    VkDeviceMemory memory;
};

static struct buffer
make_buffer(VkPhysicalDevice physical, VkDevice device, VkDeviceSize bytes,
            VkBufferUsageFlags usage)
{
    struct buffer result = {0};
    VkBufferCreateInfo info = {.sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
        .size=bytes, .usage=usage};
    CHECK(vkCreateBuffer(device, &info, NULL, &result.handle));
    VkMemoryRequirements req;
    vkGetBufferMemoryRequirements(device, result.handle, &req);
    uint32_t type = memory_type(physical, req.memoryTypeBits,
        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
    REQUIRE(type != UINT32_MAX);
    VkMemoryAllocateInfo alloc = {.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize=req.size, .memoryTypeIndex=type};
    CHECK(vkAllocateMemory(device, &alloc, NULL, &result.memory));
    CHECK(vkBindBufferMemory(device, result.handle, result.memory, 0));
    CHECK(vkMapMemory(device, result.memory, 0, bytes, 0, (void **)&result.map));
    return result;
}

static struct image
make_image(VkPhysicalDevice physical, VkDevice device, uint32_t size, VkFormat format)
{
    struct image result = {0};
    VkImageCreateInfo info = {.sType=VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
        .imageType=VK_IMAGE_TYPE_2D, .format=format, .extent={size,size,1},
        .mipLevels=1, .arrayLayers=1, .samples=VK_SAMPLE_COUNT_1_BIT,
        .tiling=VK_IMAGE_TILING_OPTIMAL, .usage=VK_IMAGE_USAGE_SAMPLED_BIT |
        VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT};
    CHECK(vkCreateImage(device, &info, NULL, &result.handle));
    VkMemoryRequirements req;
    vkGetImageMemoryRequirements(device, result.handle, &req);
    uint32_t type = memory_type(physical, req.memoryTypeBits, 0);
    REQUIRE(type != UINT32_MAX);
    VkMemoryAllocateInfo alloc = {.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize=req.size, .memoryTypeIndex=type};
    CHECK(vkAllocateMemory(device, &alloc, NULL, &result.memory));
    CHECK(vkBindImageMemory(device, result.handle, result.memory, 0));
    return result;
}

static void
image_barrier(VkCommandBuffer cmd, VkImage image, VkImageLayout old_layout,
              VkImageLayout new_layout, VkAccessFlags src, VkAccessFlags dst)
{
    VkImageMemoryBarrier barrier = {.sType=VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
        .srcAccessMask=src, .dstAccessMask=dst, .oldLayout=old_layout,
        .newLayout=new_layout, .srcQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED,
        .dstQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED, .image=image,
        .subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1}};
    vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT,
        VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, 0, 0,NULL, 0,NULL, 1,&barrier);
}

static uint32_t
pixel(uint32_t x, uint32_t y, uint32_t size, bool noise)
{
    if (noise) {
        uint32_t v = y*size+x+1u;
        v ^= v >> 16; v *= 0x7feb352du; v ^= v >> 15;
        v *= 0x846ca68bu; v ^= v >> 16;
        return v;
    }
    return ((x>>5)&255u) | (((y>>5)&255u)<<8) |
        ((((x>>8)^(y>>8))&255u)<<16) | 0xff000000u;
}

static void
submit(VkDevice device, VkQueue queue, VkCommandBuffer cmd, VkFence fence)
{
    CHECK(vkEndCommandBuffer(cmd));
    CHECK(vkResetFences(device, 1, &fence));
    VkSubmitInfo info = {.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,
        .commandBufferCount=1, .pCommandBuffers=&cmd};
    CHECK(vkQueueSubmit(queue, 1, &info, fence));
    CHECK(vkWaitForFences(device, 1, &fence, VK_TRUE, UINT64_C(10000000000)));
}

int main(int argc, char **argv)
{
    REQUIRE(argc == 5);
    uint32_t size = (uint32_t)strtoul(argv[2], NULL, 10);
    bool noise = !strcmp(argv[3], "noise");
    bool rgb9 = !strcmp(argv[3], "rgb9e5");
    uint32_t rounds = (uint32_t)strtoul(argv[4], NULL, 10);
    REQUIRE(size >= 64 && size <= 4096 && !(size&(size-1)));
    REQUIRE(rounds >= 1 && rounds <= 100);
    setvbuf(stdout, NULL, _IOLBF, 0);
    VkApplicationInfo app = {.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .pApplicationName="limen-texture-usage", .apiVersion=VK_API_VERSION_1_3};
    const char *portability = VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
    VkInstanceCreateInfo ici = {.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        .pApplicationInfo=&app, .flags=VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,
        .enabledExtensionCount=1, .ppEnabledExtensionNames=&portability};
    VkInstance instance; CHECK(vkCreateInstance(&ici,NULL,&instance));
    VkPhysicalDevice physical; uint32_t count=1;
    CHECK(vkEnumeratePhysicalDevices(instance,&count,&physical));
    VkPhysicalDeviceDriverProperties driver = {.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
    VkPhysicalDeviceProperties2 properties = {.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
        .pNext=&driver};
    vkGetPhysicalDeviceProperties2(physical,&properties);
    REQUIRE(driver.driverID == VK_DRIVER_ID_MESA_KOSMICKRISP);
    uint32_t queue_count=0;
    vkGetPhysicalDeviceQueueFamilyProperties(physical,&queue_count,NULL);
    VkQueueFamilyProperties *families=calloc(queue_count,sizeof(*families)); REQUIRE(families);
    vkGetPhysicalDeviceQueueFamilyProperties(physical,&queue_count,families);
    uint32_t family=queue_count;
    for (uint32_t i=0;i<queue_count;i++)
        if ((families[i].queueFlags&VK_QUEUE_COMPUTE_BIT) && families[i].timestampValidBits==64) {
            family=i; break;
        }
    REQUIRE(family<queue_count); free(families);
    float priority=1;
    VkDeviceQueueCreateInfo qci={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex=family,.queueCount=1,.pQueuePriorities=&priority};
    VkDeviceCreateInfo dci={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .queueCreateInfoCount=1,.pQueueCreateInfos=&qci};
    VkDevice device; CHECK(vkCreateDevice(physical,&dci,NULL,&device));
    VkQueue queue; vkGetDeviceQueue(device,family,0,&queue);
    VkDeviceSize bytes=(VkDeviceSize)size*size*4;
    struct buffer upload=make_buffer(physical,device,bytes,VK_BUFFER_USAGE_TRANSFER_SRC_BIT);
    struct buffer output=make_buffer(physical,device,bytes,
        VK_BUFFER_USAGE_TRANSFER_DST_BIT | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT);
    for (uint32_t y=0;y<size;y++) for (uint32_t x=0;x<size;x++)
        upload.map[(size_t)y*size+x] = rgb9 ?
            (0x78000000u | ((x&0x1ffu)) | ((y&0x1ffu)<<9) | (((x+y)&0x1ffu)<<18)) :
            pixel(x,y,size,noise);
    memset(output.map,0xcd,(size_t)bytes);
    VkFormat format=rgb9?VK_FORMAT_E5B9G9R9_UFLOAT_PACK32:VK_FORMAT_R8G8B8A8_UNORM;
    struct image texture=make_image(physical,device,size,format);
    struct image copied=make_image(physical,device,size,format);
    VkCommandPoolCreateInfo cpci={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
        .flags=VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,.queueFamilyIndex=family};
    VkCommandPool pool; CHECK(vkCreateCommandPool(device,&cpci,NULL,&pool));
    VkCommandBufferAllocateInfo cbai={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        .commandPool=pool,.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,.commandBufferCount=1};
    VkCommandBuffer cmd; CHECK(vkAllocateCommandBuffers(device,&cbai,&cmd));
    VkFenceCreateInfo fci={.sType=VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    VkFence fence; CHECK(vkCreateFence(device,&fci,NULL,&fence));
    VkCommandBufferBeginInfo begin={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    CHECK(vkBeginCommandBuffer(cmd,&begin));
    image_barrier(cmd,texture.handle,VK_IMAGE_LAYOUT_UNDEFINED,VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        0,VK_ACCESS_TRANSFER_WRITE_BIT);
    VkBufferImageCopy copy={.imageSubresource={VK_IMAGE_ASPECT_COLOR_BIT,0,0,1},
        .imageExtent={size,size,1}};
    vkCmdCopyBufferToImage(cmd,upload.handle,texture.handle,VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,1,&copy);
    image_barrier(cmd,texture.handle,VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
        VK_ACCESS_TRANSFER_WRITE_BIT,VK_ACCESS_TRANSFER_READ_BIT);
    image_barrier(cmd,copied.handle,VK_IMAGE_LAYOUT_UNDEFINED,VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        0,VK_ACCESS_TRANSFER_WRITE_BIT);
    VkImageCopy image_copy={.srcSubresource={VK_IMAGE_ASPECT_COLOR_BIT,0,0,1},
        .dstSubresource={VK_IMAGE_ASPECT_COLOR_BIT,0,0,1},.extent={size,size,1}};
    vkCmdCopyImage(cmd,texture.handle,VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
        copied.handle,VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,1,&image_copy);
    image_barrier(cmd,copied.handle,VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
        VK_ACCESS_TRANSFER_WRITE_BIT,VK_ACCESS_TRANSFER_READ_BIT);
    vkCmdCopyImageToBuffer(cmd,copied.handle,VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,output.handle,1,&copy);
    VkMemoryBarrier host_barrier={.sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,
        .srcAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT,.dstAccessMask=VK_ACCESS_HOST_READ_BIT};
    vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_PIPELINE_STAGE_HOST_BIT,
        0,1,&host_barrier,0,NULL,0,NULL);
    image_barrier(cmd,texture.handle,VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
        VK_ACCESS_TRANSFER_READ_BIT,VK_ACCESS_SHADER_READ_BIT);
    submit(device,queue,cmd,fence);
    size_t copy_mismatches=0;
    for (size_t i=0;i<(size_t)size*size;i++) copy_mismatches+=upload.map[i]!=output.map[i];
    printf("{\"kind\":\"copy\",\"format\":\"%s\",\"device\":\"%s\",\"words\":%zu,\"mismatches\":%zu}\n",
        rgb9?"rgb9e5":"rgba8",properties.properties.deviceName,(size_t)size*size,copy_mismatches);
    REQUIRE(!copy_mismatches);
    if (!rgb9) {
        VkImageViewCreateInfo ivci={.sType=VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,.image=texture.handle,
            .viewType=VK_IMAGE_VIEW_TYPE_2D,.format=format,
            .subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1}};
        VkImageView view; CHECK(vkCreateImageView(device,&ivci,NULL,&view));
        VkSamplerCreateInfo sci={.sType=VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
            .magFilter=VK_FILTER_NEAREST,.minFilter=VK_FILTER_NEAREST,
            .mipmapMode=VK_SAMPLER_MIPMAP_MODE_NEAREST,.maxLod=0,
            .addressModeU=VK_SAMPLER_ADDRESS_MODE_REPEAT,.addressModeV=VK_SAMPLER_ADDRESS_MODE_REPEAT,
            .addressModeW=VK_SAMPLER_ADDRESS_MODE_REPEAT};
        VkSampler sampler; CHECK(vkCreateSampler(device,&sci,NULL,&sampler));
        VkDescriptorSetLayoutBinding bindings[]={
            {0,VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,1,VK_SHADER_STAGE_COMPUTE_BIT,NULL},
            {1,VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,1,VK_SHADER_STAGE_COMPUTE_BIT,NULL}};
        VkDescriptorSetLayoutCreateInfo slci={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
            .bindingCount=2,.pBindings=bindings};
        VkDescriptorSetLayout set_layout; CHECK(vkCreateDescriptorSetLayout(device,&slci,NULL,&set_layout));
        VkPushConstantRange range={VK_SHADER_STAGE_COMPUTE_BIT,0,4};
        VkPipelineLayoutCreateInfo plci={.sType=VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
            .setLayoutCount=1,.pSetLayouts=&set_layout,.pushConstantRangeCount=1,.pPushConstantRanges=&range};
        VkPipelineLayout layout; CHECK(vkCreatePipelineLayout(device,&plci,NULL,&layout));
        VkShaderModule module=load_shader(device,argv[1]); REQUIRE(module);
        VkComputePipelineCreateInfo pci={.sType=VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
            .stage={.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                .stage=VK_SHADER_STAGE_COMPUTE_BIT,.module=module,.pName="main"},.layout=layout};
        VkPipeline pipeline; CHECK(vkCreateComputePipelines(device,VK_NULL_HANDLE,1,&pci,NULL,&pipeline));
        VkDescriptorPoolSize sizes[]={{VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,1},
            {VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,1}};
        VkDescriptorPoolCreateInfo dpci={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
            .maxSets=1,.poolSizeCount=2,.pPoolSizes=sizes};
        VkDescriptorPool descriptor_pool; CHECK(vkCreateDescriptorPool(device,&dpci,NULL,&descriptor_pool));
        VkDescriptorSetAllocateInfo dsai={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
            .descriptorPool=descriptor_pool,.descriptorSetCount=1,.pSetLayouts=&set_layout};
        VkDescriptorSet set; CHECK(vkAllocateDescriptorSets(device,&dsai,&set));
        VkDescriptorImageInfo image_info={sampler,view,VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
        VkDescriptorBufferInfo buffer_info={output.handle,0,bytes};
        VkWriteDescriptorSet writes[]={
            {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=set,.dstBinding=0,
             .descriptorCount=1,.descriptorType=VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,.pImageInfo=&image_info},
            {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=set,.dstBinding=1,
             .descriptorCount=1,.descriptorType=VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,.pBufferInfo=&buffer_info}};
        vkUpdateDescriptorSets(device,2,writes,0,NULL);
        VkQueryPoolCreateInfo qpci={.sType=VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO,
            .queryType=VK_QUERY_TYPE_TIMESTAMP,.queryCount=2};
        VkQueryPool queries; CHECK(vkCreateQueryPool(device,&qpci,NULL,&queries));
        for (uint32_t round=0;round<rounds+32;round++) {
            CHECK(vkResetCommandBuffer(cmd,0)); CHECK(vkBeginCommandBuffer(cmd,&begin));
            vkCmdResetQueryPool(cmd,queries,0,2);
            vkCmdBindPipeline(cmd,VK_PIPELINE_BIND_POINT_COMPUTE,pipeline);
            vkCmdBindDescriptorSets(cmd,VK_PIPELINE_BIND_POINT_COMPUTE,layout,0,1,&set,0,NULL);
            vkCmdPushConstants(cmd,layout,VK_SHADER_STAGE_COMPUTE_BIT,0,4,&size);
            vkCmdWriteTimestamp(cmd,VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,queries,0);
            vkCmdDispatch(cmd,size/16,size/16,1);
            vkCmdWriteTimestamp(cmd,VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT,queries,1);
            host_barrier.srcAccessMask=VK_ACCESS_SHADER_WRITE_BIT;
            vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_PIPELINE_STAGE_HOST_BIT,
                0,1,&host_barrier,0,NULL,0,NULL);
            submit(device,queue,cmd,fence);
            uint64_t ticks[2];
            CHECK(vkGetQueryPoolResults(device,queries,0,2,sizeof(ticks),ticks,sizeof(uint64_t),
                VK_QUERY_RESULT_64_BIT|VK_QUERY_RESULT_WAIT_BIT));
            REQUIRE(ticks[1]>ticks[0]);
            if (round>=32) printf("{\"kind\":\"sample\",\"pattern\":\"%s\",\"size\":%u,\"round\":%u,\"gpu_ms\":%.9f}\n",
                noise?"noise":"blocks",size,round-32,
                (double)(ticks[1]-ticks[0])*properties.properties.limits.timestampPeriod/1e6);
        }
        uint32_t checked=0,mismatches=0;
        for (uint32_t sample=0;sample<1024;sample++) {
            uint32_t x=(sample*769u)&(size-1),y=(sample*311u)&(size-1),expected=0;
            for (uint32_t i=0;i<16;i++) {
                uint32_t p=pixel((x+i*127u)&(size-1),(y+i*257u)&(size-1),size,noise);
                expected+=(p&255u)+3u*((p>>8)&255u)+5u*((p>>16)&255u)+7u*(p>>24);
            }
            mismatches+=output.map[(size_t)y*size+x]!=expected;checked++;
        }
        uint64_t hash=UINT64_C(1469598103934665603);
        for (size_t i=0;i<(size_t)size*size;i++) { hash^=output.map[i];hash*=UINT64_C(1099511628211); }
        printf("{\"kind\":\"output\",\"checked\":%u,\"mismatches\":%u,\"hash\":\"%016" PRIx64 "\"}\n",
            checked,mismatches,hash);
        REQUIRE(!mismatches);
        vkDestroyQueryPool(device,queries,NULL);vkDestroyDescriptorPool(device,descriptor_pool,NULL);
        vkDestroyPipeline(device,pipeline,NULL);vkDestroyShaderModule(device,module,NULL);
        vkDestroyPipelineLayout(device,layout,NULL);vkDestroyDescriptorSetLayout(device,set_layout,NULL);
        vkDestroySampler(device,sampler,NULL);vkDestroyImageView(device,view,NULL);
    }
    vkDestroyFence(device,fence,NULL);vkDestroyCommandPool(device,pool,NULL);
    vkDestroyImage(device,texture.handle,NULL);vkFreeMemory(device,texture.memory,NULL);
    vkDestroyImage(device,copied.handle,NULL);vkFreeMemory(device,copied.memory,NULL);
    vkUnmapMemory(device,upload.memory);vkDestroyBuffer(device,upload.handle,NULL);vkFreeMemory(device,upload.memory,NULL);
    vkUnmapMemory(device,output.memory);vkDestroyBuffer(device,output.handle,NULL);vkFreeMemory(device,output.memory,NULL);
    vkDestroyDevice(device,NULL);vkDestroyInstance(instance,NULL);
    return 0;
}
