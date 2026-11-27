/* Minimal-feature MSC MSAA/input-attachment output and render-cache control.
 * Reuse established native Vulkan helpers. Assisted-by: LLM.
 */
#define main geometry_fixture_main
#include "kosmickrisp_geometry_shader.c"
#undef main

#define CHECK(call) do { VkResult r = (call); if (r != VK_SUCCESS) { \
    fprintf(stderr, "%s: %d\n", #call, r); exit(1); } } while (0)

int main(int argc, char **argv) {
    if (argc < 5 || argc > 12 ||
        (strcmp(argv[4], "off") && strcmp(argv[4], "on") && strcmp(argv[4], "blend"))) {
        fprintf(stderr, "usage: %s fullscreen.vert.spv sample.frag.spv input.frag.spv off|on|blend [--sparse-enabled] [--constant-output] [--statistics-enabled] [--samples=2|4|8] [--cache-topology-control] [--expect-cache-rejection] [--unused-dynamic-bindings]\n", argv[0]);
        return 2;
    }
    const uint32_t width = 64, height = 32;
    bool shading = strcmp(argv[4], "off") != 0, blending = !strcmp(argv[4], "blend");
    bool sparse_enabled = false, constant_output = false, statistics_enabled = false;
    bool cache_control = false, expect_cache_rejection = false, unused_dynamic_bindings = false;
    VkResult cache_unsupported_result = VK_SUCCESS;
    uint32_t sample_count = 4;
    for (int i = 5; i < argc; i++) {
        if (!strcmp(argv[i], "--sparse-enabled")) sparse_enabled = true;
        else if (!strcmp(argv[i], "--constant-output")) constant_output = true;
        else if (!strcmp(argv[i], "--statistics-enabled")) statistics_enabled = true;
        else if (!strcmp(argv[i], "--cache-topology-control")) cache_control = true;
        else if (!strcmp(argv[i], "--expect-cache-rejection")) expect_cache_rejection = true;
        else if (!strcmp(argv[i], "--unused-dynamic-bindings")) unused_dynamic_bindings = true;
        else if (!strncmp(argv[i], "--samples=", 10)) sample_count = (uint32_t)strtoul(argv[i]+10, NULL, 10);
        else return 2;
    }
    if (sample_count != 2 && sample_count != 4 && sample_count != 8) return 2;
    VkInstance instance;
    const char *ext = VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
    bool portability = has_instance_extension(ext);
    VkApplicationInfo app = {.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO, .apiVersion=VK_API_VERSION_1_3};
    VkInstanceCreateInfo ici = {.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo=&app,
        .flags=portability?VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR:0,
        .enabledExtensionCount=portability?1:0, .ppEnabledExtensionNames=&ext};
    CHECK(vkCreateInstance(&ici, NULL, &instance));
    uint32_t count = 1;
    VkPhysicalDevice physical;
    CHECK(vkEnumeratePhysicalDevices(instance, &count, &physical));
    if (count != 1) return 1;
    VkPhysicalDeviceDriverProperties driver = {.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
    VkPhysicalDeviceProperties2 props = {.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext=&driver};
    vkGetPhysicalDeviceProperties2(physical, &props);
    if (driver.driverID != VK_DRIVER_ID_MESA_KOSMICKRISP || !props.properties.limits.standardSampleLocations) return 1;
    VkPhysicalDeviceExtendedDynamicStateFeaturesEXT dynamic_features = {
        .sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTENDED_DYNAMIC_STATE_FEATURES_EXT};
    VkPhysicalDeviceFeatures2 supported2 = {.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
        .pNext=&dynamic_features};
    vkGetPhysicalDeviceFeatures2(physical, &supported2);
    VkPhysicalDeviceFeatures supported = supported2.features;
    if (unused_dynamic_bindings && !dynamic_features.extendedDynamicState) return 1;
    if (!supported.sampleRateShading || (sparse_enabled && !supported.sparseBinding) ||
        (statistics_enabled && !supported.pipelineStatisticsQuery)) return 1;
    VkImageFormatProperties ifp;
    CHECK(vkGetPhysicalDeviceImageFormatProperties(physical, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_TYPE_2D,
        VK_IMAGE_TILING_OPTIMAL, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT|VK_IMAGE_USAGE_INPUT_ATTACHMENT_BIT, 0, &ifp));
    if (!(ifp.sampleCounts & sample_count)) return 1;
    uint32_t n = 0;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &n, NULL);
    VkQueueFamilyProperties *families = calloc(n, sizeof(*families));
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &n, families);
    uint32_t family = 0;
    while (family < n && !(families[family].queueFlags & VK_QUEUE_GRAPHICS_BIT)) family++;
    free(families);
    if (family == n) return 1;
    float priority = 1;
    VkDeviceQueueCreateInfo qci = {.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex=family, .queueCount=1, .pQueuePriorities=&priority};
    /* Explicit minimal feature profile. The unused-binding arm alone enables dynamic stride. */
    VkPhysicalDeviceFeatures enabled = {.sampleRateShading=VK_TRUE, .sparseBinding=sparse_enabled,
        .pipelineStatisticsQuery=statistics_enabled};
    const char *dynamic_extension = VK_EXT_EXTENDED_DYNAMIC_STATE_EXTENSION_NAME;
    dynamic_features.extendedDynamicState = unused_dynamic_bindings;
    VkDeviceCreateInfo dci = {.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .pNext=unused_dynamic_bindings?&dynamic_features:NULL,
        .enabledExtensionCount=unused_dynamic_bindings?1:0, .ppEnabledExtensionNames=&dynamic_extension,
        .queueCreateInfoCount=1, .pQueueCreateInfos=&qci, .pEnabledFeatures=&enabled};
    VkDevice d;
    CHECK(vkCreateDevice(physical, &dci, NULL, &d));
    fprintf(stderr, "MSC_SAMPLE_PROFILE enabled_core=sampleRateShading%s%s enabled_extensions=%s sparseBinding=%u pipelineStatisticsQuery=%u minLod=0 customBorderColors=0\n",
        sparse_enabled?",sparseBinding":"", statistics_enabled?",pipelineStatisticsQuery":"",
        unused_dynamic_bindings?"extendedDynamicState":"none", sparse_enabled, statistics_enabled);
    VkQueue q;
    vkGetDeviceQueue(d, family, 0, &q);
    VkImage images[2];
    VkImageView views[2];
    VkDeviceMemory memory[2];
    for (uint32_t i = 0; i < 2; i++) {
        VkImageCreateInfo ci = {.sType=VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO, .imageType=VK_IMAGE_TYPE_2D,
            .format=VK_FORMAT_R8G8B8A8_UNORM, .extent={width,height,1}, .mipLevels=1, .arrayLayers=1,
            .samples=i?VK_SAMPLE_COUNT_1_BIT:sample_count, .tiling=VK_IMAGE_TILING_OPTIMAL,
            .usage=VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT|(i?VK_IMAGE_USAGE_TRANSFER_SRC_BIT:VK_IMAGE_USAGE_INPUT_ATTACHMENT_BIT)};
        CHECK(vkCreateImage(d, &ci, NULL, &images[i]));
        VkMemoryRequirements req;
        vkGetImageMemoryRequirements(d, images[i], &req);
        uint32_t type = memory_type(physical, req.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
        if (type == UINT32_MAX) return 1;
        VkMemoryAllocateInfo ai = {.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            .allocationSize=req.size+req.alignment, .memoryTypeIndex=type};
        CHECK(vkAllocateMemory(d, &ai, NULL, &memory[i]));
        CHECK(vkBindImageMemory(d, images[i], memory[i], req.alignment));
        VkImageViewCreateInfo vi = {.sType=VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
            .image=images[i], .viewType=VK_IMAGE_VIEW_TYPE_2D, .format=ci.format,
            .subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1}};
        CHECK(vkCreateImageView(d, &vi, NULL, &views[i]));
    }
    VkAttachmentDescription attachments[2];
    for (uint32_t i = 0; i < 2; i++) attachments[i] = (VkAttachmentDescription){
        .format=VK_FORMAT_R8G8B8A8_UNORM, .samples=i?VK_SAMPLE_COUNT_1_BIT:sample_count,
        .loadOp=VK_ATTACHMENT_LOAD_OP_CLEAR, .storeOp=VK_ATTACHMENT_STORE_OP_STORE,
        .stencilLoadOp=VK_ATTACHMENT_LOAD_OP_DONT_CARE, .stencilStoreOp=VK_ATTACHMENT_STORE_OP_DONT_CARE,
        .initialLayout=VK_IMAGE_LAYOUT_UNDEFINED,
        .finalLayout=i?VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL:VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
    VkAttachmentReference colors[2] = {{0,VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL},{1,VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL}};
    VkAttachmentReference input = {0,VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
    VkSubpassDescription subpasses[2] = {
        {.pipelineBindPoint=VK_PIPELINE_BIND_POINT_GRAPHICS, .colorAttachmentCount=1, .pColorAttachments=&colors[0]},
        {.pipelineBindPoint=VK_PIPELINE_BIND_POINT_GRAPHICS, .colorAttachmentCount=1, .pColorAttachments=&colors[1],
         .inputAttachmentCount=1, .pInputAttachments=&input}};
    VkSubpassDependency deps[2] = {
        {.srcSubpass=0, .dstSubpass=1, .srcStageMask=VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
         .dstStageMask=VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT, .srcAccessMask=VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
         .dstAccessMask=VK_ACCESS_INPUT_ATTACHMENT_READ_BIT, .dependencyFlags=VK_DEPENDENCY_BY_REGION_BIT},
        {.srcSubpass=1, .dstSubpass=VK_SUBPASS_EXTERNAL, .srcStageMask=VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
         .dstStageMask=VK_PIPELINE_STAGE_TRANSFER_BIT, .srcAccessMask=VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
         .dstAccessMask=VK_ACCESS_TRANSFER_READ_BIT}};
    VkRenderPassCreateInfo rpci = {.sType=VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
        .attachmentCount=2, .pAttachments=attachments, .subpassCount=2, .pSubpasses=subpasses,
        .dependencyCount=2, .pDependencies=deps};
    VkRenderPass rp;
    CHECK(vkCreateRenderPass(d, &rpci, NULL, &rp));
    VkFramebufferCreateInfo fbci = {.sType=VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
        .renderPass=rp, .attachmentCount=2, .pAttachments=views, .width=width, .height=height, .layers=1};
    VkFramebuffer fb;
    CHECK(vkCreateFramebuffer(d, &fbci, NULL, &fb));
    VkDescriptorSetLayoutBinding binding = {.binding=0, .descriptorType=VK_DESCRIPTOR_TYPE_INPUT_ATTACHMENT,
        .descriptorCount=1, .stageFlags=VK_SHADER_STAGE_FRAGMENT_BIT};
    VkDescriptorSetLayoutCreateInfo slci = {.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
        .bindingCount=1, .pBindings=&binding};
    VkDescriptorSetLayout sl;
    CHECK(vkCreateDescriptorSetLayout(d, &slci, NULL, &sl));
    VkDescriptorPoolSize size = {VK_DESCRIPTOR_TYPE_INPUT_ATTACHMENT,1};
    VkDescriptorPoolCreateInfo dpci = {.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
        .maxSets=1, .poolSizeCount=1, .pPoolSizes=&size};
    VkDescriptorPool dp;
    CHECK(vkCreateDescriptorPool(d, &dpci, NULL, &dp));
    VkDescriptorSetAllocateInfo sai = {.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
        .descriptorPool=dp, .descriptorSetCount=1, .pSetLayouts=&sl};
    VkDescriptorSet set;
    CHECK(vkAllocateDescriptorSets(d, &sai, &set));
    VkDescriptorImageInfo ii = {.imageView=views[0], .imageLayout=VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
    VkWriteDescriptorSet write = {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, .dstSet=set,
        .descriptorCount=1, .descriptorType=VK_DESCRIPTOR_TYPE_INPUT_ATTACHMENT, .pImageInfo=&ii};
    vkUpdateDescriptorSets(d, 1, &write, 0, NULL);
    VkPushConstantRange push_range = {VK_SHADER_STAGE_FRAGMENT_BIT,0,sizeof(sample_count)};
    VkPipelineLayoutCreateInfo plci = {.sType=VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        .setLayoutCount=1, .pSetLayouts=&sl, .pushConstantRangeCount=1, .pPushConstantRanges=&push_range};
    VkPipelineLayout pl;
    CHECK(vkCreatePipelineLayout(d, &plci, NULL, &pl));
    VkShaderModule shaders[3] = {load_shader(d,argv[1]),load_shader(d,argv[2]),load_shader(d,argv[3])};
    if (!shaders[0] || !shaders[1] || !shaders[2]) return 1;
    VkPipeline pipelines[2];
    VkPipelineCache pipeline_cache = VK_NULL_HANDLE;
    if (cache_control) {
        if (!shading) return 2;
        VkPipelineCacheCreateInfo pci = {.sType=VK_STRUCTURE_TYPE_PIPELINE_CACHE_CREATE_INFO};
        CHECK(vkCreatePipelineCache(d, &pci, NULL, &pipeline_cache));
    }
    /* VertexID-only shader: both declared bindings are deliberately unused. */
    VkVertexInputBindingDescription unused_bindings[2] = {{3,0,VK_VERTEX_INPUT_RATE_VERTEX},{5,0,VK_VERTEX_INPUT_RATE_VERTEX}};
    VkPipelineVertexInputStateCreateInfo vis = {.sType=VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,
        .vertexBindingDescriptionCount=unused_dynamic_bindings?2:0, .pVertexBindingDescriptions=unused_bindings};
    VkDynamicState stride_state = VK_DYNAMIC_STATE_VERTEX_INPUT_BINDING_STRIDE;
    VkPipelineDynamicStateCreateInfo dynamic_state = {.sType=VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO,
        .dynamicStateCount=1, .pDynamicStates=&stride_state};
    VkPipelineInputAssemblyStateCreateInfo ia = {.sType=VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
        .topology=VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST};
    VkViewport viewport = {0,0,width,height,0,1};
    VkRect2D rect = {{0,0},{width,height}};
    VkPipelineViewportStateCreateInfo vp = {.sType=VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
        .viewportCount=1, .pViewports=&viewport, .scissorCount=1, .pScissors=&rect};
    VkPipelineRasterizationStateCreateInfo rs = {.sType=VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
        .polygonMode=VK_POLYGON_MODE_FILL, .lineWidth=1};
    VkPipelineMultisampleStateCreateInfo ms = {.sType=VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO};
    VkPipelineColorBlendAttachmentState blend = {.colorWriteMask=15,
        .srcColorBlendFactor=VK_BLEND_FACTOR_ONE, .dstColorBlendFactor=VK_BLEND_FACTOR_ONE,
        .colorBlendOp=VK_BLEND_OP_ADD, .srcAlphaBlendFactor=VK_BLEND_FACTOR_ONE,
        .dstAlphaBlendFactor=VK_BLEND_FACTOR_ONE, .alphaBlendOp=VK_BLEND_OP_ADD};
    VkPipelineColorBlendStateCreateInfo bs = {.sType=VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
        .attachmentCount=1, .pAttachments=&blend};
    for (uint32_t i = 0; i < 2; i++) {
        blend.blendEnable = i == 0 && blending;
        ms.rasterizationSamples = i?VK_SAMPLE_COUNT_1_BIT:sample_count;
        ms.sampleShadingEnable = i == 0 && shading;
        ms.minSampleShading = ms.sampleShadingEnable?1.0f:0.0f;
        VkPipelineShaderStageCreateInfo stages[2] = {
            {.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage=VK_SHADER_STAGE_VERTEX_BIT, .module=shaders[0], .pName="main"},
            {.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage=VK_SHADER_STAGE_FRAGMENT_BIT, .module=shaders[i+1], .pName="main"}};
        VkGraphicsPipelineCreateInfo ci = {.sType=VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
            .stageCount=2, .pStages=stages, .pVertexInputState=&vis, .pInputAssemblyState=&ia,
            .pViewportState=&vp, .pRasterizationState=&rs, .pMultisampleState=&ms,
            .pColorBlendState=&bs, .pDynamicState=unused_dynamic_bindings?&dynamic_state:NULL,
            .layout=pl, .renderPass=rp, .subpass=i};
        fprintf(stderr, "MSC_SAMPLE_PIPELINE variant=%s subpass=%u sample_shading=%u blend=%u\n", argv[4], i, ms.sampleShadingEnable, blend.blendEnable);
        CHECK(vkCreateGraphicsPipelines(d, pipeline_cache, 1, &ci, NULL, &pipelines[i]));
        if (cache_control && i == 0) {
            VkPipeline duplicate = VK_NULL_HANDLE;
            fprintf(stderr, "MSC_SAMPLE_OBJECT_CACHE same_state_reuse=begin\n");
            CHECK(vkCreateGraphicsPipelines(d, pipeline_cache, 1, &ci, NULL, &duplicate));
            vkDestroyPipeline(d, duplicate, NULL);
            duplicate = VK_NULL_HANDLE;
            ia.topology = VK_PRIMITIVE_TOPOLOGY_LINE_LIST;
            fprintf(stderr, "MSC_SAMPLE_OBJECT_CACHE changed_topology=line expected_rejection=%u\n", expect_cache_rejection);
            cache_unsupported_result = vkCreateGraphicsPipelines(d, pipeline_cache, 1, &ci, NULL, &duplicate);
            if (duplicate) vkDestroyPipeline(d, duplicate, NULL);
            ia.topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST;
            fprintf(stderr, "MSC_SAMPLE_OBJECT_CACHE unsupported_result=%d\n", cache_unsupported_result);
            if ((cache_unsupported_result != VK_SUCCESS) != expect_cache_rejection) return 1;
        }
    }
    VkBufferCreateInfo bci = {.sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
        .size=width*height*4, .usage=VK_BUFFER_USAGE_TRANSFER_DST_BIT|
            (unused_dynamic_bindings?VK_BUFFER_USAGE_VERTEX_BUFFER_BIT:0)};
    VkBuffer buffer;
    CHECK(vkCreateBuffer(d, &bci, NULL, &buffer));
    VkMemoryRequirements req;
    vkGetBufferMemoryRequirements(d, buffer, &req);
    uint32_t type = memory_type(physical, req.memoryTypeBits, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT);
    if (type == UINT32_MAX) return 1;
    VkMemoryAllocateInfo mai = {.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize=req.size, .memoryTypeIndex=type};
    VkDeviceMemory bm;
    CHECK(vkAllocateMemory(d, &mai, NULL, &bm));
    CHECK(vkBindBufferMemory(d, buffer, bm, 0));
    VkCommandPoolCreateInfo cpci = {.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, .queueFamilyIndex=family};
    VkCommandPool pool;
    CHECK(vkCreateCommandPool(d, &cpci, NULL, &pool));
    VkCommandBufferAllocateInfo cai = {.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        .commandPool=pool, .level=VK_COMMAND_BUFFER_LEVEL_PRIMARY, .commandBufferCount=1};
    VkCommandBuffer cmd;
    CHECK(vkAllocateCommandBuffers(d, &cai, &cmd));
    VkCommandBufferBeginInfo begin = {.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    CHECK(vkBeginCommandBuffer(cmd, &begin));
    if (unused_dynamic_bindings) {
        VkDeviceSize offset = 0, size = VK_WHOLE_SIZE, stride = 16;
        vkCmdBindVertexBuffers2(cmd, 3, 1, &buffer, &offset, &size, &stride);
        vkCmdBindVertexBuffers2(cmd, 5, 1, &buffer, &offset, &size, &stride);
    }
    VkClearValue clears[2] = {{{.float32={0,0,0.25f,0}}},{{.float32={0,0,0,0}}}};
    VkRenderPassBeginInfo rbi = {.sType=VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
        .renderPass=rp, .framebuffer=fb, .renderArea=rect, .clearValueCount=2, .pClearValues=clears};
    vkCmdBeginRenderPass(cmd, &rbi, VK_SUBPASS_CONTENTS_INLINE);
    vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipelines[0]);
    vkCmdDraw(cmd, 3, 1, 0, 0);
    vkCmdNextSubpass(cmd, VK_SUBPASS_CONTENTS_INLINE);
    vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipelines[1]);
    vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pl, 0, 1, &set, 0, NULL);
    vkCmdPushConstants(cmd, pl, VK_SHADER_STAGE_FRAGMENT_BIT, 0, sizeof(sample_count), &sample_count);
    vkCmdDraw(cmd, 3, 1, 0, 0);
    vkCmdEndRenderPass(cmd);
    VkBufferImageCopy copy = {.imageSubresource={VK_IMAGE_ASPECT_COLOR_BIT,0,0,1}, .imageExtent={width,height,1}};
    vkCmdCopyImageToBuffer(cmd, images[1], VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, buffer, 1, &copy);
    VkMemoryBarrier barrier = {.sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,
        .srcAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT, .dstAccessMask=VK_ACCESS_HOST_READ_BIT};
    vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &barrier, 0, NULL, 0, NULL);
    CHECK(vkEndCommandBuffer(cmd));
    VkSubmitInfo submit = {.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount=1, .pCommandBuffers=&cmd};
    VkFenceCreateInfo fci = {.sType=VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    VkFence fence;
    CHECK(vkCreateFence(d, &fci, NULL, &fence));
    CHECK(vkQueueSubmit(q, 1, &submit, fence));
    CHECK(vkWaitForFences(d, 1, &fence, VK_TRUE, UINT64_C(10000000000)));
    unsigned char *pixels;
    CHECK(vkMapMemory(d, bm, 0, VK_WHOLE_SIZE, 0, (void**)&pixels));
    VkMappedMemoryRange range = {.sType=VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, .memory=bm, .size=VK_WHOLE_SIZE};
    CHECK(vkInvalidateMappedMemoryRanges(d, 1, &range));
    const unsigned xy2[2][2] = {{12,12},{4,4}};
    const unsigned xy4[4][2] = {{6,2},{14,6},{2,10},{10,14}};
    const unsigned xy8[8][2] = {{9,5},{7,11},{13,9},{5,3},{3,13},{1,7},{11,15},{15,1}};
    const unsigned (*sample_xy)[2] = sample_count == 2?xy2:sample_count == 4?xy4:xy8;
    unsigned mismatches = 0;
    for (uint32_t y = 0; y < height; y++) for (uint32_t x = 0; x < width; x++) {
        unsigned sample = x % sample_count;
        int expected[4] = {shading&&!constant_output?(int)(sample_xy[sample][0]*255.0/16+0.5):128,
                           shading&&!constant_output?(int)(sample_xy[sample][1]*255.0/16+0.5):128,
                           blending?128:64,128};
        for (uint32_t c = 0; c < 4; c++) if (abs((int)pixels[(y*width+x)*4+c]-expected[c]) > 2) {
            if (mismatches < 8) fprintf(stderr, "pixel (%u,%u) channel %u: %u != %d\n",
                x,y,c,pixels[(y*width+x)*4+c],expected[c]);
            mismatches++;
        }
    }
    printf("{\"variant\":\"%s\",\"samples\":%u,\"pixels_checked\":%u,\"channel_mismatches\":%u,\"sample_shading\":%s,\"blend\":%s,\"enabled_features\":[\"sampleRateShading\"%s%s%s],\"unused_dynamic_bindings\":%s,\"cache_control\":%s,\"cache_unsupported_result\":%d}\n",
        argv[4], sample_count, width*height, mismatches, shading?"true":"false", blending?"true":"false",
        sparse_enabled?",\"sparseBinding\"":"", statistics_enabled?",\"pipelineStatisticsQuery\"":"",
        unused_dynamic_bindings?",\"extendedDynamicState\"":"", unused_dynamic_bindings?"true":"false",
        cache_control?"true":"false", cache_unsupported_result);
    vkUnmapMemory(d, bm);
    vkDestroyFence(d, fence, NULL);
    vkDestroyCommandPool(d, pool, NULL);
    vkDestroyBuffer(d, buffer, NULL);
    vkFreeMemory(d, bm, NULL);
    for (uint32_t i = 0; i < 2; i++) vkDestroyPipeline(d, pipelines[i], NULL);
    if (pipeline_cache) vkDestroyPipelineCache(d, pipeline_cache, NULL);
    for (uint32_t i = 0; i < 3; i++) vkDestroyShaderModule(d, shaders[i], NULL);
    vkDestroyPipelineLayout(d, pl, NULL);
    vkDestroyDescriptorPool(d, dp, NULL);
    vkDestroyDescriptorSetLayout(d, sl, NULL);
    vkDestroyFramebuffer(d, fb, NULL);
    vkDestroyRenderPass(d, rp, NULL);
    for (uint32_t i = 0; i < 2; i++) {
        vkDestroyImageView(d, views[i], NULL);
        vkDestroyImage(d, images[i], NULL);
        vkFreeMemory(d, memory[i], NULL);
    }
    vkDestroyDevice(d, NULL);
    vkDestroyInstance(instance, NULL);
    return mismatches != 0;
}
