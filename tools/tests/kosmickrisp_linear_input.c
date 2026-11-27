/* Reuse the existing native Vulkan setup helpers; its GS main isn't invoked. */
#define main geometry_fixture_main
#include "kosmickrisp_geometry_shader.c"
#undef main

#define CHECK(call) do { VkResult r = (call); if (r != VK_SUCCESS) { \
    fprintf(stderr, "%s: %d\n", #call, r); exit(1); } } while (0)

static void image_allocate(VkDevice d, VkPhysicalDevice p, VkImage image,
        VkDeviceMemory *memory, VkDeviceSize *offset) {
    VkMemoryRequirements req;
    vkGetImageMemoryRequirements(d, image, &req);
    *offset = req.alignment; /* Deliberately nonzero, aligned binding offset. */
    uint32_t type = memory_type(p, req.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
    if (type == UINT32_MAX) exit(1);
    VkMemoryAllocateInfo ai = {.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize=req.size+*offset, .memoryTypeIndex=type};
    CHECK(vkAllocateMemory(d, &ai, NULL, memory));
    CHECK(vkBindImageMemory(d, image, *memory, *offset));
}

int main(int argc, char **argv) {
    if (argc < 6 || argc > 8) {
        fprintf(stderr, "usage: %s vert.spv write.frag.spv input.frag.spv rgba|bgra linear|optimal [combined|input-only] [2d|array]\n", argv[0]);
        return 2;
    }
    const uint32_t width=63, height=31;
    VkFormat source_format = !strcmp(argv[4], "bgra") ? VK_FORMAT_B8G8R8A8_UNORM : VK_FORMAT_R8G8B8A8_UNORM;
    bool linear = !strcmp(argv[5], "linear");
    bool input_only = argc >= 7 && !strcmp(argv[6], "input-only");
    VkImageViewType view_type=argc == 8 && !strcmp(argv[7], "array")?VK_IMAGE_VIEW_TYPE_2D_ARRAY:VK_IMAGE_VIEW_TYPE_2D;
    VkInstance instance;
    const char *ext=VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
    bool portability=has_instance_extension(ext);
    VkApplicationInfo app={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO, .apiVersion=VK_API_VERSION_1_2};
    VkInstanceCreateInfo ici={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo=&app,
        .flags=portability?VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR:0,
        .enabledExtensionCount=portability?1:0, .ppEnabledExtensionNames=&ext};
    CHECK(vkCreateInstance(&ici, NULL, &instance));
    uint32_t count=1;
    VkPhysicalDevice physical;
    CHECK(vkEnumeratePhysicalDevices(instance, &count, &physical));
    VkPhysicalDeviceDriverProperties driver={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
    VkPhysicalDeviceProperties2 props={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext=&driver};
    vkGetPhysicalDeviceProperties2(physical, &props);
    if (!strstr(driver.driverName, "KosmicKrisp")) return 1;
    VkFormatProperties fp;
    vkGetPhysicalDeviceFormatProperties(physical, source_format, &fp);
    VkFormatFeatureFlags wanted=VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT|VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BLEND_BIT;
    VkFormatFeatureFlags actual=linear?fp.linearTilingFeatures:fp.optimalTilingFeatures;
    printf("driver=%s format=%d tiling=%s features=%x\n", driver.driverName, source_format, argv[5], actual);
    if ((actual & wanted) != wanted) { fprintf(stderr, "attachment/blend capability absent\n"); return 77; }
    VkImageFormatProperties ifp;
    CHECK(vkGetPhysicalDeviceImageFormatProperties(physical, source_format, VK_IMAGE_TYPE_2D,
        linear?VK_IMAGE_TILING_LINEAR:VK_IMAGE_TILING_OPTIMAL,
        VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT|VK_IMAGE_USAGE_INPUT_ATTACHMENT_BIT, 0, &ifp));
    /* Do not extend the candidate to unsupported linear depth/stencil. */
    VkResult depth=vkGetPhysicalDeviceImageFormatProperties(physical, VK_FORMAT_D32_SFLOAT,
        VK_IMAGE_TYPE_2D, VK_IMAGE_TILING_LINEAR, VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT, 0, &ifp);
    if (depth != VK_ERROR_FORMAT_NOT_SUPPORTED) return 1;
    uint32_t n=0; vkGetPhysicalDeviceQueueFamilyProperties(physical,&n,NULL);
    VkQueueFamilyProperties *families=calloc(n,sizeof(*families));
    vkGetPhysicalDeviceQueueFamilyProperties(physical,&n,families);
    uint32_t family=0; while (family<n && !(families[family].queueFlags&VK_QUEUE_GRAPHICS_BIT)) family++;
    free(families); if (family==n) return 1;
    float priority=1;
    VkDeviceQueueCreateInfo qci={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex=family,.queueCount=1,.pQueuePriorities=&priority};
    VkDeviceCreateInfo dci={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,.queueCreateInfoCount=1,.pQueueCreateInfos=&qci};
    VkDevice d; CHECK(vkCreateDevice(physical,&dci,NULL,&d));
    VkQueue q; vkGetDeviceQueue(d,family,0,&q);
    VkImage images[2]; VkImageView views[2]; VkDeviceMemory memory[2];
    for (uint32_t i=0;i<2;i++) {
        VkImageCreateInfo ci={.sType=VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,.imageType=VK_IMAGE_TYPE_2D,
            .format=i?VK_FORMAT_R8G8B8A8_UNORM:source_format,.extent={width,height,1},
            .mipLevels=1,.arrayLayers=1,.samples=VK_SAMPLE_COUNT_1_BIT,
            .tiling=!i&&linear?VK_IMAGE_TILING_LINEAR:VK_IMAGE_TILING_OPTIMAL,
            .usage=VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT|VK_IMAGE_USAGE_TRANSFER_SRC_BIT|(i?0:VK_IMAGE_USAGE_INPUT_ATTACHMENT_BIT)};
        CHECK(vkCreateImage(d,&ci,NULL,&images[i]));
        VkDeviceSize offset; image_allocate(d,physical,images[i],&memory[i],&offset);
        VkImageViewCreateInfo vi={.sType=VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,.image=images[i],
            .viewType=view_type,.format=ci.format,
            .subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1}};
        CHECK(vkCreateImageView(d,&vi,NULL,&views[i]));
    }
    VkAttachmentDescription attachments[2]={0};
    for (uint32_t i=0;i<2;i++) attachments[i]=(VkAttachmentDescription){
        .format=i?VK_FORMAT_R8G8B8A8_UNORM:source_format,.samples=VK_SAMPLE_COUNT_1_BIT,
        .loadOp=VK_ATTACHMENT_LOAD_OP_CLEAR,.storeOp=VK_ATTACHMENT_STORE_OP_STORE,
        .stencilLoadOp=VK_ATTACHMENT_LOAD_OP_DONT_CARE,.stencilStoreOp=VK_ATTACHMENT_STORE_OP_DONT_CARE,
        .initialLayout=VK_IMAGE_LAYOUT_UNDEFINED,
        .finalLayout=VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL};
    VkAttachmentReference colors[2]={{0,VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL},{1,VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL}};
    VkAttachmentReference input={0,VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
    VkSubpassDescription subpasses[2]={
        {.pipelineBindPoint=VK_PIPELINE_BIND_POINT_GRAPHICS,.colorAttachmentCount=1,.pColorAttachments=&colors[0]},
        {.pipelineBindPoint=VK_PIPELINE_BIND_POINT_GRAPHICS,.colorAttachmentCount=1,.pColorAttachments=&colors[1],
         .inputAttachmentCount=1,.pInputAttachments=&input}};
    VkSubpassDependency deps[2]={
        {.srcSubpass=0,.dstSubpass=1,.srcStageMask=VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
         .dstStageMask=VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT,.srcAccessMask=VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
         .dstAccessMask=VK_ACCESS_INPUT_ATTACHMENT_READ_BIT,.dependencyFlags=VK_DEPENDENCY_BY_REGION_BIT},
        {.srcSubpass=1,.dstSubpass=VK_SUBPASS_EXTERNAL,.srcStageMask=VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT|VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT,
         .dstStageMask=VK_PIPELINE_STAGE_TRANSFER_BIT,.srcAccessMask=VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT|VK_ACCESS_INPUT_ATTACHMENT_READ_BIT,
         .dstAccessMask=VK_ACCESS_TRANSFER_READ_BIT}};
    VkRenderPassCreateInfo rpci={.sType=VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,.attachmentCount=2,.pAttachments=attachments,
        .subpassCount=2,.pSubpasses=subpasses,.dependencyCount=2,.pDependencies=deps};
    VkRenderPass rp; CHECK(vkCreateRenderPass(d,&rpci,NULL,&rp));
    VkFramebufferCreateInfo fbci={.sType=VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,.renderPass=rp,
        .attachmentCount=2,.pAttachments=views,.width=width,.height=height,.layers=1};
    VkFramebuffer fb; CHECK(vkCreateFramebuffer(d,&fbci,NULL,&fb));
    VkDescriptorSetLayoutBinding binding={.binding=0,.descriptorType=VK_DESCRIPTOR_TYPE_INPUT_ATTACHMENT,
        .descriptorCount=1,.stageFlags=VK_SHADER_STAGE_FRAGMENT_BIT};
    VkDescriptorSetLayoutCreateInfo slci={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,.bindingCount=1,.pBindings=&binding};
    VkDescriptorSetLayout sl; CHECK(vkCreateDescriptorSetLayout(d,&slci,NULL,&sl));
    VkDescriptorPoolSize size={VK_DESCRIPTOR_TYPE_INPUT_ATTACHMENT,1};
    VkDescriptorPoolCreateInfo dpci={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,.maxSets=1,.poolSizeCount=1,.pPoolSizes=&size};
    VkDescriptorPool dp; CHECK(vkCreateDescriptorPool(d,&dpci,NULL,&dp));
    VkDescriptorSetAllocateInfo sai={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,.descriptorPool=dp,.descriptorSetCount=1,.pSetLayouts=&sl};
    VkDescriptorSet set; CHECK(vkAllocateDescriptorSets(d,&sai,&set));
    VkImageView input_view=VK_NULL_HANDLE;
    if (input_only) {
        VkImageViewUsageCreateInfo usage={.sType=VK_STRUCTURE_TYPE_IMAGE_VIEW_USAGE_CREATE_INFO,.usage=VK_IMAGE_USAGE_INPUT_ATTACHMENT_BIT};
        VkImageViewCreateInfo vi={.sType=VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,.pNext=&usage,.image=images[0],
            .viewType=view_type,.format=source_format,
            .subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1}};
        CHECK(vkCreateImageView(d,&vi,NULL,&input_view));
    }
    VkDescriptorImageInfo ii={.imageView=input_only?input_view:views[0],.imageLayout=VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
    VkWriteDescriptorSet write={.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=set,.descriptorCount=1,
        .descriptorType=VK_DESCRIPTOR_TYPE_INPUT_ATTACHMENT,.pImageInfo=&ii};
    vkUpdateDescriptorSets(d,1,&write,0,NULL);
    VkPipelineLayoutCreateInfo plci={.sType=VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,.setLayoutCount=1,.pSetLayouts=&sl};
    VkPipelineLayout pl; CHECK(vkCreatePipelineLayout(d,&plci,NULL,&pl));
    VkShaderModule shaders[3]={load_shader(d,argv[1]),load_shader(d,argv[2]),load_shader(d,argv[3])};
    VkPipeline pipelines[2];
    VkPipelineVertexInputStateCreateInfo vis={.sType=VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};
    VkPipelineInputAssemblyStateCreateInfo ia={.sType=VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,.topology=VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST};
    VkViewport viewport={0,0,width,height,0,1}; VkRect2D rect={{0,0},{width,height}};
    VkPipelineViewportStateCreateInfo vp={.sType=VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,.viewportCount=1,.pViewports=&viewport,.scissorCount=1,.pScissors=&rect};
    VkPipelineRasterizationStateCreateInfo rs={.sType=VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,.polygonMode=VK_POLYGON_MODE_FILL,.lineWidth=1};
    VkPipelineMultisampleStateCreateInfo ms={.sType=VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,.rasterizationSamples=VK_SAMPLE_COUNT_1_BIT};
    VkPipelineColorBlendAttachmentState blend={.colorWriteMask=15,.blendEnable=VK_TRUE,
        .srcColorBlendFactor=VK_BLEND_FACTOR_SRC_ALPHA,.dstColorBlendFactor=VK_BLEND_FACTOR_ONE_MINUS_SRC_ALPHA,
        .colorBlendOp=VK_BLEND_OP_ADD,.srcAlphaBlendFactor=VK_BLEND_FACTOR_ONE,.dstAlphaBlendFactor=VK_BLEND_FACTOR_ZERO,.alphaBlendOp=VK_BLEND_OP_ADD};
    VkPipelineColorBlendStateCreateInfo bs={.sType=VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,.attachmentCount=1,.pAttachments=&blend};
    for (uint32_t i=0;i<2;i++) {
        blend.blendEnable=i==0;
        VkPipelineShaderStageCreateInfo stages[2]={
            {.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,.stage=VK_SHADER_STAGE_VERTEX_BIT,.module=shaders[0],.pName="main"},
            {.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,.stage=VK_SHADER_STAGE_FRAGMENT_BIT,.module=shaders[i+1],.pName="main"}};
        VkGraphicsPipelineCreateInfo ci={.sType=VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,.stageCount=2,.pStages=stages,
            .pVertexInputState=&vis,.pInputAssemblyState=&ia,.pViewportState=&vp,.pRasterizationState=&rs,
            .pMultisampleState=&ms,.pColorBlendState=&bs,.layout=pl,.renderPass=rp,.subpass=i};
        CHECK(vkCreateGraphicsPipelines(d,VK_NULL_HANDLE,1,&ci,NULL,&pipelines[i]));
    }
    VkBufferCreateInfo bci={.sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,.size=width*height*8,.usage=VK_BUFFER_USAGE_TRANSFER_DST_BIT};
    VkBuffer buffer; CHECK(vkCreateBuffer(d,&bci,NULL,&buffer));
    VkMemoryRequirements req; vkGetBufferMemoryRequirements(d,buffer,&req);
    VkMemoryAllocateInfo mai={.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,.allocationSize=req.size,
        .memoryTypeIndex=memory_type(physical,req.memoryTypeBits,VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT)};
    VkDeviceMemory bm; CHECK(vkAllocateMemory(d,&mai,NULL,&bm)); CHECK(vkBindBufferMemory(d,buffer,bm,0));
    VkCommandPoolCreateInfo cpci={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,.queueFamilyIndex=family};
    VkCommandPool pool; CHECK(vkCreateCommandPool(d,&cpci,NULL,&pool));
    VkCommandBufferAllocateInfo cai={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,.commandPool=pool,
        .level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,.commandBufferCount=1};
    VkCommandBuffer cmd; CHECK(vkAllocateCommandBuffers(d,&cai,&cmd));
    VkCommandBufferBeginInfo begin={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO}; CHECK(vkBeginCommandBuffer(cmd,&begin));
    VkClearValue clears[2]={0};
    VkRenderPassBeginInfo rbi={.sType=VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,.renderPass=rp,.framebuffer=fb,
        .renderArea=rect,.clearValueCount=2,.pClearValues=clears};
    vkCmdBeginRenderPass(cmd,&rbi,VK_SUBPASS_CONTENTS_INLINE);
    vkCmdBindPipeline(cmd,VK_PIPELINE_BIND_POINT_GRAPHICS,pipelines[0]); vkCmdDraw(cmd,3,1,0,0);
    vkCmdNextSubpass(cmd,VK_SUBPASS_CONTENTS_INLINE);
    vkCmdBindPipeline(cmd,VK_PIPELINE_BIND_POINT_GRAPHICS,pipelines[1]);
    vkCmdBindDescriptorSets(cmd,VK_PIPELINE_BIND_POINT_GRAPHICS,pl,0,1,&set,0,NULL); vkCmdDraw(cmd,3,1,0,0);
    vkCmdEndRenderPass(cmd);
    VkBufferImageCopy copy={.imageSubresource={VK_IMAGE_ASPECT_COLOR_BIT,0,0,1},.imageExtent={width,height,1}};
    vkCmdCopyImageToBuffer(cmd,images[1],VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,buffer,1,&copy);
    copy.bufferOffset=width*height*4;
    vkCmdCopyImageToBuffer(cmd,images[0],VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,buffer,1,&copy);
    VkMemoryBarrier barrier={.sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,.srcAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT,.dstAccessMask=VK_ACCESS_HOST_READ_BIT};
    vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_PIPELINE_STAGE_HOST_BIT,0,1,&barrier,0,NULL,0,NULL);
    CHECK(vkEndCommandBuffer(cmd));
    VkSubmitInfo submit={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,.commandBufferCount=1,.pCommandBuffers=&cmd};
    CHECK(vkQueueSubmit(q,1,&submit,VK_NULL_HANDLE)); CHECK(vkQueueWaitIdle(q));
    unsigned char *pixels; CHECK(vkMapMemory(d,bm,0,VK_WHOLE_SIZE,0,(void**)&pixels));
    VkMappedMemoryRange range={.sType=VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE,.memory=bm,.size=VK_WHOLE_SIZE};
    CHECK(vkInvalidateMappedMemoryRanges(d,1,&range));
    printf("source first pixel=%u,%u,%u,%u output=%u,%u,%u,%u\n",
        pixels[width*height*4],pixels[width*height*4+1],pixels[width*height*4+2],pixels[width*height*4+3],
        pixels[0],pixels[1],pixels[2],pixels[3]);
    for (uint32_t y=0;y<height;y++) for (uint32_t x=0;x<width;x++) {
        int expected[4]={(int)((x+0.5)*127.5/width+0.5),(int)((y+0.5)*127.5/height+0.5),32,128};
        for (uint32_t c=0;c<4;c++) if (abs((int)pixels[(y*width+x)*4+c]-expected[c])>2) {
            fprintf(stderr,"pixel (%u,%u) channel %u: %u != %d\n",x,y,c,pixels[(y*width+x)*4+c],expected[c]); return 1;
        }
        for (uint32_t c=0;c<4;c++) {
            uint32_t source_channel=source_format==VK_FORMAT_B8G8R8A8_UNORM && (c==0 || c==2)?2-c:c;
            unsigned char value=pixels[width*height*4+(y*width+x)*4+source_channel];
            if (abs((int)value-expected[c])>2) {
                fprintf(stderr,"source pixel (%u,%u) channel %u: %u != %d\n",x,y,c,value,expected[c]); return 1;
            }
        }
    }
    vkUnmapMemory(d,bm);
    vkDestroyCommandPool(d,pool,NULL); vkDestroyBuffer(d,buffer,NULL); vkFreeMemory(d,bm,NULL);
    for (uint32_t i=0;i<2;i++) vkDestroyPipeline(d,pipelines[i],NULL);
    for (uint32_t i=0;i<3;i++) vkDestroyShaderModule(d,shaders[i],NULL);
    vkDestroyPipelineLayout(d,pl,NULL); vkDestroyDescriptorPool(d,dp,NULL); vkDestroyDescriptorSetLayout(d,sl,NULL);
    vkDestroyFramebuffer(d,fb,NULL); vkDestroyRenderPass(d,rp,NULL);
    if (input_view) vkDestroyImageView(d,input_view,NULL);
    for (uint32_t i=0;i<2;i++) {vkDestroyImageView(d,views[i],NULL);vkDestroyImage(d,images[i],NULL);vkFreeMemory(d,memory[i],NULL);}
    vkDestroyDevice(d,NULL); vkDestroyInstance(instance,NULL);
    puts("PASS: blended source -> input attachment -> checked gradient, nonzero memory offsets");
    return 0;
}
