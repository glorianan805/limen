/* Offscreen Vulkan probe; works unchanged on native drivers, Venus and lavapipe.
 * Reuse the geometry fixture's loader/extension/memory helpers, not its GS test.
 * Usage: angled-plane vert.spv frag.spv EXPECTED_DRIVER_SUBSTRING OUTPUT_DIR
 */
#define main geometry_fixture_main
#include "kosmickrisp_geometry_shader.c"
#undef main

#define CHECK(call) do { VkResult r = (call); if (r != VK_SUCCESS) { \
    fprintf(stderr, "%s: %d\n", #call, r); exit(1); } } while (0)
enum { W = 512, H = 384, TEX = 256, MIPS = 9, BYTES = W * H * 4 };

static VkDeviceMemory allocate(VkDevice d, VkPhysicalDevice p,
                              VkMemoryRequirements req, VkMemoryPropertyFlags flags) {
    uint32_t type = memory_type(p, req.memoryTypeBits, flags);
    if (type == UINT32_MAX) { fprintf(stderr, "memory type unavailable\n"); exit(1); }
    VkMemoryAllocateInfo ai = {.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize=req.size, .memoryTypeIndex=type};
    VkDeviceMemory mem;
    CHECK(vkAllocateMemory(d, &ai, NULL, &mem));
    return mem;
}

static VkBuffer buffer(VkDevice d, VkPhysicalDevice p, VkDeviceSize size,
                       VkBufferUsageFlags usage, VkDeviceMemory *mem) {
    VkBufferCreateInfo ci = {.sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
        .size=size, .usage=usage, .sharingMode=VK_SHARING_MODE_EXCLUSIVE};
    VkBuffer b; CHECK(vkCreateBuffer(d, &ci, NULL, &b));
    VkMemoryRequirements req; vkGetBufferMemoryRequirements(d, b, &req);
    *mem = allocate(d, p, req, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT);
    CHECK(vkBindBufferMemory(d, b, *mem, 0));
    return b;
}

static VkImage image(VkDevice d, VkPhysicalDevice p, uint32_t w, uint32_t h,
                     uint32_t levels, VkImageUsageFlags usage, VkDeviceMemory *mem) {
    VkImageCreateInfo ci = {.sType=VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
        .imageType=VK_IMAGE_TYPE_2D, .format=VK_FORMAT_R8G8B8A8_UNORM,
        .extent={w,h,1}, .mipLevels=levels, .arrayLayers=1,
        .samples=VK_SAMPLE_COUNT_1_BIT, .tiling=VK_IMAGE_TILING_OPTIMAL,
        .usage=usage, .sharingMode=VK_SHARING_MODE_EXCLUSIVE};
    VkImage im; CHECK(vkCreateImage(d, &ci, NULL, &im));
    VkMemoryRequirements req; vkGetImageMemoryRequirements(d, im, &req);
    *mem = allocate(d, p, req, 0);
    CHECK(vkBindImageMemory(d, im, *mem, 0));
    return im;
}

static VkImageView image_view(VkDevice d, VkImage im, uint32_t levels) {
    VkImageViewCreateInfo ci = {.sType=VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
        .image=im, .viewType=VK_IMAGE_VIEW_TYPE_2D, .format=VK_FORMAT_R8G8B8A8_UNORM,
        .subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,levels,0,1}};
    VkImageView v; CHECK(vkCreateImageView(d, &ci, NULL, &v)); return v;
}

int main(int argc, char **argv) {
    if (argc != 5 || !argv[3][0]) return 2;
    VkInstance inst;
    const char *ext = VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
    bool portability = has_instance_extension(ext);
    VkApplicationInfo app = {.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .pApplicationName="limen-angled-plane", .apiVersion=VK_API_VERSION_1_2};
    VkInstanceCreateInfo ici = {.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        .pApplicationInfo=&app, .flags=portability?VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR:0,
        .enabledExtensionCount=portability?1:0, .ppEnabledExtensionNames=&ext};
    CHECK(vkCreateInstance(&ici,NULL,&inst));
    uint32_t count=0; CHECK(vkEnumeratePhysicalDevices(inst,&count,NULL));
    if (count != 1) { fprintf(stderr,"expected exactly one Vulkan device, got %u\n",count); return 1; }
    VkPhysicalDevice p; CHECK(vkEnumeratePhysicalDevices(inst,&count,&p));
    VkPhysicalDeviceDriverProperties driver = {.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
    VkPhysicalDeviceProperties2 props = {.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,.pNext=&driver};
    vkGetPhysicalDeviceProperties2(p,&props);
    printf("driverID=%u driverName=%s driverInfo=%s device=%s\n",driver.driverID,
        driver.driverName,driver.driverInfo,props.properties.deviceName);
    if (!strstr(driver.driverName,argv[3])) { fprintf(stderr,"wrong driver\n"); return 1; }
    VkFormatProperties fp; vkGetPhysicalDeviceFormatProperties(p,VK_FORMAT_R8G8B8A8_UNORM,&fp);
    VkFormatFeatureFlags needed=VK_FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_LINEAR_BIT |
        VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT | VK_FORMAT_FEATURE_TRANSFER_SRC_BIT |
        VK_FORMAT_FEATURE_TRANSFER_DST_BIT | VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT;
    if ((fp.optimalTilingFeatures & needed) != needed) return 77;
    uint32_t n=0; vkGetPhysicalDeviceQueueFamilyProperties(p,&n,NULL);
    VkQueueFamilyProperties *families=calloc(n,sizeof(*families));
    vkGetPhysicalDeviceQueueFamilyProperties(p,&n,families);
    uint32_t family=0; while(family<n && !(families[family].queueFlags&VK_QUEUE_GRAPHICS_BIT)) family++;
    free(families); if(family==n) return 77;
    float priority=1;
    VkDeviceQueueCreateInfo qci={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex=family,.queueCount=1,.pQueuePriorities=&priority};
    /* MoltenVK requires its portability subset to be enabled when advertised. */
    uint32_t ne=0; CHECK(vkEnumerateDeviceExtensionProperties(p,NULL,&ne,NULL));
    VkExtensionProperties *extensions=calloc(ne,sizeof(*extensions));
    CHECK(vkEnumerateDeviceExtensionProperties(p,NULL,&ne,extensions));
    bool subset=false;
    for(uint32_t i=0;i<ne;i++) if(!strcmp(extensions[i].extensionName,"VK_KHR_portability_subset")) subset=true;
    free(extensions); const char *devext="VK_KHR_portability_subset";
    VkDeviceCreateInfo dci={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,.queueCreateInfoCount=1,
        .pQueueCreateInfos=&qci,.enabledExtensionCount=subset?1:0,.ppEnabledExtensionNames=&devext};
    VkDevice d; CHECK(vkCreateDevice(p,&dci,NULL,&d));
    VkQueue q; vkGetDeviceQueue(d,family,0,&q);
    VkCommandPoolCreateInfo pci={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
        .flags=VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,.queueFamilyIndex=family};
    VkCommandPool pool; CHECK(vkCreateCommandPool(d,&pci,NULL,&pool));
    VkCommandBufferAllocateInfo cai={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        .commandPool=pool,.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,.commandBufferCount=1};
    VkCommandBuffer cmd; CHECK(vkAllocateCommandBuffers(d,&cai,&cmd));
    VkDeviceMemory target_mem, tex_mem, upload_mem, rb_mem;
    VkImage target=image(d,p,W,H,1,VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT|VK_IMAGE_USAGE_TRANSFER_SRC_BIT,&target_mem);
    VkImage tex=image(d,p,TEX,TEX,MIPS,VK_IMAGE_USAGE_SAMPLED_BIT|VK_IMAGE_USAGE_TRANSFER_DST_BIT,&tex_mem);
    VkImageView target_view=image_view(d,target,1), tex_view=image_view(d,tex,MIPS);
    VkBufferImageCopy copies[MIPS]; size_t upload_bytes=0;
    for(uint32_t mip=0;mip<MIPS;mip++) {
        uint32_t s=TEX>>mip;
        copies[mip]=(VkBufferImageCopy){.bufferOffset=upload_bytes,
            .imageSubresource={VK_IMAGE_ASPECT_COLOR_BIT,mip,0,1},.imageExtent={s,s,1}};
        upload_bytes+=s*s*4;
    }
    VkBuffer upload=buffer(d,p,upload_bytes,VK_BUFFER_USAGE_TRANSFER_SRC_BIT,&upload_mem);
    VkBuffer rb=buffer(d,p,BYTES,VK_BUFFER_USAGE_TRANSFER_DST_BIT,&rb_mem);
    uint8_t *mapped; CHECK(vkMapMemory(d,upload_mem,0,VK_WHOLE_SIZE,0,(void**)&mapped));
    for(uint32_t mip=0;mip<MIPS;mip++) {
        uint32_t s=TEX>>mip;
        for(uint32_t y=0;y<s;y++) for(uint32_t x=0;x<s;x++) {
            uint8_t *v=mapped+copies[mip].bufferOffset+(y*s+x)*4;
            /* Distinct mip colors plus a checker expose LOD transitions. */
            uint8_t check=((x/8)^(y/8))&1 ? 220 : 60;
            v[0]=(mip%3==0)?check:25; v[1]=(mip%3==1)?check:25;
            v[2]=(mip%3==2)?check:25; v[3]=255;
        }
    }
    VkMappedMemoryRange range={.sType=VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE,
        .memory=upload_mem,.size=VK_WHOLE_SIZE};
    CHECK(vkFlushMappedMemoryRanges(d,1,&range)); vkUnmapMemory(d,upload_mem);
    VkCommandBufferBeginInfo begin={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    CHECK(vkBeginCommandBuffer(cmd,&begin));
    VkImageMemoryBarrier ib={.sType=VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
        .dstAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT,.oldLayout=VK_IMAGE_LAYOUT_UNDEFINED,
        .newLayout=VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,.srcQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED,
        .dstQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED,.image=tex,
        .subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,MIPS,0,1}};
    vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,VK_PIPELINE_STAGE_TRANSFER_BIT,0,0,NULL,0,NULL,1,&ib);
    vkCmdCopyBufferToImage(cmd,upload,tex,VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,MIPS,copies);
    ib.srcAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT; ib.dstAccessMask=VK_ACCESS_SHADER_READ_BIT;
    ib.oldLayout=ib.newLayout; ib.newLayout=VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL;
    vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT,0,0,NULL,0,NULL,1,&ib);
    CHECK(vkEndCommandBuffer(cmd));
    VkSubmitInfo submit={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,.commandBufferCount=1,.pCommandBuffers=&cmd};
    CHECK(vkQueueSubmit(q,1,&submit,VK_NULL_HANDLE)); CHECK(vkQueueWaitIdle(q));
    VkSamplerCreateInfo sci={.sType=VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
        .magFilter=VK_FILTER_LINEAR,.minFilter=VK_FILTER_LINEAR,.mipmapMode=VK_SAMPLER_MIPMAP_MODE_LINEAR,
        .addressModeU=VK_SAMPLER_ADDRESS_MODE_REPEAT,.addressModeV=VK_SAMPLER_ADDRESS_MODE_REPEAT,
        .addressModeW=VK_SAMPLER_ADDRESS_MODE_REPEAT,.maxLod=MIPS-1};
    VkSampler sampler; CHECK(vkCreateSampler(d,&sci,NULL,&sampler));
    VkDescriptorSetLayoutBinding binding={.binding=0,.descriptorType=VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
        .descriptorCount=1,.stageFlags=VK_SHADER_STAGE_FRAGMENT_BIT};
    VkDescriptorSetLayoutCreateInfo dsci={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
        .bindingCount=1,.pBindings=&binding};
    VkDescriptorSetLayout dsl; CHECK(vkCreateDescriptorSetLayout(d,&dsci,NULL,&dsl));
    VkDescriptorPoolSize size={VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,1};
    VkDescriptorPoolCreateInfo dpci={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
        .maxSets=1,.poolSizeCount=1,.pPoolSizes=&size};
    VkDescriptorPool dp; CHECK(vkCreateDescriptorPool(d,&dpci,NULL,&dp));
    VkDescriptorSetAllocateInfo dai={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
        .descriptorPool=dp,.descriptorSetCount=1,.pSetLayouts=&dsl};
    VkDescriptorSet ds; CHECK(vkAllocateDescriptorSets(d,&dai,&ds));
    VkDescriptorImageInfo di={sampler,tex_view,VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
    VkWriteDescriptorSet write={.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=ds,
        .dstBinding=0,.descriptorCount=1,.descriptorType=VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,.pImageInfo=&di};
    vkUpdateDescriptorSets(d,1,&write,0,NULL);
    VkAttachmentDescription att={.format=VK_FORMAT_R8G8B8A8_UNORM,.samples=VK_SAMPLE_COUNT_1_BIT,
        .loadOp=VK_ATTACHMENT_LOAD_OP_CLEAR,.storeOp=VK_ATTACHMENT_STORE_OP_STORE,
        .stencilLoadOp=VK_ATTACHMENT_LOAD_OP_DONT_CARE,.stencilStoreOp=VK_ATTACHMENT_STORE_OP_DONT_CARE,
        .initialLayout=VK_IMAGE_LAYOUT_UNDEFINED,.finalLayout=VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL};
    VkAttachmentReference ref={0,VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};
    VkSubpassDescription sub={.pipelineBindPoint=VK_PIPELINE_BIND_POINT_GRAPHICS,.colorAttachmentCount=1,.pColorAttachments=&ref};
    VkSubpassDependency dep={.srcSubpass=0,.dstSubpass=VK_SUBPASS_EXTERNAL,
        .srcStageMask=VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,.dstStageMask=VK_PIPELINE_STAGE_TRANSFER_BIT,
        .srcAccessMask=VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,.dstAccessMask=VK_ACCESS_TRANSFER_READ_BIT};
    VkRenderPassCreateInfo rpci={.sType=VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,.attachmentCount=1,
        .pAttachments=&att,.subpassCount=1,.pSubpasses=&sub,.dependencyCount=1,.pDependencies=&dep};
    VkRenderPass rp; CHECK(vkCreateRenderPass(d,&rpci,NULL,&rp));
    VkFramebufferCreateInfo fbci={.sType=VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
        .renderPass=rp,.attachmentCount=1,.pAttachments=&target_view,.width=W,.height=H,.layers=1};
    VkFramebuffer fb; CHECK(vkCreateFramebuffer(d,&fbci,NULL,&fb));
    VkPushConstantRange pc={VK_SHADER_STAGE_VERTEX_BIT|VK_SHADER_STAGE_FRAGMENT_BIT,0,8};
    VkPipelineLayoutCreateInfo plci={.sType=VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        .setLayoutCount=1,.pSetLayouts=&dsl,.pushConstantRangeCount=1,.pPushConstantRanges=&pc};
    VkPipelineLayout layout; CHECK(vkCreatePipelineLayout(d,&plci,NULL,&layout));
    VkShaderModule vs=load_shader(d,argv[1]),fs=load_shader(d,argv[2]);
    if(!vs||!fs) return 1;
    VkPipelineShaderStageCreateInfo stages[2]={
        {.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,.stage=VK_SHADER_STAGE_VERTEX_BIT,.module=vs,.pName="main"},
        {.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,.stage=VK_SHADER_STAGE_FRAGMENT_BIT,.module=fs,.pName="main"}};
    VkPipelineVertexInputStateCreateInfo vi={.sType=VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};
    VkPipelineInputAssemblyStateCreateInfo ia={.sType=VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,.topology=VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST};
    VkViewport vp={0,0,W,H,0,1}; VkRect2D sc={{0,0},{W,H}};
    VkPipelineViewportStateCreateInfo vps={.sType=VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
        .viewportCount=1,.pViewports=&vp,.scissorCount=1,.pScissors=&sc};
    VkPipelineRasterizationStateCreateInfo rs={.sType=VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
        .polygonMode=VK_POLYGON_MODE_FILL,.cullMode=VK_CULL_MODE_NONE,.frontFace=VK_FRONT_FACE_COUNTER_CLOCKWISE,.lineWidth=1};
    VkPipelineMultisampleStateCreateInfo ms={.sType=VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,.rasterizationSamples=VK_SAMPLE_COUNT_1_BIT};
    VkPipelineColorBlendAttachmentState ba={.colorWriteMask=15};
    VkPipelineColorBlendStateCreateInfo bs={.sType=VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,.attachmentCount=1,.pAttachments=&ba};
    VkGraphicsPipelineCreateInfo gp={.sType=VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
        .stageCount=2,.pStages=stages,.pVertexInputState=&vi,.pInputAssemblyState=&ia,
        .pViewportState=&vps,.pRasterizationState=&rs,.pMultisampleState=&ms,.pColorBlendState=&bs,.layout=layout,.renderPass=rp};
    VkPipeline pipeline; CHECK(vkCreateGraphicsPipelines(d,VK_NULL_HANDLE,1,&gp,NULL,&pipeline));
    const float angles[]={45,65,75,82};
    for(uint32_t a=0;a<4;a++) for(int mode=0;mode<5;mode++) {
        CHECK(vkResetCommandPool(d,pool,0)); CHECK(vkBeginCommandBuffer(cmd,&begin));
        VkClearValue clear={.color={.float32={0,0,0,0}}};
        VkRenderPassBeginInfo rbi={.sType=VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
            .renderPass=rp,.framebuffer=fb,.renderArea={{0,0},{W,H}},.clearValueCount=1,.pClearValues=&clear};
        vkCmdBeginRenderPass(cmd,&rbi,VK_SUBPASS_CONTENTS_INLINE);
        vkCmdBindPipeline(cmd,VK_PIPELINE_BIND_POINT_GRAPHICS,pipeline);
        vkCmdBindDescriptorSets(cmd,VK_PIPELINE_BIND_POINT_GRAPHICS,layout,0,1,&ds,0,NULL);
        struct { float angle; int mode; } test={angles[a],mode};
        vkCmdPushConstants(cmd,layout,pc.stageFlags,0,sizeof(test),&test);
        vkCmdDraw(cmd,6,1,0,0); vkCmdEndRenderPass(cmd);
        VkBufferImageCopy copy={.imageSubresource={VK_IMAGE_ASPECT_COLOR_BIT,0,0,1},.imageExtent={W,H,1}};
        vkCmdCopyImageToBuffer(cmd,target,VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,rb,1,&copy);
        VkMemoryBarrier mb={.sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,.srcAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT,.dstAccessMask=VK_ACCESS_HOST_READ_BIT};
        vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_PIPELINE_STAGE_HOST_BIT,0,1,&mb,0,NULL,0,NULL);
        CHECK(vkEndCommandBuffer(cmd)); CHECK(vkQueueSubmit(q,1,&submit,VK_NULL_HANDLE)); CHECK(vkQueueWaitIdle(q));
        CHECK(vkMapMemory(d,rb_mem,0,VK_WHOLE_SIZE,0,(void**)&mapped));
        range.memory=rb_mem; CHECK(vkInvalidateMappedMemoryRanges(d,1,&range));
        char path[4096]; int len=snprintf(path,sizeof(path),"%s/angle-%.0f-mode-%d.rgba",argv[4],angles[a],mode);
        if(len<0 || (size_t)len>=sizeof(path)) return 1;
        FILE *f=fopen(path,"wb"); if(!f) return 1;
        bool written=fwrite(mapped,1,BYTES,f)==BYTES;
        if(fclose(f) || !written) return 1;
        vkUnmapMemory(d,rb_mem); printf("angle=%.0f mode=%d bytes=%d\n",angles[a],mode,BYTES);
    }
    CHECK(vkDeviceWaitIdle(d));
    vkDestroyPipeline(d,pipeline,NULL); vkDestroyPipelineLayout(d,layout,NULL);
    vkDestroyShaderModule(d,vs,NULL); vkDestroyShaderModule(d,fs,NULL);
    vkDestroyFramebuffer(d,fb,NULL); vkDestroyRenderPass(d,rp,NULL);
    vkDestroyDescriptorPool(d,dp,NULL); vkDestroyDescriptorSetLayout(d,dsl,NULL); vkDestroySampler(d,sampler,NULL);
    vkDestroyImageView(d,target_view,NULL); vkDestroyImageView(d,tex_view,NULL);
    vkDestroyImage(d,target,NULL); vkDestroyImage(d,tex,NULL);
    vkDestroyBuffer(d,upload,NULL); vkDestroyBuffer(d,rb,NULL);
    vkFreeMemory(d,target_mem,NULL); vkFreeMemory(d,tex_mem,NULL);
    vkFreeMemory(d,upload_mem,NULL); vkFreeMemory(d,rb_mem,NULL);
    vkDestroyCommandPool(d,pool,NULL); vkDestroyDevice(d,NULL); vkDestroyInstance(inst,NULL);
    puts("ANGLED_PLANE_READBACK_COMPLETE"); return 0;
}
