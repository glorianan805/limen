/* SPDX-License-Identifier: MIT
 * Portable offscreen draw-cost ladder. Assisted-by: LLM.
 * Record time, calling-thread CPU time and drained throughput are distinct.
 * Readback is outside timing and checks the final rendered center pixel.
 */
#define main unused_geometry_main
#include "kosmickrisp_geometry_shader.c"
#undef main
#include <time.h>
#include <errno.h>
#define CHECK(x) do { VkResult r=(x); if(r!=VK_SUCCESS) { fprintf(stderr,"%s: %d\n",#x,r); exit(1); } } while(0)
static uint64_t ns(clockid_t clock) {
    struct timespec t; if(clock_gettime(clock,&t)) abort();
    return (uint64_t)t.tv_sec*1000000000+t.tv_nsec;
}
static unsigned number(const char *s, unsigned max) {
    char *end; errno=0; unsigned long n=strtoul(s,&end,10);
    if(errno || *end || !*s || n<1 || n>max) exit(2);
    return (unsigned)n;
}
static void make_buffer(VkPhysicalDevice p,VkDevice d,VkDeviceSize size,
                        VkBufferUsageFlags usage,VkBuffer *b,VkDeviceMemory *m,void **map) {
    VkBufferCreateInfo ci={.sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,.size=size,.usage=usage};
    CHECK(vkCreateBuffer(d,&ci,NULL,b)); VkMemoryRequirements req; vkGetBufferMemoryRequirements(d,*b,&req);
    uint32_t type=memory_type(p,req.memoryTypeBits,VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT|VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
    if(type==UINT32_MAX) exit(77);
    VkMemoryAllocateInfo ai={.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,.allocationSize=req.size,.memoryTypeIndex=type};
    CHECK(vkAllocateMemory(d,&ai,NULL,m)); CHECK(vkBindBufferMemory(d,*b,*m,0)); CHECK(vkMapMemory(d,*m,0,VK_WHOLE_SIZE,0,map));
}
int main(int argc,char **argv) {
    if(argc!=8) { fprintf(stderr,"usage: %s vert.spv frag.spv same|push|descriptor|vertex|pipeline|dynamic|indexed draws frames command_buffers pipeline_period\n",argv[0]); return 2; }
    const char *variant=argv[3];
    const char *names[]={"same","push","descriptor","vertex","pipeline","dynamic","indexed"};
    unsigned v=0; while(v<7 && strcmp(variant,names[v])) v++; if(v==7) return 2;
    unsigned draws=number(argv[4],100000),frames=number(argv[5],10000),cbs=number(argv[6],256),period=number(argv[7],100000);
    if(cbs>draws) return 2;
    VkApplicationInfo app={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,.apiVersion=VK_API_VERSION_1_1,.pApplicationName="limen-draw-cost"};
    const char *portability=VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
    bool portable=has_instance_extension(portability);
    VkInstanceCreateInfo ici={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,.pApplicationInfo=&app,
        .flags=portable?VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR:0,.enabledExtensionCount=portable?1:0,.ppEnabledExtensionNames=&portability};
    VkInstance instance; CHECK(vkCreateInstance(&ici,NULL,&instance));
    uint32_t count=0; CHECK(vkEnumeratePhysicalDevices(instance,&count,NULL)); if(count!=1) return 77;
    VkPhysicalDevice physical; CHECK(vkEnumeratePhysicalDevices(instance,&count,&physical));
    VkPhysicalDeviceProperties properties; vkGetPhysicalDeviceProperties(physical,&properties);
    fprintf(stderr,"DRAW_COST_DEVICE vendor=%u device=%u api=%u name=%s\n",properties.vendorID,properties.deviceID,properties.apiVersion,properties.deviceName);
    uint32_t nf=0; vkGetPhysicalDeviceQueueFamilyProperties(physical,&nf,NULL);
    VkQueueFamilyProperties *families=calloc(nf,sizeof(*families)); vkGetPhysicalDeviceQueueFamilyProperties(physical,&nf,families);
    unsigned family=0; while(family<nf && !(families[family].queueFlags&VK_QUEUE_GRAPHICS_BIT)) family++; free(families); if(family==nf) return 77;
    uint32_t ne=0; CHECK(vkEnumerateDeviceExtensionProperties(physical,NULL,&ne,NULL));
    VkExtensionProperties *exts=calloc(ne,sizeof(*exts)); CHECK(vkEnumerateDeviceExtensionProperties(physical,NULL,&ne,exts));
    const char *subset="VK_KHR_portability_subset"; bool has_subset=false;
    for(unsigned i=0;i<ne;i++) if(!strcmp(exts[i].extensionName,subset)) has_subset=true; free(exts);
    float priority=1; VkDeviceQueueCreateInfo qi={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,.queueFamilyIndex=family,.queueCount=1,.pQueuePriorities=&priority};
    VkDeviceCreateInfo di={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,.queueCreateInfoCount=1,.pQueueCreateInfos=&qi,.enabledExtensionCount=has_subset?1:0,.ppEnabledExtensionNames=&subset};
    VkDevice d; CHECK(vkCreateDevice(physical,&di,NULL,&d)); VkQueue queue; vkGetDeviceQueue(d,family,0,&queue);
    VkBuffer buffers[5]; VkDeviceMemory mem[5]; void *maps[5];
    for(unsigned i=0;i<5;i++) make_buffer(physical,d,i==4?IMAGE_BYTES:256,
        VK_BUFFER_USAGE_VERTEX_BUFFER_BIT|VK_BUFFER_USAGE_INDEX_BUFFER_BIT|VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT|VK_BUFFER_USAGE_TRANSFER_DST_BIT,&buffers[i],&mem[i],&maps[i]);
    const float vertices[]={-0.125f,-0.125f,0.125f,-0.125f,0,0.125f};
    memcpy(maps[0],vertices,sizeof(vertices)); memcpy((char*)maps[0]+64,vertices,sizeof(vertices));
    const uint32_t indices[]={0,1,2}; memcpy(maps[1],indices,sizeof(indices));
    const float color[]={0.25f,0.5f,0.75f,1}; memcpy(maps[2],color,sizeof(color)); memcpy(maps[3],color,sizeof(color));
    VkImageCreateInfo imci={.sType=VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,.imageType=VK_IMAGE_TYPE_2D,.format=VK_FORMAT_R8G8B8A8_UNORM,
        .extent={WIDTH,HEIGHT,1},.mipLevels=1,.arrayLayers=1,.samples=VK_SAMPLE_COUNT_1_BIT,.tiling=VK_IMAGE_TILING_OPTIMAL,.usage=VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT|VK_IMAGE_USAGE_TRANSFER_SRC_BIT};
    VkImage image; CHECK(vkCreateImage(d,&imci,NULL,&image)); VkMemoryRequirements req; vkGetImageMemoryRequirements(d,image,&req);
    VkMemoryAllocateInfo ai={.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,.allocationSize=req.size,.memoryTypeIndex=memory_type(physical,req.memoryTypeBits,VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)};
    VkDeviceMemory image_mem; CHECK(vkAllocateMemory(d,&ai,NULL,&image_mem)); CHECK(vkBindImageMemory(d,image,image_mem,0));
    VkImageViewCreateInfo ivci={.sType=VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,.image=image,.viewType=VK_IMAGE_VIEW_TYPE_2D,.format=imci.format,.subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1}};
    VkImageView view; CHECK(vkCreateImageView(d,&ivci,NULL,&view));
    VkAttachmentDescription attachment={.format=imci.format,.samples=VK_SAMPLE_COUNT_1_BIT,.loadOp=VK_ATTACHMENT_LOAD_OP_CLEAR,.storeOp=VK_ATTACHMENT_STORE_OP_STORE,.initialLayout=VK_IMAGE_LAYOUT_UNDEFINED,.finalLayout=VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL};
    VkAttachmentReference ref={0,VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL}; VkSubpassDescription sub={.pipelineBindPoint=VK_PIPELINE_BIND_POINT_GRAPHICS,.colorAttachmentCount=1,.pColorAttachments=&ref};
    VkSubpassDependency deps[2]={
        {.srcSubpass=VK_SUBPASS_EXTERNAL,.dstSubpass=0,.srcStageMask=VK_PIPELINE_STAGE_ALL_COMMANDS_BIT,.dstStageMask=VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,.srcAccessMask=VK_ACCESS_MEMORY_WRITE_BIT,.dstAccessMask=VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT},
        {.srcSubpass=0,.dstSubpass=VK_SUBPASS_EXTERNAL,.srcStageMask=VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,.dstStageMask=VK_PIPELINE_STAGE_TRANSFER_BIT,.srcAccessMask=VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,.dstAccessMask=VK_ACCESS_TRANSFER_READ_BIT}};
    VkRenderPassCreateInfo rpci={.sType=VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,.attachmentCount=1,.pAttachments=&attachment,.subpassCount=1,.pSubpasses=&sub,.dependencyCount=2,.pDependencies=deps};
    VkRenderPass pass; CHECK(vkCreateRenderPass(d,&rpci,NULL,&pass));
    VkFramebufferCreateInfo fbci={.sType=VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,.renderPass=pass,.attachmentCount=1,.pAttachments=&view,.width=WIDTH,.height=HEIGHT,.layers=1};
    VkFramebuffer fb; CHECK(vkCreateFramebuffer(d,&fbci,NULL,&fb));
    VkDescriptorSetLayoutBinding binding={.binding=0,.descriptorType=VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,.descriptorCount=1,.stageFlags=VK_SHADER_STAGE_VERTEX_BIT};
    VkDescriptorSetLayoutCreateInfo slci={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,.bindingCount=1,.pBindings=&binding};
    VkDescriptorSetLayout sl; CHECK(vkCreateDescriptorSetLayout(d,&slci,NULL,&sl));
    VkPushConstantRange push={.stageFlags=VK_SHADER_STAGE_VERTEX_BIT,.size=4};
    VkPipelineLayoutCreateInfo plci={.sType=VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,.setLayoutCount=1,.pSetLayouts=&sl,.pushConstantRangeCount=1,.pPushConstantRanges=&push};
    VkPipelineLayout layout; CHECK(vkCreatePipelineLayout(d,&plci,NULL,&layout));
    VkDescriptorPoolSize pool_size={VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,2};
    VkDescriptorPoolCreateInfo dpci={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,.maxSets=2,.poolSizeCount=1,.pPoolSizes=&pool_size};
    VkDescriptorPool dp; CHECK(vkCreateDescriptorPool(d,&dpci,NULL,&dp)); VkDescriptorSet sets[2]; VkDescriptorSetLayout layouts[]={sl,sl};
    VkDescriptorSetAllocateInfo sai={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,.descriptorPool=dp,.descriptorSetCount=2,.pSetLayouts=layouts}; CHECK(vkAllocateDescriptorSets(d,&sai,sets));
    for(unsigned i=0;i<2;i++) { VkDescriptorBufferInfo info={buffers[2+i],0,16}; VkWriteDescriptorSet write={.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=sets[i],.descriptorCount=1,.descriptorType=VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,.pBufferInfo=&info}; vkUpdateDescriptorSets(d,1,&write,0,NULL); }
    VkShaderModule shaders[]={load_shader(d,argv[1]),load_shader(d,argv[2])}; if(!shaders[0]||!shaders[1]) return 1;
    VkPipelineShaderStageCreateInfo stages[]={
        {.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,.stage=VK_SHADER_STAGE_VERTEX_BIT,.module=shaders[0],.pName="main"},
        {.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,.stage=VK_SHADER_STAGE_FRAGMENT_BIT,.module=shaders[1],.pName="main"}};
    VkVertexInputBindingDescription vb={0,8,VK_VERTEX_INPUT_RATE_VERTEX}; VkVertexInputAttributeDescription va={0,0,VK_FORMAT_R32G32_SFLOAT,0};
    VkPipelineVertexInputStateCreateInfo vi={.sType=VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,.vertexBindingDescriptionCount=1,.pVertexBindingDescriptions=&vb,.vertexAttributeDescriptionCount=1,.pVertexAttributeDescriptions=&va};
    VkPipelineInputAssemblyStateCreateInfo ia={.sType=VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,.topology=VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST};
    VkViewport viewport={0,0,WIDTH,HEIGHT,0,1}; VkRect2D rect={{0,0},{WIDTH,HEIGHT}};
    VkPipelineViewportStateCreateInfo vp={.sType=VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,.viewportCount=1,.pViewports=&viewport,.scissorCount=1,.pScissors=&rect};
    VkPipelineRasterizationStateCreateInfo rs={.sType=VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,.polygonMode=VK_POLYGON_MODE_FILL,.lineWidth=1};
    VkPipelineMultisampleStateCreateInfo ms={.sType=VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,.rasterizationSamples=VK_SAMPLE_COUNT_1_BIT};
    VkPipelineColorBlendAttachmentState ba={.colorWriteMask=15}; VkPipelineColorBlendStateCreateInfo bs={.sType=VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,.attachmentCount=1,.pAttachments=&ba};
    VkDynamicState dynamic=VK_DYNAMIC_STATE_SCISSOR; VkPipelineDynamicStateCreateInfo ds={.sType=VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO,.dynamicStateCount=1,.pDynamicStates=&dynamic};
    VkGraphicsPipelineCreateInfo pci={.sType=VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,.stageCount=2,.pStages=stages,.pVertexInputState=&vi,.pInputAssemblyState=&ia,.pViewportState=&vp,.pRasterizationState=&rs,.pMultisampleState=&ms,.pColorBlendState=&bs,.pDynamicState=&ds,.layout=layout,.renderPass=pass,.basePipelineIndex=-1};
    VkPipeline pipelines[2]; for(unsigned i=0;i<2;i++) {
        ba.blendEnable=i;
        ba.srcColorBlendFactor=ba.srcAlphaBlendFactor=VK_BLEND_FACTOR_ONE;
        ba.dstColorBlendFactor=ba.dstAlphaBlendFactor=VK_BLEND_FACTOR_ZERO;
        CHECK(vkCreateGraphicsPipelines(d,VK_NULL_HANDLE,1,&pci,NULL,&pipelines[i]));
    }
    VkCommandPoolCreateInfo cpci={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,.flags=VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,.queueFamilyIndex=family};
    VkCommandPool pool; CHECK(vkCreateCommandPool(d,&cpci,NULL,&pool)); VkCommandBuffer *cmds=calloc(cbs,sizeof(*cmds));
    VkCommandBufferAllocateInfo cai={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,.commandPool=pool,.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,.commandBufferCount=cbs}; CHECK(vkAllocateCommandBuffers(d,&cai,cmds));
    VkFenceCreateInfo fci={.sType=VK_STRUCTURE_TYPE_FENCE_CREATE_INFO}; VkFence fence; CHECK(vkCreateFence(d,&fci,NULL,&fence));
    uint64_t record=0,cpu=0,total=0;
    for(unsigned frame=0;frame<frames+3;frame++) {
        CHECK(vkResetCommandPool(d,pool,0)); uint64_t start=ns(CLOCK_MONOTONIC),cpu_start=ns(CLOCK_THREAD_CPUTIME_ID);
        for(unsigned cb=0;cb<cbs;cb++) {
            VkCommandBuffer cmd=cmds[cb]; VkCommandBufferBeginInfo begin={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,.flags=VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT}; CHECK(vkBeginCommandBuffer(cmd,&begin));
            VkClearValue clear={.color={{0,0,0,1}}}; VkRenderPassBeginInfo rb={.sType=VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,.renderPass=pass,.framebuffer=fb,.renderArea=rect,.clearValueCount=1,.pClearValues=&clear};
            vkCmdBeginRenderPass(cmd,&rb,VK_SUBPASS_CONTENTS_INLINE); vkCmdBindPipeline(cmd,VK_PIPELINE_BIND_POINT_GRAPHICS,pipelines[0]);
            vkCmdBindDescriptorSets(cmd,VK_PIPELINE_BIND_POINT_GRAPHICS,layout,0,1,sets,0,NULL);
            float scale=1; vkCmdPushConstants(cmd,layout,VK_SHADER_STAGE_VERTEX_BIT,0,4,&scale);
            VkDeviceSize offset=0; vkCmdBindVertexBuffers(cmd,0,1,buffers,&offset); vkCmdBindIndexBuffer(cmd,buffers[1],0,VK_INDEX_TYPE_UINT32); vkCmdSetScissor(cmd,0,1,&rect);
            unsigned first=(unsigned)((uint64_t)draws*cb/cbs),end=(unsigned)((uint64_t)draws*(cb+1)/cbs);
            for(unsigned i=first;i<end;i++) {
                if(v==1) { scale=(i&1)?1:0.99f; vkCmdPushConstants(cmd,layout,VK_SHADER_STAGE_VERTEX_BIT,0,4,&scale); }
                if(v==2) vkCmdBindDescriptorSets(cmd,VK_PIPELINE_BIND_POINT_GRAPHICS,layout,0,1,&sets[i&1],0,NULL);
                if(v==3) { offset=(i&1)*64; vkCmdBindVertexBuffers(cmd,0,1,buffers,&offset); }
                if(v==4 && i%period==0) vkCmdBindPipeline(cmd,VK_PIPELINE_BIND_POINT_GRAPHICS,pipelines[(i/period)&1]);
                if(v==5) { VkRect2D r=rect; r.extent.width-=i&1; vkCmdSetScissor(cmd,0,1,&r); }
                if(v==6) vkCmdDrawIndexed(cmd,3,1,0,0,0); else vkCmdDraw(cmd,3,1,0,0);
            }
            vkCmdEndRenderPass(cmd); CHECK(vkEndCommandBuffer(cmd));
        }
        uint64_t cpu_end=ns(CLOCK_THREAD_CPUTIME_ID),record_end=ns(CLOCK_MONOTONIC);
        CHECK(vkResetFences(d,1,&fence)); VkSubmitInfo submit={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,.commandBufferCount=cbs,.pCommandBuffers=cmds}; CHECK(vkQueueSubmit(queue,1,&submit,fence)); CHECK(vkWaitForFences(d,1,&fence,VK_TRUE,UINT64_C(60000000000)));
        uint64_t end=ns(CLOCK_MONOTONIC); if(frame>=3) { record+=record_end-start; cpu+=cpu_end-cpu_start; total+=end-start; }
    }
    /* Separate readback; timing never includes the diagnostic copy. */
    CHECK(vkResetCommandPool(d,pool,0)); VkCommandBuffer cmd=cmds[0]; VkCommandBufferBeginInfo begin={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO}; CHECK(vkBeginCommandBuffer(cmd,&begin));
    VkBufferImageCopy copy={.imageSubresource={VK_IMAGE_ASPECT_COLOR_BIT,0,0,1},.imageExtent={WIDTH,HEIGHT,1}}; vkCmdCopyImageToBuffer(cmd,image,VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,buffers[4],1,&copy);
    VkMemoryBarrier barrier={.sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,.srcAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT,.dstAccessMask=VK_ACCESS_HOST_READ_BIT}; vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_PIPELINE_STAGE_HOST_BIT,0,1,&barrier,0,NULL,0,NULL); CHECK(vkEndCommandBuffer(cmd));
    VkSubmitInfo submit={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,.commandBufferCount=1,.pCommandBuffers=&cmd}; CHECK(vkQueueSubmit(queue,1,&submit,VK_NULL_HANDLE)); CHECK(vkQueueWaitIdle(queue));
    unsigned char *pixel=(unsigned char*)maps[4]+(WIDTH*(HEIGHT/2)+WIDTH/2)*4; unsigned char expected[]={64,128,191,255};
    bool good=true; for(unsigned i=0;i<4;i++) if(abs((int)pixel[i]-expected[i])>1) good=false;
    double n=(double)draws*frames;
    printf("{\"variant\":\"%s\",\"draws\":%u,\"frames\":%u,\"command_buffers\":%u,\"pipeline_period\":%u,\"record_ns_per_draw\":%.3f,\"cpu_ns_per_draw\":%.3f,\"drained_ns_per_draw\":%.3f,\"draws_per_second\":%.3f,\"pixel\":[%u,%u,%u,%u],\"output_verified\":%s}\n",variant,draws,frames,cbs,period,record/n,cpu/n,total/n,1e9*n/total,pixel[0],pixel[1],pixel[2],pixel[3],good?"true":"false");
    vkDestroyFence(d,fence,NULL); vkDestroyCommandPool(d,pool,NULL); free(cmds);
    for(unsigned i=0;i<2;i++) {vkDestroyPipeline(d,pipelines[i],NULL);vkDestroyShaderModule(d,shaders[i],NULL);}
    vkDestroyPipelineLayout(d,layout,NULL); vkDestroyDescriptorPool(d,dp,NULL); vkDestroyDescriptorSetLayout(d,sl,NULL);
    vkDestroyFramebuffer(d,fb,NULL);vkDestroyRenderPass(d,pass,NULL);vkDestroyImageView(d,view,NULL);vkDestroyImage(d,image,NULL);vkFreeMemory(d,image_mem,NULL);
    for(unsigned i=0;i<5;i++) { vkUnmapMemory(d,mem[i]);vkDestroyBuffer(d,buffers[i],NULL);vkFreeMemory(d,mem[i],NULL); }
    vkDestroyDevice(d,NULL); vkDestroyInstance(instance,NULL); return good?0:1;
}
