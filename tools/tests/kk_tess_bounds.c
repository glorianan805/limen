/* Native Vulkan tessellation bounds and invocation-count regression.
 * Reuses allocation/shader helpers only. Assisted-by: LLM. */
#define main existing_xfb_fixture_main
#include "geometry_xfb.c"
#undef main

int main(int argc, char **argv) {
    if (argc != 11) return 2;
    unsigned vertices = (unsigned)strtoul(argv[4], NULL, 10);
    unsigned instances = (unsigned)strtoul(argv[5], NULL, 10);
    unsigned mode = (unsigned)strtoul(argv[6], NULL, 10);
    if (vertices > 768 || instances > 3 || mode > 5 || vertices%3) return 2;
    struct { float factors[4]; uint32_t patches, instances; int32_t first, base; } config={
        .patches=vertices/3,.instances=instances,.first=mode==0||mode==2||mode==4 ? 5 : 0,.base=3};
    for(unsigned i=0;i<4;i++) config.factors[i]=strtof(argv[7+i],NULL);
    VkApplicationInfo app = {.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO, .apiVersion=VK_API_VERSION_1_1};
    VkInstanceCreateInfo ici = {.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        .pApplicationInfo=&app};
    VkInstance instance; CHECK(vkCreateInstance(&ici, NULL, &instance));
    uint32_t count=1; VkPhysicalDevice physical;
    CHECK(vkEnumeratePhysicalDevices(instance, &count, &physical));
    VkPhysicalDeviceDriverProperties driver={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
    VkPhysicalDeviceProperties2 properties={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,.pNext=&driver};
    vkGetPhysicalDeviceProperties2(physical,&properties);
    printf("DRIVER:id=%u:name=%s\n",driver.driverID,driver.driverName);
    VkPhysicalDeviceFeatures features; vkGetPhysicalDeviceFeatures(physical, &features);
    if (!features.tessellationShader || !features.vertexPipelineStoresAndAtomics) return 2;
    float priority=1;
    VkDeviceQueueCreateInfo qi={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueCount=1,.pQueuePriorities=&priority};
    const char *device_ext="VK_KHR_portability_subset";
    VkDeviceCreateInfo di={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .pEnabledFeatures=&features,.queueCreateInfoCount=1,.pQueueCreateInfos=&qi,
        .enabledExtensionCount=1,.ppEnabledExtensionNames=&device_ext};
    uint32_t extension_count=0;
    CHECK(vkEnumerateDeviceExtensionProperties(physical,NULL,&extension_count,NULL));
    VkExtensionProperties *extensions=calloc(extension_count,sizeof(*extensions));
    if (!extensions) return 2;
    CHECK(vkEnumerateDeviceExtensionProperties(physical,NULL,&extension_count,extensions));
    VkBool32 portability=VK_FALSE;
    for (uint32_t i=0;i<extension_count;i++)
        portability |= !strcmp(extensions[i].extensionName,device_ext);
    free(extensions);
    if (!portability) {
        di.enabledExtensionCount=0;
        di.ppEnabledExtensionNames=NULL;
    }
    VkDevice device; CHECK(vkCreateDevice(physical,&di,NULL,&device));
    VkQueue queue;vkGetDeviceQueue(device,0,0,&queue);
    VkBuffer counts,indices,arguments; VkDeviceMemory counts_mem,indices_mem,args_mem;
    uint32_t *words=buffer(physical,device,VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,&counts,&counts_mem);
    uint32_t *ix=buffer(physical,device,VK_BUFFER_USAGE_INDEX_BUFFER_BIT,&indices,&indices_mem);
    uint32_t *args=buffer(physical,device,VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT|VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,&arguments,&args_mem);
    memset(words,0,4096);for(unsigned i=0;i<1024;i++)ix[i]=i;
    memset(args,0,4096);
    // Deliberately offset arguments, vertex/index starts and first instance.
    if(mode==2) ((VkDrawIndirectCommand *)(args+4))[0]=(VkDrawIndirectCommand){vertices,instances,5,3};
    if(mode==3) ((VkDrawIndexedIndirectCommand *)(args+4))[0]=(VkDrawIndexedIndirectCommand){vertices,instances,2,-2,3};
    if(mode==4) {((VkDrawIndirectCommand *)(args+4))[0]=(VkDrawIndirectCommand){3,1,5,3};
        ((VkDrawIndirectCommand *)(args+12))[0]=(VkDrawIndirectCommand){vertices,instances,5,3};}
    if(mode==5) {((VkDrawIndexedIndirectCommand *)(args+4))[0]=(VkDrawIndexedIndirectCommand){3,1,2,-2,3};
        ((VkDrawIndexedIndirectCommand *)(args+12))[0]=(VkDrawIndexedIndirectCommand){vertices,instances,2,-2,3};}
    VkDescriptorSetLayoutBinding binding={.binding=0,.descriptorType=VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
        .descriptorCount=1,.stageFlags=VK_SHADER_STAGE_ALL_GRAPHICS};
    VkDescriptorSetLayoutCreateInfo sl={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,.bindingCount=1,.pBindings=&binding};
    VkDescriptorSetLayout set_layout;CHECK(vkCreateDescriptorSetLayout(device,&sl,NULL,&set_layout));
    VkPushConstantRange push={.stageFlags=VK_SHADER_STAGE_ALL_GRAPHICS,.size=sizeof(config)};
    VkPipelineLayoutCreateInfo li={.sType=VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,.setLayoutCount=1,.pSetLayouts=&set_layout,
        .pushConstantRangeCount=1,.pPushConstantRanges=&push};
    VkPipelineLayout layout;CHECK(vkCreatePipelineLayout(device,&li,NULL,&layout));
    VkDescriptorPoolSize size={VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,1};
    VkDescriptorPoolCreateInfo dpi={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,.maxSets=1,.poolSizeCount=1,.pPoolSizes=&size};
    VkDescriptorPool pool;CHECK(vkCreateDescriptorPool(device,&dpi,NULL,&pool));
    VkDescriptorSetAllocateInfo dai={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,.descriptorPool=pool,.descriptorSetCount=1,.pSetLayouts=&set_layout};
    VkDescriptorSet set;CHECK(vkAllocateDescriptorSets(device,&dai,&set));
    VkDescriptorBufferInfo info={counts,0,4096};
    VkWriteDescriptorSet update={.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=set,.descriptorCount=1,.descriptorType=VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,.pBufferInfo=&info};
    vkUpdateDescriptorSets(device,1,&update,0,NULL);
    VkShaderModule modules[3];VkPipelineShaderStageCreateInfo stages[3];
    VkShaderStageFlagBits bits[]={VK_SHADER_STAGE_VERTEX_BIT,VK_SHADER_STAGE_TESSELLATION_CONTROL_BIT,VK_SHADER_STAGE_TESSELLATION_EVALUATION_BIT};
    for(unsigned i=0;i<3;i++) {VkShaderModuleCreateInfo s=load_shader(argv[i+1]);CHECK(vkCreateShaderModule(device,&s,NULL,&modules[i]));free((void *)s.pCode);
        stages[i]=(VkPipelineShaderStageCreateInfo){.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,.stage=bits[i],.module=modules[i],.pName="main"};}
    VkSubpassDescription subpass={.pipelineBindPoint=VK_PIPELINE_BIND_POINT_GRAPHICS};
    VkRenderPassCreateInfo rp={.sType=VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,.subpassCount=1,.pSubpasses=&subpass};
    VkRenderPass pass;CHECK(vkCreateRenderPass(device,&rp,NULL,&pass));
    VkFramebufferCreateInfo fi={.sType=VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,.renderPass=pass,.width=64,.height=64,.layers=1};
    VkFramebuffer framebuffer;CHECK(vkCreateFramebuffer(device,&fi,NULL,&framebuffer));
    VkPipelineVertexInputStateCreateInfo vi={.sType=VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};
    VkPipelineInputAssemblyStateCreateInfo ia={.sType=VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,.topology=VK_PRIMITIVE_TOPOLOGY_PATCH_LIST};
    VkPipelineTessellationStateCreateInfo ts={.sType=VK_STRUCTURE_TYPE_PIPELINE_TESSELLATION_STATE_CREATE_INFO,.patchControlPoints=3};
    VkPipelineRasterizationStateCreateInfo rs={.sType=VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,.rasterizerDiscardEnable=VK_TRUE,.lineWidth=1};
    VkPipelineMultisampleStateCreateInfo ms={.sType=VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,.rasterizationSamples=VK_SAMPLE_COUNT_1_BIT};
    VkGraphicsPipelineCreateInfo pi={.sType=VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,.stageCount=3,.pStages=stages,
        .pVertexInputState=&vi,.pInputAssemblyState=&ia,.pTessellationState=&ts,.pRasterizationState=&rs,.pMultisampleState=&ms,.layout=layout,.renderPass=pass};
    VkPipeline pipeline;CHECK(vkCreateGraphicsPipelines(device,VK_NULL_HANDLE,1,&pi,NULL,&pipeline));
    VkCommandPoolCreateInfo cp={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};VkCommandPool command_pool;
    CHECK(vkCreateCommandPool(device,&cp,NULL,&command_pool));
    VkCommandBufferAllocateInfo ca={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,.commandPool=command_pool,.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,.commandBufferCount=1};
    VkCommandBuffer command;CHECK(vkAllocateCommandBuffers(device,&ca,&command));
    VkCommandBufferBeginInfo begin={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};CHECK(vkBeginCommandBuffer(command,&begin));
    VkRenderPassBeginInfo rb={.sType=VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,.renderPass=pass,.framebuffer=framebuffer,.renderArea={{0,0},{64,64}}};
    vkCmdBeginRenderPass(command,&rb,VK_SUBPASS_CONTENTS_INLINE);
    vkCmdBindPipeline(command,VK_PIPELINE_BIND_POINT_GRAPHICS,pipeline);
    vkCmdBindDescriptorSets(command,VK_PIPELINE_BIND_POINT_GRAPHICS,layout,0,1,&set,0,NULL);
    vkCmdPushConstants(command,layout,VK_SHADER_STAGE_ALL_GRAPHICS,0,sizeof(config),&config);
    vkCmdBindIndexBuffer(command,indices,0,VK_INDEX_TYPE_UINT32);
    if(mode==0)vkCmdDraw(command,vertices,instances,5,3);
    else if(mode==1)vkCmdDrawIndexed(command,vertices,instances,2,-2,3);
    else if(mode==2)vkCmdDrawIndirect(command,arguments,16,1,32);
    else if(mode==3)vkCmdDrawIndexedIndirect(command,arguments,16,1,32);
    else if(mode==4)vkCmdDrawIndirect(command,arguments,16,2,32);
    else vkCmdDrawIndexedIndirect(command,arguments,16,2,32);
    vkCmdEndRenderPass(command);
    VkMemoryBarrier barrier={.sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,.srcAccessMask=VK_ACCESS_SHADER_WRITE_BIT,.dstAccessMask=VK_ACCESS_HOST_READ_BIT};
    vkCmdPipelineBarrier(command,VK_PIPELINE_STAGE_ALL_GRAPHICS_BIT,VK_PIPELINE_STAGE_HOST_BIT,0,1,&barrier,0,NULL,0,NULL);
    CHECK(vkEndCommandBuffer(command));
    VkSubmitInfo submit={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,.commandBufferCount=1,.pCommandBuffers=&command};
    CHECK(vkQueueSubmit(queue,1,&submit,VK_NULL_HANDLE));CHECK(vkQueueWaitIdle(queue));
    int failed=0;
    uint64_t expected=(uint64_t)(vertices/3)*instances+(mode>=4);
    if(words[0]!=expected*3 || words[1]!=expected) failed=1;
    for(unsigned i=3;i<8;i++) if(words[i]) failed=1;
    int culled=!(config.factors[0]>0) || !(config.factors[1]>0) || !(config.factors[2]>0);
    if(culled ? words[2]!=0 : expected && words[2]==0) failed=1;
    printf("TESS_BOUNDS_%s:mode=%u:patches=%u:instances=%u:factors=%g,%g,%g,%g:vs=%u:tcs=%u:tes=%u:expected-patches=%llu:bad-vs=%u:bad-tcs=%u:bad-index-patch=%u:bad-domain=%u:bad-position=%u\n",
        failed?"FAIL":"PASS",mode,vertices/3,instances,config.factors[0],config.factors[1],config.factors[2],config.factors[3],words[0],words[1],words[2],
        (unsigned long long)expected,words[3],words[4],words[5],words[6],words[7]);
    vkDestroyCommandPool(device,command_pool,NULL);vkDestroyPipeline(device,pipeline,NULL);
    vkDestroyFramebuffer(device,framebuffer,NULL);vkDestroyRenderPass(device,pass,NULL);
    for(unsigned i=0;i<3;i++)vkDestroyShaderModule(device,modules[i],NULL);
    vkDestroyDescriptorPool(device,pool,NULL);vkDestroyPipelineLayout(device,layout,NULL);vkDestroyDescriptorSetLayout(device,set_layout,NULL);
    VkBuffer buffers[]={counts,indices,arguments};VkDeviceMemory memories[]={counts_mem,indices_mem,args_mem};
    for(unsigned i=0;i<3;i++){vkUnmapMemory(device,memories[i]);vkDestroyBuffer(device,buffers[i],NULL);vkFreeMemory(device,memories[i],NULL);}
    vkDestroyDevice(device,NULL);vkDestroyInstance(instance,NULL);
    return failed;
}
