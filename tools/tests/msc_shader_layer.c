#define main geometry_fixture_main
#include "kosmickrisp_geometry_shader.c"
#undef main
#define CHECK(x) do { VkResult r=(x); if(r!=VK_SUCCESS) { fprintf(stderr,"%s: %d\n",#x,r); exit(2); } } while(0)

int main(int argc,char **argv)
{
   if(argc!=3 && (argc!=4 || strcmp(argv[3],"--create-only"))) return 2;
   const bool creation_only=argc==4;
   const unsigned width=32,height=32,layers=2,bytes=width*height*layers*4;
   VkApplicationInfo app={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,.apiVersion=VK_API_VERSION_1_3};
   const char *extension=VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
   VkInstanceCreateInfo ici={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
      .flags=VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,.pApplicationInfo=&app,
      .enabledExtensionCount=1,.ppEnabledExtensionNames=&extension};
   VkInstance instance;CHECK(vkCreateInstance(&ici,NULL,&instance));
   uint32_t count=1;VkPhysicalDevice physical;
   CHECK(vkEnumeratePhysicalDevices(instance,&count,&physical));
   if(count!=1)return 2;
   VkPhysicalDeviceDriverProperties driver={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
   VkPhysicalDeviceProperties2 properties={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,.pNext=&driver};
   vkGetPhysicalDeviceProperties2(physical,&properties);
   fprintf(stderr,"driverID=%u driverName=%s\n",driver.driverID,driver.driverName);
   if(driver.driverID!=VK_DRIVER_ID_MESA_KOSMICKRISP)return 2;
   VkPhysicalDeviceVulkan12Features f12={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES};
   VkPhysicalDeviceFeatures2 features={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,.pNext=&f12};
   vkGetPhysicalDeviceFeatures2(physical,&features);
   if(!f12.shaderOutputLayer)return 2;
   features.features=(VkPhysicalDeviceFeatures){0};
   f12=(VkPhysicalDeviceVulkan12Features){.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,
      .shaderOutputLayer=VK_TRUE};
   fprintf(stderr,"feature_profile=explicit shaderOutputLayer=1 all_other_features=0\n");
   float priority=1;
   VkDeviceQueueCreateInfo qi={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
      .queueFamilyIndex=0,.queueCount=1,.pQueuePriorities=&priority};
   VkDeviceCreateInfo di={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,.pNext=&features,
      .queueCreateInfoCount=1,.pQueueCreateInfos=&qi};
   VkDevice d;CHECK(vkCreateDevice(physical,&di,NULL,&d));
   VkQueue queue;vkGetDeviceQueue(d,0,0,&queue);
   VkImageCreateInfo ii={.sType=VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,.imageType=VK_IMAGE_TYPE_2D,
      .format=VK_FORMAT_R8G8B8A8_UNORM,.extent={width,height,1},.mipLevels=1,.arrayLayers=layers,
      .samples=VK_SAMPLE_COUNT_1_BIT,.tiling=VK_IMAGE_TILING_OPTIMAL,
      .usage=VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT|VK_IMAGE_USAGE_TRANSFER_SRC_BIT};
   VkImage image;CHECK(vkCreateImage(d,&ii,NULL,&image));
   VkMemoryRequirements req;vkGetImageMemoryRequirements(d,image,&req);
   unsigned type=memory_type(physical,req.memoryTypeBits,VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
   if(type==UINT32_MAX)return 2;
   VkMemoryAllocateInfo ai={.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
      .allocationSize=req.size,.memoryTypeIndex=type};
   VkDeviceMemory memory;CHECK(vkAllocateMemory(d,&ai,NULL,&memory));
   CHECK(vkBindImageMemory(d,image,memory,0));
   VkImageViewCreateInfo vi={.sType=VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,.image=image,
      .viewType=VK_IMAGE_VIEW_TYPE_2D_ARRAY,.format=ii.format,
      .subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,layers}};
   VkImageView view;CHECK(vkCreateImageView(d,&vi,NULL,&view));
   VkAttachmentDescription attachment={.format=ii.format,.samples=VK_SAMPLE_COUNT_1_BIT,
      .loadOp=VK_ATTACHMENT_LOAD_OP_CLEAR,.storeOp=VK_ATTACHMENT_STORE_OP_STORE,
      .stencilLoadOp=VK_ATTACHMENT_LOAD_OP_DONT_CARE,.stencilStoreOp=VK_ATTACHMENT_STORE_OP_DONT_CARE,
      .initialLayout=VK_IMAGE_LAYOUT_UNDEFINED,.finalLayout=VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL};
   VkAttachmentReference color={0,VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};
   VkSubpassDescription subpass={.pipelineBindPoint=VK_PIPELINE_BIND_POINT_GRAPHICS,
      .colorAttachmentCount=1,.pColorAttachments=&color};
   VkSubpassDependency dependency={.srcSubpass=0,.dstSubpass=VK_SUBPASS_EXTERNAL,
      .srcStageMask=VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,.dstStageMask=VK_PIPELINE_STAGE_TRANSFER_BIT,
      .srcAccessMask=VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,.dstAccessMask=VK_ACCESS_TRANSFER_READ_BIT};
   VkRenderPassCreateInfo ri={.sType=VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
      .attachmentCount=1,.pAttachments=&attachment,.subpassCount=1,.pSubpasses=&subpass,
      .dependencyCount=1,.pDependencies=&dependency};
   VkRenderPass render;CHECK(vkCreateRenderPass(d,&ri,NULL,&render));
   VkFramebufferCreateInfo fi={.sType=VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,.renderPass=render,
      .attachmentCount=1,.pAttachments=&view,.width=width,.height=height,.layers=layers};
   VkFramebuffer framebuffer;CHECK(vkCreateFramebuffer(d,&fi,NULL,&framebuffer));
   VkPipelineLayoutCreateInfo li={.sType=VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO};
   VkPipelineLayout layout;CHECK(vkCreatePipelineLayout(d,&li,NULL,&layout));
   VkShaderModule shaders[2]={load_shader(d,argv[1]),load_shader(d,argv[2])};
   if(!shaders[0]||!shaders[1])return 2;
   VkPipelineShaderStageCreateInfo stages[2]={
      {.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,.stage=VK_SHADER_STAGE_VERTEX_BIT,
       .module=shaders[0],.pName="main"},
      {.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,.stage=VK_SHADER_STAGE_FRAGMENT_BIT,
       .module=shaders[1],.pName="main"}};
   VkPipelineVertexInputStateCreateInfo vertex_input={.sType=VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};
   VkPipelineInputAssemblyStateCreateInfo assembly={.sType=VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
      .topology=VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST};
   VkViewport viewport={0,0,width,height,0,1};
   VkRect2D rect={{0,0},{width,height}};
   VkPipelineViewportStateCreateInfo viewport_state={.sType=VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
      .viewportCount=1,.pViewports=&viewport,.scissorCount=1,.pScissors=&rect};
   VkPipelineRasterizationStateCreateInfo raster={.sType=VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
      .polygonMode=VK_POLYGON_MODE_FILL,.lineWidth=1};
   VkPipelineMultisampleStateCreateInfo ms={.sType=VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
      .rasterizationSamples=VK_SAMPLE_COUNT_1_BIT};
   VkPipelineColorBlendAttachmentState ba={.colorWriteMask=15};
   VkPipelineColorBlendStateCreateInfo blend={.sType=VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
      .attachmentCount=1,.pAttachments=&ba};
   VkGraphicsPipelineCreateInfo pi={.sType=VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
      .stageCount=2,.pStages=stages,.pVertexInputState=&vertex_input,.pInputAssemblyState=&assembly,
      .pViewportState=&viewport_state,.pRasterizationState=&raster,.pMultisampleState=&ms,
      .pColorBlendState=&blend,.layout=layout,.renderPass=render,.basePipelineIndex=-1};
   VkPipeline pipeline;CHECK(vkCreateGraphicsPipelines(d,VK_NULL_HANDLE,1,&pi,NULL,&pipeline));
   unsigned mismatches=0;
   printf("pipeline_created=1 output_test=%s\n",creation_only?"not_run":"pending");
   if(creation_only)goto cleanup;
   VkBufferCreateInfo bi={.sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,.size=bytes,
      .usage=VK_BUFFER_USAGE_TRANSFER_DST_BIT};
   VkBuffer output;CHECK(vkCreateBuffer(d,&bi,NULL,&output));
   vkGetBufferMemoryRequirements(d,output,&req);
   type=memory_type(physical,req.memoryTypeBits,VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT|VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
   if(type==UINT32_MAX)return 2;
   ai=(VkMemoryAllocateInfo){.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
      .allocationSize=req.size,.memoryTypeIndex=type};
   VkDeviceMemory output_memory;CHECK(vkAllocateMemory(d,&ai,NULL,&output_memory));
   CHECK(vkBindBufferMemory(d,output,output_memory,0));
   VkCommandPoolCreateInfo cpi={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
   VkCommandPool pool;CHECK(vkCreateCommandPool(d,&cpi,NULL,&pool));
   VkCommandBufferAllocateInfo cai={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
      .commandPool=pool,.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,.commandBufferCount=1};
   VkCommandBuffer command;CHECK(vkAllocateCommandBuffers(d,&cai,&command));
   VkCommandBufferBeginInfo begin={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
   CHECK(vkBeginCommandBuffer(command,&begin));
   VkClearValue clear={.color={.float32={0,0,1,1}}};
   VkRenderPassBeginInfo rbi={.sType=VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
      .renderPass=render,.framebuffer=framebuffer,.renderArea=rect,.clearValueCount=1,.pClearValues=&clear};
   vkCmdBeginRenderPass(command,&rbi,VK_SUBPASS_CONTENTS_INLINE);
   vkCmdBindPipeline(command,VK_PIPELINE_BIND_POINT_GRAPHICS,pipeline);
   vkCmdDraw(command,3,layers,0,0);
   vkCmdEndRenderPass(command);
   VkBufferImageCopy copy={.imageSubresource={VK_IMAGE_ASPECT_COLOR_BIT,0,0,layers},.imageExtent={width,height,1}};
   vkCmdCopyImageToBuffer(command,image,VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,output,1,&copy);
   VkMemoryBarrier barrier={.sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,
      .srcAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT,.dstAccessMask=VK_ACCESS_HOST_READ_BIT};
   vkCmdPipelineBarrier(command,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_PIPELINE_STAGE_HOST_BIT,0,1,&barrier,0,NULL,0,NULL);
   CHECK(vkEndCommandBuffer(command));
   VkFenceCreateInfo fci={.sType=VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
   VkFence fence;CHECK(vkCreateFence(d,&fci,NULL,&fence));
   VkSubmitInfo submit={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,.commandBufferCount=1,.pCommandBuffers=&command};
   CHECK(vkQueueSubmit(queue,1,&submit,fence));
   CHECK(vkWaitForFences(d,1,&fence,VK_TRUE,UINT64_C(30000000000)));
   uint8_t *pixels;CHECK(vkMapMemory(d,output_memory,0,VK_WHOLE_SIZE,0,(void**)&pixels));
   for(unsigned layer=0;layer<layers;layer++)
      for(unsigned pixel=0;pixel<width*height;pixel++)
         for(unsigned component=0;component<4;component++) {
            unsigned expected=component==3 || component==layer?255:0;
            mismatches+=pixels[(layer*width*height+pixel)*4+component]!=expected;
         }
   printf("output_test=%s layers=2 pixels_checked=%u channel_mismatches=%u\n",
      mismatches?"fail":"pass",width*height*layers,mismatches);
   vkUnmapMemory(d,output_memory);
   vkDestroyFence(d,fence,NULL);
   vkDestroyCommandPool(d,pool,NULL);
   vkDestroyBuffer(d,output,NULL);vkFreeMemory(d,output_memory,NULL);
cleanup:
   vkDestroyPipeline(d,pipeline,NULL);
   for(unsigned i=0;i<2;i++)vkDestroyShaderModule(d,shaders[i],NULL);
   vkDestroyPipelineLayout(d,layout,NULL);
   vkDestroyFramebuffer(d,framebuffer,NULL);vkDestroyRenderPass(d,render,NULL);
   vkDestroyImageView(d,view,NULL);vkDestroyImage(d,image,NULL);vkFreeMemory(d,memory,NULL);
   vkDestroyDevice(d,NULL);vkDestroyInstance(instance,NULL);
   return mismatches!=0;
}
