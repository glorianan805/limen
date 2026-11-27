/* Offscreen rc55 regression. Reuses shader_pipelines.c's device/module harness.
 * Read every rendered pixel, including a zero-write-mask control. The integer
 * shader output and attachment match; only blendEnable asks for unsupported
 * behavior (tolerated by current upstream). No displayed-frame claim.
 */
static void color_control(VkPhysicalDevice physical, VkDevice device, uint32_t family,
                          const char *vertex_path, const char *fragment_path) {
    VkShaderModule vertex = module(device, vertex_path), fragment = module(device, fragment_path);
    VkPipelineLayoutCreateInfo lci = { .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO };
    VkPipelineLayout layout; CHECK(vkCreatePipelineLayout(device, &lci, NULL, &layout));
    VkAttachmentDescription attachment = { .format = VK_FORMAT_R32_UINT, .samples = VK_SAMPLE_COUNT_1_BIT,
        .loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR, .storeOp = VK_ATTACHMENT_STORE_OP_STORE,
        .initialLayout = VK_IMAGE_LAYOUT_UNDEFINED, .finalLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL };
    VkAttachmentReference reference = { 0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
    VkSubpassDescription sub = { .pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS,
        .colorAttachmentCount = 1, .pColorAttachments = &reference };
    VkSubpassDependency deps[2] = {
        { .srcSubpass = VK_SUBPASS_EXTERNAL, .dstSubpass = 0,
          .srcStageMask = VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, .dstStageMask = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
          .dstAccessMask = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT },
        { .srcSubpass = 0, .dstSubpass = VK_SUBPASS_EXTERNAL,
          .srcStageMask = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT, .dstStageMask = VK_PIPELINE_STAGE_TRANSFER_BIT,
          .srcAccessMask = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT, .dstAccessMask = VK_ACCESS_TRANSFER_READ_BIT } };
    VkRenderPassCreateInfo rp = { .sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO, .attachmentCount = 1,
        .pAttachments = &attachment, .subpassCount = 1, .pSubpasses = &sub, .dependencyCount = 2, .pDependencies = deps };
    VkRenderPass pass; CHECK(vkCreateRenderPass(device, &rp, NULL, &pass));
    VkImageCreateInfo ici = { .sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO, .imageType = VK_IMAGE_TYPE_2D,
        .format = attachment.format, .extent = {4, 4, 1}, .mipLevels = 1, .arrayLayers = 1,
        .samples = VK_SAMPLE_COUNT_1_BIT, .tiling = VK_IMAGE_TILING_OPTIMAL,
        .usage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT };
    VkImage image; CHECK(vkCreateImage(device, &ici, NULL, &image));
    VkPhysicalDeviceMemoryProperties mem; vkGetPhysicalDeviceMemoryProperties(physical, &mem);
    VkMemoryRequirements req; vkGetImageMemoryRequirements(device, image, &req);
    uint32_t type = 0; while (type < mem.memoryTypeCount && !(req.memoryTypeBits & (1u << type))) type++;
    if (type == mem.memoryTypeCount) exit(1);
    VkMemoryAllocateInfo ai = { .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize = req.size, .memoryTypeIndex = type };
    VkDeviceMemory im; CHECK(vkAllocateMemory(device, &ai, NULL, &im)); CHECK(vkBindImageMemory(device, image, im, 0));
    VkImageViewCreateInfo vi = { .sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, .image = image,
        .viewType = VK_IMAGE_VIEW_TYPE_2D, .format = attachment.format,
        .subresourceRange = { VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 } };
    VkImageView view; CHECK(vkCreateImageView(device, &vi, NULL, &view));
    VkFramebufferCreateInfo fi = { .sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO, .renderPass = pass,
        .attachmentCount = 1, .pAttachments = &view, .width = 4, .height = 4, .layers = 1 };
    VkFramebuffer framebuffer; CHECK(vkCreateFramebuffer(device, &fi, NULL, &framebuffer));
    VkBufferCreateInfo bci = { .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .size = 64,
        .usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT };
    VkBuffer buffer; CHECK(vkCreateBuffer(device, &bci, NULL, &buffer));
    vkGetBufferMemoryRequirements(device, buffer, &req);
    VkMemoryPropertyFlags wanted = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    type = 0; while (type < mem.memoryTypeCount && (!(req.memoryTypeBits & (1u << type)) ||
        (mem.memoryTypes[type].propertyFlags & wanted) != wanted)) type++;
    if (type == mem.memoryTypeCount) exit(1);
    ai.allocationSize = req.size; ai.memoryTypeIndex = type;
    VkDeviceMemory bm; CHECK(vkAllocateMemory(device, &ai, NULL, &bm)); CHECK(vkBindBufferMemory(device, buffer, bm, 0));
    uint32_t *pixels; CHECK(vkMapMemory(device, bm, 0, VK_WHOLE_SIZE, 0, (void**)&pixels));
    VkPipelineShaderStageCreateInfo stages[2] = {
        { .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_VERTEX_BIT, .module = vertex, .pName = "main" },
        { .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_FRAGMENT_BIT, .module = fragment, .pName = "main" } };
    VkPipelineVertexInputStateCreateInfo input = { .sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO };
    VkPipelineInputAssemblyStateCreateInfo assembly = { .sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
        .topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST };
    VkViewport viewport = { 0, 0, 4, 4, 0, 1 }; VkRect2D scissor = {{0,0},{4,4}};
    VkPipelineViewportStateCreateInfo vp = { .sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
        .viewportCount = 1, .pViewports = &viewport, .scissorCount = 1, .pScissors = &scissor };
    VkPipelineRasterizationStateCreateInfo raster = { .sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO, .lineWidth = 1 };
    VkPipelineMultisampleStateCreateInfo ms = { .sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
        .rasterizationSamples = VK_SAMPLE_COUNT_1_BIT };
    VkPipelineColorBlendAttachmentState blend = { .blendEnable = VK_TRUE,
        .srcColorBlendFactor = VK_BLEND_FACTOR_ONE, .dstColorBlendFactor = VK_BLEND_FACTOR_ONE,
        .colorBlendOp = VK_BLEND_OP_ADD, .srcAlphaBlendFactor = VK_BLEND_FACTOR_ONE,
        .dstAlphaBlendFactor = VK_BLEND_FACTOR_ONE, .alphaBlendOp = VK_BLEND_OP_ADD, .colorWriteMask = 15 };
    VkPipelineColorBlendStateCreateInfo cb = { .sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
        .attachmentCount = 1, .pAttachments = &blend };
    VkGraphicsPipelineCreateInfo pi = { .sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
        .stageCount = 2, .pStages = stages, .pVertexInputState = &input, .pInputAssemblyState = &assembly,
        .pViewportState = &vp, .pRasterizationState = &raster, .pMultisampleState = &ms,
        .pColorBlendState = &cb, .layout = layout, .renderPass = pass };
    VkCommandPoolCreateInfo pci = { .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
        .queueFamilyIndex = family, .flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT };
    VkCommandPool pool; CHECK(vkCreateCommandPool(device, &pci, NULL, &pool));
    VkCommandBufferAllocateInfo cai = { .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        .commandPool = pool, .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY, .commandBufferCount = 1 };
    VkCommandBuffer cmd; CHECK(vkAllocateCommandBuffers(device, &cai, &cmd));
    VkQueue queue; vkGetDeviceQueue(device, family, 0, &queue);
    if (getenv("LIMEN_SHADER_BAD_SAMPLES")) {
        blend.blendEnable = VK_FALSE;
        ms.rasterizationSamples = VK_SAMPLE_COUNT_64_BIT;
        VkPipeline bad = VK_NULL_HANDLE;
        VkResult result = vkCreateGraphicsPipelines(device, VK_NULL_HANDLE, 1, &pi, NULL, &bad);
        printf("SHADER_PROBE_BAD_SAMPLES:result=%d handle=%p\n", result, (void*)bad); fflush(stdout);
        if (result != VK_ERROR_INITIALIZATION_FAILED || bad != VK_NULL_HANDLE) exit(1);
        ms.rasterizationSamples = VK_SAMPLE_COUNT_1_BIT;
    }
    for (unsigned test = 0; test < 3; test++) {
        blend.blendEnable = !getenv("LIMEN_SHADER_INTEGER_NO_BLEND") && test != 2;
        blend.colorWriteMask = test == 1 ? 0 : 15;
        printf("SHADER_PROBE_COLOR_BEGIN:blend=%u mask=%u\n", blend.blendEnable, blend.colorWriteMask); fflush(stdout);
        VkPipeline pipeline; CHECK(vkCreateGraphicsPipelines(device, VK_NULL_HANDLE, 1, &pi, NULL, &pipeline));
        CHECK(vkResetCommandBuffer(cmd, 0));
        VkCommandBufferBeginInfo bi = { .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO }; CHECK(vkBeginCommandBuffer(cmd, &bi));
        VkClearValue clear = { .color = { .uint32 = {9,0,0,0} } };
        VkRenderPassBeginInfo begin = { .sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
            .renderPass = pass, .framebuffer = framebuffer, .renderArea = {{0,0},{4,4}}, .clearValueCount = 1, .pClearValues = &clear };
        vkCmdBeginRenderPass(cmd, &begin, VK_SUBPASS_CONTENTS_INLINE);
        vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline); vkCmdDraw(cmd, 3, 1, 0, 0); vkCmdEndRenderPass(cmd);
        VkBufferImageCopy copy = { .imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT,0,0,1}, .imageExtent = {4,4,1} };
        vkCmdCopyImageToBuffer(cmd, image, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, buffer, 1, &copy);
        VkMemoryBarrier host = { .sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
            .srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT, .dstAccessMask = VK_ACCESS_HOST_READ_BIT };
        vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &host, 0, NULL, 0, NULL);
        CHECK(vkEndCommandBuffer(cmd));
        VkSubmitInfo si = { .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &cmd };
        CHECK(vkQueueSubmit(queue, 1, &si, VK_NULL_HANDLE)); CHECK(vkQueueWaitIdle(queue));
        uint32_t expected = test == 1 ? 9 : 37;
#ifdef LIMEN_COLOR_CONTROL_EXPECTED
        expected = LIMEN_COLOR_CONTROL_EXPECTED(test);
#endif
        for (unsigned i = 0; i < 16; i++) if (pixels[i] != expected) {
            fprintf(stderr, "color case %u pixel %u: got %u expected %u\n", test, i, pixels[i], expected); exit(1);
        }
        printf("SHADER_PROBE_COLOR_OK:case=%u pixels=16 value=%u\n", test, expected);
        vkDestroyPipeline(device, pipeline, NULL);
    }
    vkDestroyCommandPool(device, pool, NULL); vkUnmapMemory(device, bm);
    if (getenv("LIMEN_SHADER_ATTACHMENT_AUDIT")) {
        blend.blendEnable = VK_FALSE;
        VkAttachmentDescription other = attachment;
        VkAttachmentReference ref = reference;
        VkSubpassDescription other_sub = sub;
        other_sub.pColorAttachments = &ref;
        VkRenderPassCreateInfo other_rp = rp;
        other_rp.pAttachments = &other; other_rp.pSubpasses = &other_sub;
        VkPipelineDepthStencilStateCreateInfo ds = { .sType = VK_STRUCTURE_TYPE_PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO };
        pi.pDepthStencilState = &ds;
        for (unsigned test = 0; test < 4; test++) {
            other.format = test == 0 ? VK_FORMAT_BC1_RGBA_UNORM_BLOCK :
                test == 1 ? VK_FORMAT_R32_UINT : test == 2 ? VK_FORMAT_D32_SFLOAT : VK_FORMAT_D32_SFLOAT_S8_UINT;
            if (test >= 2) {
                VkFormatProperties props; vkGetPhysicalDeviceFormatProperties(physical, other.format, &props);
                if (!(props.optimalTilingFeatures & VK_FORMAT_FEATURE_DEPTH_STENCIL_ATTACHMENT_BIT)) {
                    printf("SHADER_PROBE_ATTACHMENT_SKIP:format=%u unsupported\n", other.format); continue;
                }
                other_sub.colorAttachmentCount = 0; other_sub.pColorAttachments = NULL;
                other_sub.pDepthStencilAttachment = &ref;
                other.finalLayout = ref.layout = VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL;
                ref.attachment = 0;
            } else {
                ref.attachment = test == 1 ? VK_ATTACHMENT_UNUSED : 0;
                // A request to blend on an unused attachment must stay legal.
                blend.blendEnable = test == 1;
            }
            VkRenderPass other_pass;
            VkResult pass_result = vkCreateRenderPass(device, &other_rp, NULL, &other_pass);
            if (test == 0 && pass_result == VK_ERROR_FORMAT_NOT_SUPPORTED) {
                printf("SHADER_PROBE_ATTACHMENT:case=0 format=%u renderpass=%d\n", other.format, pass_result);
                continue;
            }
            CHECK(pass_result);
            pi.renderPass = other_pass;
            VkPipeline pipeline = VK_NULL_HANDLE;
            VkResult result = vkCreateGraphicsPipelines(device, VK_NULL_HANDLE, 1, &pi, NULL, &pipeline);
            printf("SHADER_PROBE_ATTACHMENT:case=%u format=%u result=%d\n", test, other.format, result); fflush(stdout);
            if ((test == 0 && (result != VK_ERROR_INITIALIZATION_FAILED || pipeline)) ||
                (test != 0 && result != VK_SUCCESS)) exit(1);
            vkDestroyPipeline(device, pipeline, NULL); vkDestroyRenderPass(device, other_pass, NULL);
        }
    }
    vkDestroyBuffer(device, buffer, NULL); vkFreeMemory(device, bm, NULL);
    vkDestroyFramebuffer(device, framebuffer, NULL); vkDestroyRenderPass(device, pass, NULL);
    vkDestroyImageView(device, view, NULL); vkDestroyImage(device, image, NULL); vkFreeMemory(device, im, NULL);
    vkDestroyPipelineLayout(device, layout, NULL); vkDestroyShaderModule(device, vertex, NULL); vkDestroyShaderModule(device, fragment, NULL);
}
