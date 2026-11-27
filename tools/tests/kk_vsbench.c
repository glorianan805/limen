/* Vertex-stage throughput of one SPIR-V vertex shader on a Vulkan driver.
 *
 *   kk_vsbench VS.spv [draws verts-per-draw frames reuse instances]
 *
 * Draws depth-only into a 1024x1024 D32 target with no fragment shader. All
 * buffers are zero apart from identity matrices, so every triangle is
 * degenerate and nothing is rasterised: the time is vertex shading plus draw
 * submission. The interface is the one Godot 4.3 Forward+ scene vertex
 * shaders use: set 1 binding 0 uniform buffer, set 1 binding 2 and set 2
 * binding 0 storage buffers, set 3 binding 0 uniform buffer, 16 bytes of push constants, attributes 0 and 1
 * (RGBA16 unorm) and 4 (RG32 float). VSBENCH_FS names an optional fragment
 * shader; VSBENCH_STATIC_PC pushes constants once per frame, not per draw;
 * VSBENCH_SAME_PC pushes the same value for every draw; VSBENCH_PC_MOD is the
 * number of distinct values (default 4096); VSBENCH_UNUSED_PC varies byte
 * offset 4 instead of the instance index (unused by the Outskirts depth VS);
 * VSBENCH_VOFF_MOD cycles the vertex
 * offset over that many values (at most 16). Prints one JSON line. Diagnostic only.
 * Assisted-by: LLM. */
#include <vulkan/vulkan.h>
#include <mach/mach_time.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>

#define CHECK(x) do { VkResult r_ = (x); if (r_) { fprintf(stderr, "%s = %d (line %d)\n", #x, r_, __LINE__); exit(1); } } while (0)

static VkPhysicalDevice phys;
static VkDevice dev;

static double now_ms(void) {
   static mach_timebase_info_data_t tb;
   if (!tb.denom) mach_timebase_info(&tb);
   return (double)mach_absolute_time() * tb.numer / tb.denom / 1e6;
}

static double timeval_ms(struct timeval value) {
   return 1000.0 * value.tv_sec + value.tv_usec / 1000.0;
}

static uint32_t memory_type(uint32_t bits, VkMemoryPropertyFlags want) {
   VkPhysicalDeviceMemoryProperties mp;
   vkGetPhysicalDeviceMemoryProperties(phys, &mp);
   for (uint32_t i = 0; i < mp.memoryTypeCount; i++)
      if ((bits & (1u << i)) && (mp.memoryTypes[i].propertyFlags & want) == want) return i;
   fprintf(stderr, "no memory type\n"); exit(1);
}

static VkBuffer buffer(VkDeviceSize size, VkBufferUsageFlags usage, void **map) {
   VkBuffer b; VkDeviceMemory m; VkMemoryRequirements req;
   CHECK(vkCreateBuffer(dev, &(VkBufferCreateInfo){.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
      .size = size, .usage = usage}, NULL, &b));
   vkGetBufferMemoryRequirements(dev, b, &req);
   CHECK(vkAllocateMemory(dev, &(VkMemoryAllocateInfo){.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
      .allocationSize = req.size, .memoryTypeIndex = memory_type(req.memoryTypeBits,
         VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)}, NULL, &m));
   CHECK(vkBindBufferMemory(dev, b, m, 0));
   CHECK(vkMapMemory(dev, m, 0, size, 0, map));
   memset(*map, 0, size);
   return b;
}

static void identities(float *f, size_t floats) {
   for (size_t i = 0; i + 16 <= floats; i += 16)
      f[i] = f[i + 5] = f[i + 10] = f[i + 15] = 1.0f;
}

int main(int argc, char **argv) {
   if (argc < 2) { fprintf(stderr, "usage: kk_vsbench VS.spv [draws verts frames reuse instances]\n"); return 2; }
   uint32_t draws = argc > 2 ? atoi(argv[2]) : 1000, verts = argc > 3 ? atoi(argv[3]) : 3000;
   uint32_t frames = argc > 4 ? atoi(argv[4]) : 200, reuse = argc > 5 ? atoi(argv[5]) : 1;
   uint32_t instances = argc > 6 ? atoi(argv[6]) : 1;
   if (!frames) { fprintf(stderr, "frames must be positive\n"); return 2; }
   FILE *f = fopen(argv[1], "rb"); if (!f) { perror(argv[1]); return 2; }
   fseek(f, 0, SEEK_END); long spv_size = ftell(f); rewind(f);
   uint32_t *spv = malloc(spv_size); if (fread(spv, 1, spv_size, f) != (size_t)spv_size) return 2; fclose(f);

   VkInstance inst;
   const char *iext[] = {"VK_KHR_portability_enumeration"};
   CHECK(vkCreateInstance(&(VkInstanceCreateInfo){.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
      .flags = VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,
      .pApplicationInfo = &(VkApplicationInfo){.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
         .pApplicationName = "kk_vsbench", .apiVersion = VK_API_VERSION_1_2},
      .enabledExtensionCount = 1, .ppEnabledExtensionNames = iext}, NULL, &inst));
   uint32_t n = 1; vkEnumeratePhysicalDevices(inst, &n, &phys);
   if (!n) { fprintf(stderr, "no device\n"); return 1; }
   VkPhysicalDeviceDriverProperties drv = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
   VkPhysicalDeviceProperties2 props = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext = &drv};
   vkGetPhysicalDeviceProperties2(phys, &props);
   uint32_t ecount = 0; vkEnumerateDeviceExtensionProperties(phys, NULL, &ecount, NULL);
   VkExtensionProperties *ext = malloc(ecount * sizeof(*ext));
   vkEnumerateDeviceExtensionProperties(phys, NULL, &ecount, ext);
   const char *dext[1]; uint32_t dext_count = 0;
   for (uint32_t i = 0; i < ecount; i++)
      if (!strcmp(ext[i].extensionName, "VK_KHR_portability_subset")) dext[dext_count++] = "VK_KHR_portability_subset";
   float prio = 1;
   CHECK(vkCreateDevice(phys, &(VkDeviceCreateInfo){.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
      .queueCreateInfoCount = 1, .pQueueCreateInfos = &(VkDeviceQueueCreateInfo){
         .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, .queueCount = 1, .pQueuePriorities = &prio},
      .enabledExtensionCount = dext_count, .ppEnabledExtensionNames = dext}, NULL, &dev));
   VkQueue queue; vkGetDeviceQueue(dev, 0, 0, &queue);

   const uint32_t W = 1024, H = 1024;
   VkImage depth; VkDeviceMemory dmem; VkMemoryRequirements req; VkImageView dview;
   CHECK(vkCreateImage(dev, &(VkImageCreateInfo){.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
      .imageType = VK_IMAGE_TYPE_2D, .format = VK_FORMAT_D32_SFLOAT, .extent = {W, H, 1}, .mipLevels = 1,
      .arrayLayers = 1, .samples = 1, .usage = VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT}, NULL, &depth));
   vkGetImageMemoryRequirements(dev, depth, &req);
   CHECK(vkAllocateMemory(dev, &(VkMemoryAllocateInfo){.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
      .allocationSize = req.size, .memoryTypeIndex = memory_type(req.memoryTypeBits, 0)}, NULL, &dmem));
   CHECK(vkBindImageMemory(dev, depth, dmem, 0));
   CHECK(vkCreateImageView(dev, &(VkImageViewCreateInfo){.sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
      .image = depth, .viewType = VK_IMAGE_VIEW_TYPE_2D, .format = VK_FORMAT_D32_SFLOAT,
      .subresourceRange = {VK_IMAGE_ASPECT_DEPTH_BIT, 0, 1, 0, 1}}, NULL, &dview));
   VkRenderPass pass;
   CHECK(vkCreateRenderPass(dev, &(VkRenderPassCreateInfo){.sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
      .attachmentCount = 1, .pAttachments = &(VkAttachmentDescription){.format = VK_FORMAT_D32_SFLOAT,
         .samples = 1, .loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR, .storeOp = VK_ATTACHMENT_STORE_OP_DONT_CARE,
         .stencilLoadOp = VK_ATTACHMENT_LOAD_OP_DONT_CARE, .stencilStoreOp = VK_ATTACHMENT_STORE_OP_DONT_CARE,
         .finalLayout = VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL},
      .subpassCount = 1, .pSubpasses = &(VkSubpassDescription){
         .pDepthStencilAttachment = &(VkAttachmentReference){0, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL}}},
      NULL, &pass));
   VkFramebuffer fb;
   CHECK(vkCreateFramebuffer(dev, &(VkFramebufferCreateInfo){.sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
      .renderPass = pass, .attachmentCount = 1, .pAttachments = &dview, .width = W, .height = H, .layers = 1},
      NULL, &fb));

   VkDescriptorSetLayout layouts[4];
   VkDescriptorSetLayoutBinding set1[] = {
      {0, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 1, VK_SHADER_STAGE_VERTEX_BIT, NULL},
      {2, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_VERTEX_BIT, NULL}};
   VkDescriptorSetLayoutBinding set2[] = {{0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_VERTEX_BIT, NULL}};
   CHECK(vkCreateDescriptorSetLayout(dev, &(VkDescriptorSetLayoutCreateInfo){
      .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO}, NULL, &layouts[0]));
   CHECK(vkCreateDescriptorSetLayout(dev, &(VkDescriptorSetLayoutCreateInfo){
      .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, .bindingCount = 2, .pBindings = set1}, NULL, &layouts[1]));
   CHECK(vkCreateDescriptorSetLayout(dev, &(VkDescriptorSetLayoutCreateInfo){
      .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, .bindingCount = 1, .pBindings = set2}, NULL, &layouts[2]));
   VkDescriptorSetLayoutBinding set3[] = {{0, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 1, VK_SHADER_STAGE_VERTEX_BIT, NULL}};
   CHECK(vkCreateDescriptorSetLayout(dev, &(VkDescriptorSetLayoutCreateInfo){
      .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, .bindingCount = 1, .pBindings = set3}, NULL, &layouts[3]));
   VkPipelineLayout layout;
   CHECK(vkCreatePipelineLayout(dev, &(VkPipelineLayoutCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
      .setLayoutCount = 4, .pSetLayouts = layouts, .pushConstantRangeCount = 1,
      .pPushConstantRanges = &(VkPushConstantRange){VK_SHADER_STAGE_VERTEX_BIT, 0, 16}}, NULL, &layout));
   VkDescriptorPool pool;
   VkDescriptorPoolSize sizes[] = {{VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 2}, {VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 2}};
   CHECK(vkCreateDescriptorPool(dev, &(VkDescriptorPoolCreateInfo){.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
      .maxSets = 4, .poolSizeCount = 2, .pPoolSizes = sizes}, NULL, &pool));
   VkDescriptorSet sets[4];
   CHECK(vkAllocateDescriptorSets(dev, &(VkDescriptorSetAllocateInfo){.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
      .descriptorPool = pool, .descriptorSetCount = 4, .pSetLayouts = layouts}, sets));

   void *map;
   const VkDeviceSize ubo_size = 16384, instance_size = 208ull * 4096, transform_size = 1 << 20;
   VkBuffer ubo = buffer(ubo_size, VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT, &map); identities(map, ubo_size / 4);
   VkBuffer inst_buf = buffer(instance_size, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, &map);
   for (uint32_t i = 0; i < 4096; i++) identities((float *)((char *)map + 208 * i), 32);
   VkBuffer xform = buffer(transform_size, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, &map);
   const uint32_t unique = (reuse ? verts / 3 + 2 : verts) + 16;
   VkBuffer vb0 = buffer((VkDeviceSize)unique * 16, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &map);
   VkBuffer vb1 = buffer((VkDeviceSize)unique * 8, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &map);
   VkBuffer ib = buffer((VkDeviceSize)verts * 4, VK_BUFFER_USAGE_INDEX_BUFFER_BIT, &map);
   for (uint32_t i = 0; i < verts; i++) ((uint32_t *)map)[i] = reuse ? i / 3 + i % 3 : i;
   VkDescriptorBufferInfo bi[] = {{ubo, 0, VK_WHOLE_SIZE}, {inst_buf, 0, VK_WHOLE_SIZE}, {xform, 0, VK_WHOLE_SIZE}};
   VkWriteDescriptorSet writes[] = {
      {.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, .dstSet = sets[1], .dstBinding = 0, .descriptorCount = 1,
       .descriptorType = VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, .pBufferInfo = &bi[0]},
      {.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, .dstSet = sets[1], .dstBinding = 2, .descriptorCount = 1,
       .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .pBufferInfo = &bi[1]},
      {.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, .dstSet = sets[2], .dstBinding = 0, .descriptorCount = 1,
       .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .pBufferInfo = &bi[2]},
      {.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, .dstSet = sets[3], .dstBinding = 0, .descriptorCount = 1,
       .descriptorType = VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, .pBufferInfo = &bi[0]}};
   vkUpdateDescriptorSets(dev, 4, writes, 0, NULL);

   VkShaderModule vs, fs = VK_NULL_HANDLE;
   if (getenv("VSBENCH_FS")) {
      FILE *g = fopen(getenv("VSBENCH_FS"), "rb"); if (!g) { perror("VSBENCH_FS"); return 2; }
      static uint32_t code[65536]; size_t size = fread(code, 1, sizeof(code), g); fclose(g);
      CHECK(vkCreateShaderModule(dev, &(VkShaderModuleCreateInfo){.sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
         .codeSize = size, .pCode = code}, NULL, &fs));
   }
   CHECK(vkCreateShaderModule(dev, &(VkShaderModuleCreateInfo){.sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
      .codeSize = spv_size, .pCode = spv}, NULL, &vs));
   VkVertexInputBindingDescription vbind[] = {{0, 16, VK_VERTEX_INPUT_RATE_VERTEX}, {1, 8, VK_VERTEX_INPUT_RATE_VERTEX}};
   VkVertexInputAttributeDescription vattr[] = {
      {0, 0, VK_FORMAT_R16G16B16A16_UNORM, 0}, {1, 0, VK_FORMAT_R16G16B16A16_UNORM, 8}, {4, 1, VK_FORMAT_R32G32_SFLOAT, 0}};
   VkViewport vp = {0, 0, W, H, 0, 1}; VkRect2D sc = {{0, 0}, {W, H}};
   VkPipeline pipeline;
   double t_compile = now_ms();
   CHECK(vkCreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1, &(VkGraphicsPipelineCreateInfo){
      .sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO, .stageCount = fs ? 2 : 1,
      .pStages = (VkPipelineShaderStageCreateInfo[]){
         {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
          .stage = VK_SHADER_STAGE_VERTEX_BIT, .module = vs, .pName = "main"},
         {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
          .stage = VK_SHADER_STAGE_FRAGMENT_BIT, .module = fs, .pName = "main"}},
      .pVertexInputState = &(VkPipelineVertexInputStateCreateInfo){
         .sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,
         .vertexBindingDescriptionCount = 2, .pVertexBindingDescriptions = vbind,
         .vertexAttributeDescriptionCount = 3, .pVertexAttributeDescriptions = vattr},
      .pInputAssemblyState = &(VkPipelineInputAssemblyStateCreateInfo){
         .sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, .topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST},
      .pViewportState = &(VkPipelineViewportStateCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
         .viewportCount = 1, .pViewports = &vp, .scissorCount = 1, .pScissors = &sc},
      .pRasterizationState = &(VkPipelineRasterizationStateCreateInfo){
         .sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO, .polygonMode = VK_POLYGON_MODE_FILL,
         .cullMode = VK_CULL_MODE_BACK_BIT, .frontFace = VK_FRONT_FACE_COUNTER_CLOCKWISE, .lineWidth = 1},
      .pMultisampleState = &(VkPipelineMultisampleStateCreateInfo){
         .sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, .rasterizationSamples = 1},
      .pDepthStencilState = &(VkPipelineDepthStencilStateCreateInfo){
         .sType = VK_STRUCTURE_TYPE_PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO, .depthTestEnable = 1, .depthWriteEnable = 1,
         .depthCompareOp = VK_COMPARE_OP_GREATER_OR_EQUAL},
      .layout = layout, .renderPass = pass}, NULL, &pipeline));
   t_compile = now_ms() - t_compile;

   VkCommandPool cpool;
   CHECK(vkCreateCommandPool(dev, &(VkCommandPoolCreateInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
      .flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT}, NULL, &cpool));
   VkCommandBuffer cmd;
   CHECK(vkAllocateCommandBuffers(dev, &(VkCommandBufferAllocateInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
      .commandPool = cpool, .commandBufferCount = 1}, &cmd));
   VkFence fence;
   CHECK(vkCreateFence(dev, &(VkFenceCreateInfo){.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO}, NULL, &fence));

   const int static_pc = getenv("VSBENCH_STATIC_PC") != NULL;
   const int same_pc = getenv("VSBENCH_SAME_PC") != NULL;
   const unsigned pc_word = getenv("VSBENCH_UNUSED_PC") ? 1 : 0;
   const uint32_t voff_mod = getenv("VSBENCH_VOFF_MOD") ? atoi(getenv("VSBENCH_VOFF_MOD")) % 17 : 0;
   const uint32_t pc_mod = getenv("VSBENCH_PC_MOD") ? atoi(getenv("VSBENCH_PC_MOD")) : 4096;
   const uint32_t warm = frames / 4 + 5;
   double record = 0, total = 0, best = 1e9;
   struct rusage cpu_start, cpu_end;
   for (uint32_t frame = 0; frame < warm + frames; frame++) {
      if (frame == warm && getrusage(RUSAGE_SELF, &cpu_start)) {
         perror("getrusage");
         return 1;
      }
      double t0 = now_ms();
      CHECK(vkBeginCommandBuffer(cmd, &(VkCommandBufferBeginInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
         .flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT}));
      VkClearValue clear = {.depthStencil = {0, 0}};
      vkCmdBeginRenderPass(cmd, &(VkRenderPassBeginInfo){.sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
         .renderPass = pass, .framebuffer = fb, .renderArea = sc, .clearValueCount = 1, .pClearValues = &clear},
         VK_SUBPASS_CONTENTS_INLINE);
      vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline);
      vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 4, sets, 0, NULL);
      VkBuffer vbs[] = {vb0, vb1}; VkDeviceSize offs[] = {0, 0};
      vkCmdBindVertexBuffers(cmd, 0, 2, vbs, offs);
      vkCmdBindIndexBuffer(cmd, ib, 0, VK_INDEX_TYPE_UINT32);
      for (uint32_t d = 0; d < draws; d++) {
         uint32_t pc[4] = {0};
         pc[pc_word] = same_pc ? 0 : d % pc_mod;
         if (!static_pc || !d)
            vkCmdPushConstants(cmd, layout, VK_SHADER_STAGE_VERTEX_BIT, 0, 16, pc);
         vkCmdDrawIndexed(cmd, verts, instances, 0, voff_mod ? d % voff_mod : 0, 0);
      }
      vkCmdEndRenderPass(cmd);
      CHECK(vkEndCommandBuffer(cmd));
      double t1 = now_ms();
      CHECK(vkQueueSubmit(queue, 1, &(VkSubmitInfo){.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
         .commandBufferCount = 1, .pCommandBuffers = &cmd}, fence));
      CHECK(vkWaitForFences(dev, 1, &fence, VK_TRUE, UINT64_MAX));
      double t2 = now_ms();
      CHECK(vkResetFences(dev, 1, &fence));
      if (frame >= warm) { record += t1 - t0; total += t2 - t0; if (t2 - t0 < best) best = t2 - t0; }
   }
   if (getrusage(RUSAGE_SELF, &cpu_end)) {
      perror("getrusage");
      return 1;
   }
   double cpu_user = timeval_ms(cpu_end.ru_utime) - timeval_ms(cpu_start.ru_utime);
   double cpu_system = timeval_ms(cpu_end.ru_stime) - timeval_ms(cpu_start.ru_stime);
   const double shaded = (double)draws * instances * (unique - 16);
   printf("{\"driver\": \"%s\", \"draws\": %u, \"indices_per_draw\": %u, \"instances\": %u, \"reuse\": %u, "
          "\"frame_ms\": %.3f, \"best_ms\": %.3f, \"record_ms\": %.3f, \"ns_per_index\": %.3f, "
          "\"ns_per_unique_vertex\": %.3f, \"pipeline_ms\": %.1f, "
          "\"cpu_user_ms_per_frame\": %.3f, \"cpu_system_ms_per_frame\": %.3f}\n",
          drv.driverName, draws, verts, instances, reuse, total / frames, best, record / frames,
          (total - record) / frames * 1e6 / ((double)draws * instances * verts),
          (total - record) / frames * 1e6 / shaded, t_compile, cpu_user / frames, cpu_system / frames);
   return 0;
}
