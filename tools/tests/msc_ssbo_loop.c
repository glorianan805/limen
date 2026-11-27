/* Standalone native SSBO loop reduction. Assisted-by: LLM. */
#include <vulkan/vulkan.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(call) do { VkResult result_ = (call); if (result_ != VK_SUCCESS) { \
    fprintf(stderr, "%s: %d\n", #call, result_); exit(1); } } while (0)

static void *make_buffer(VkPhysicalDevice gpu, VkDevice dev, VkDeviceSize bytes,
                         VkBuffer *buffer, VkDeviceMemory *memory) {
    VkBufferCreateInfo bi = {.sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
        .size=bytes, .usage=VK_BUFFER_USAGE_STORAGE_BUFFER_BIT};
    CHECK(vkCreateBuffer(dev, &bi, NULL, buffer));
    VkMemoryRequirements req; vkGetBufferMemoryRequirements(dev, *buffer, &req);
    VkPhysicalDeviceMemoryProperties props; vkGetPhysicalDeviceMemoryProperties(gpu, &props);
    uint32_t type;
    for (type=0; type<props.memoryTypeCount; type++)
        if ((req.memoryTypeBits & (1u << type)) &&
            (props.memoryTypes[type].propertyFlags & 6) == 6) break;
    if (type == props.memoryTypeCount) exit(2);
    VkMemoryAllocateInfo ai = {.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize=req.size, .memoryTypeIndex=type};
    CHECK(vkAllocateMemory(dev, &ai, NULL, memory));
    CHECK(vkBindBufferMemory(dev, *buffer, *memory, 0));
    void *data; CHECK(vkMapMemory(dev, *memory, 0, bytes, 0, &data)); return data;
}

int main(int argc, char **argv) {
    if (argc != 4 && argc != 6) return 2;
    int tess = argc == 6;
    int compute = getenv("SSBO_LOOP_COMPUTE") != NULL;
    if (compute && tess) return 2;
    unsigned bytes=(unsigned)strtoul(argv[2], NULL, 0), vertices=(unsigned)strtoul(argv[3], NULL, 0);
    if (!bytes || bytes%16 || bytes > 1048576 || !vertices) return 2;
    const char *expected_arg=getenv("SSBO_LOOP_EXPECT_BYTES");
    unsigned expected=expected_arg ? (unsigned)strtoul(expected_arg, NULL, 0) : bytes;
    if (expected>bytes || expected%4) return 2;
    VkApplicationInfo app={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO, .apiVersion=VK_API_VERSION_1_1};
    VkInstanceCreateInfo ici={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo=&app};
    VkInstance instance; CHECK(vkCreateInstance(&ici, NULL, &instance));
    uint32_t count=1; VkPhysicalDevice gpu; CHECK(vkEnumeratePhysicalDevices(instance, &count, &gpu));
    VkPhysicalDeviceFeatures features; vkGetPhysicalDeviceFeatures(gpu, &features);
    float priority=1; VkDeviceQueueCreateInfo qi={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueCount=1, .pQueuePriorities=&priority};
    VkDeviceCreateInfo di={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .queueCreateInfoCount=1,
        .pQueueCreateInfos=&qi, .pEnabledFeatures=&features};
    VkDevice dev; CHECK(vkCreateDevice(gpu, &di, NULL, &dev));
    VkQueue queue; vkGetDeviceQueue(dev, 0, 0, &queue);
    VkBuffer buffers[2]; VkDeviceMemory memories[2];
    uint32_t *input=make_buffer(gpu, dev, bytes, &buffers[0], &memories[0]);
    uint32_t *output=make_buffer(gpu, dev, bytes, &buffers[1], &memories[1]);
    for (unsigned i=0;i<bytes/4;i++) input[i]=0x19283746u ^ (i*2654435761u);
    memset(output, 0, bytes);
    VkDescriptorSetLayoutBinding bindings[2];
    for (unsigned i=0;i<2;i++) bindings[i]=(VkDescriptorSetLayoutBinding){.binding=i,
        .descriptorType=VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .descriptorCount=1, .stageFlags=VK_SHADER_STAGE_ALL};
    VkDescriptorSetLayoutCreateInfo sli={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
        .bindingCount=2, .pBindings=bindings};
    VkDescriptorSetLayout sl; CHECK(vkCreateDescriptorSetLayout(dev, &sli, NULL, &sl));
    VkPipelineLayoutCreateInfo pli={.sType=VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        .setLayoutCount=1, .pSetLayouts=&sl};
    VkPipelineLayout layout; CHECK(vkCreatePipelineLayout(dev, &pli, NULL, &layout));
    VkDescriptorPoolSize ps={VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 2};
    VkDescriptorPoolCreateInfo dpi={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
        .maxSets=1, .poolSizeCount=1, .pPoolSizes=&ps};
    VkDescriptorPool pool; CHECK(vkCreateDescriptorPool(dev, &dpi, NULL, &pool));
    VkDescriptorSetAllocateInfo dai={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
        .descriptorPool=pool, .descriptorSetCount=1, .pSetLayouts=&sl};
    VkDescriptorSet set; CHECK(vkAllocateDescriptorSets(dev, &dai, &set));
    VkDescriptorBufferInfo infos[2]; VkWriteDescriptorSet writes[2];
    for (unsigned i=0;i<2;i++) {
        infos[i]=(VkDescriptorBufferInfo){buffers[i], 0, bytes};
        writes[i]=(VkWriteDescriptorSet){.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, .dstSet=set,
            .dstBinding=i, .descriptorCount=1, .descriptorType=VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .pBufferInfo=&infos[i]};
    }
    vkUpdateDescriptorSets(dev, 2, writes, 0, NULL);
    VkShaderModule shaders[3]; VkPipelineShaderStageCreateInfo stages[3];
    VkShaderStageFlagBits bits[]={VK_SHADER_STAGE_VERTEX_BIT, VK_SHADER_STAGE_TESSELLATION_CONTROL_BIT,
        VK_SHADER_STAGE_TESSELLATION_EVALUATION_BIT};
    unsigned stage_count=tess ? 3 : 1;
    for (unsigned i=0;i<stage_count;i++) {
    FILE *file=fopen(argv[i ? i+3 : 1], "rb"); if (!file) return 2;
    fseek(file, 0, SEEK_END); long length=ftell(file); rewind(file);
    if (length<=0 || length%4) return 2;
    uint32_t *code=malloc((size_t)length); if (!code || fread(code, 1, (size_t)length, file)!=(size_t)length) return 2;
    fclose(file);
    VkShaderModuleCreateInfo smi={.sType=VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        .codeSize=(size_t)length, .pCode=code};
    CHECK(vkCreateShaderModule(dev, &smi, NULL, &shaders[i])); free(code);
    stages[i]=(VkPipelineShaderStageCreateInfo){.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
        .stage=compute ? VK_SHADER_STAGE_COMPUTE_BIT : bits[i], .module=shaders[i], .pName="main"};
    }
    VkSubpassDescription subpass={.pipelineBindPoint=VK_PIPELINE_BIND_POINT_GRAPHICS};
    VkRenderPassCreateInfo rpi={.sType=VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
        .subpassCount=1, .pSubpasses=&subpass};
    VkRenderPass pass; CHECK(vkCreateRenderPass(dev, &rpi, NULL, &pass));
    VkFramebufferCreateInfo fbi={.sType=VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
        .renderPass=pass, .width=1, .height=1, .layers=1};
    VkFramebuffer framebuffer; CHECK(vkCreateFramebuffer(dev, &fbi, NULL, &framebuffer));
    VkPipelineVertexInputStateCreateInfo vi={.sType=VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};
    VkPipelineInputAssemblyStateCreateInfo ia={.sType=VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
        .topology=tess ? VK_PRIMITIVE_TOPOLOGY_PATCH_LIST : VK_PRIMITIVE_TOPOLOGY_POINT_LIST};
    VkPipelineTessellationStateCreateInfo ts={.sType=VK_STRUCTURE_TYPE_PIPELINE_TESSELLATION_STATE_CREATE_INFO,
        .patchControlPoints=3};
    VkPipelineRasterizationStateCreateInfo rs={.sType=VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
        .rasterizerDiscardEnable=VK_TRUE, .lineWidth=1};
    VkGraphicsPipelineCreateInfo pi={.sType=VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO, .stageCount=stage_count,
        .pStages=stages, .pVertexInputState=&vi, .pInputAssemblyState=&ia, .pRasterizationState=&rs,
        .pTessellationState=tess ? &ts : NULL,
        .layout=layout, .renderPass=pass};
    VkPipeline pipeline;
    if (compute) {
        VkComputePipelineCreateInfo ci={.sType=VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
            .stage=stages[0], .layout=layout};
        CHECK(vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &ci, NULL, &pipeline));
    } else CHECK(vkCreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1, &pi, NULL, &pipeline));
    if (getenv("SSBO_LOOP_PIPELINE_ONLY")) {
        CHECK(vkDeviceWaitIdle(dev));
        vkDestroyPipeline(dev, pipeline, NULL);
        vkDestroyDevice(dev, NULL);
        vkDestroyInstance(instance, NULL);
        puts("SSBO_LOOP:pipeline_only=1:submitted=0");
        return 0;
    }
    VkCommandPoolCreateInfo cpi={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
    VkCommandPool cp; CHECK(vkCreateCommandPool(dev, &cpi, NULL, &cp));
    VkCommandBufferAllocateInfo cai={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        .commandPool=cp, .level=VK_COMMAND_BUFFER_LEVEL_PRIMARY, .commandBufferCount=1};
    VkCommandBuffer cmd; CHECK(vkAllocateCommandBuffers(dev, &cai, &cmd));
    VkCommandBufferBeginInfo begin={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO}; CHECK(vkBeginCommandBuffer(cmd, &begin));
    VkRenderPassBeginInfo rb={.sType=VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, .renderPass=pass,
        .framebuffer=framebuffer, .renderArea={{0,0},{1,1}}};
    if (compute) {
        vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline);
        vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &set, 0, NULL);
        vkCmdDispatch(cmd, 1, 1, 1);
    } else {
        vkCmdBeginRenderPass(cmd, &rb, VK_SUBPASS_CONTENTS_INLINE);
        vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline);
        vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &set, 0, NULL);
        vkCmdDraw(cmd, vertices, 1, 0, 0); vkCmdEndRenderPass(cmd);
    }
    VkMemoryBarrier barrier={.sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,
        .srcAccessMask=VK_ACCESS_SHADER_WRITE_BIT, .dstAccessMask=VK_ACCESS_HOST_READ_BIT};
    vkCmdPipelineBarrier(cmd, compute ? VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT : VK_PIPELINE_STAGE_ALL_GRAPHICS_BIT,
        VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &barrier, 0, NULL, 0, NULL);
    CHECK(vkEndCommandBuffer(cmd));
    VkSubmitInfo si={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount=1, .pCommandBuffers=&cmd};
    CHECK(vkQueueSubmit(queue, 1, &si, VK_NULL_HANDLE)); CHECK(vkQueueWaitIdle(queue));
    unsigned bad=0; for (unsigned i=0;i<bytes/4;i++) bad+=output[i]!=(i<expected/4 ? input[i] : 0);
    printf("SSBO_LOOP:bytes=%u:expected_bytes=%u:vertices=%u:bad_words=%u\n", bytes, expected, vertices, bad);
    vkDestroyCommandPool(dev, cp, NULL); vkDestroyPipeline(dev, pipeline, NULL);
    vkDestroyFramebuffer(dev, framebuffer, NULL); vkDestroyRenderPass(dev, pass, NULL);
    for (unsigned i=0;i<stage_count;i++) vkDestroyShaderModule(dev, shaders[i], NULL);
    vkDestroyDescriptorPool(dev, pool, NULL);
    vkDestroyPipelineLayout(dev, layout, NULL); vkDestroyDescriptorSetLayout(dev, sl, NULL);
    for (unsigned i=0;i<2;i++) { vkUnmapMemory(dev, memories[i]); vkDestroyBuffer(dev, buffers[i], NULL); vkFreeMemory(dev, memories[i], NULL); }
    vkDestroyDevice(dev, NULL); vkDestroyInstance(instance, NULL); return bad!=0;
}
