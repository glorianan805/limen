/* SPDX-License-Identifier: MIT. Assisted-by: LLM.
 * Reuse the existing image/submit/reset fixture with eight distinct indirect
 * tessellated triangles. Check each triangle's position and colour, not just
 * a nonempty image. Batch 1 and 8 must render identical readbacks.
 */
#include <vulkan/vulkan.h>
#include <assert.h>
#include <unistd.h>
static VkResult test_device(VkPhysicalDevice, const VkDeviceCreateInfo *, const VkAllocationCallbacks *, VkDevice *);
static VkResult test_instance(const VkInstanceCreateInfo *, const VkAllocationCallbacks *, VkInstance *);
static VkResult test_layout(VkDevice, const VkPipelineLayoutCreateInfo *, const VkAllocationCallbacks *, VkPipelineLayout *);
static VkResult test_pass(VkDevice, const VkRenderPassCreateInfo *, const VkAllocationCallbacks *, VkRenderPass *);
static VkResult test_pipeline(VkDevice, VkPipelineCache, uint32_t, const VkGraphicsPipelineCreateInfo *, const VkAllocationCallbacks *, VkPipeline *);
static void test_draw(VkCommandBuffer, uint32_t, uint32_t, uint32_t, uint32_t);
static VkResult test_map(VkDevice, VkDeviceMemory, VkDeviceSize, VkDeviceSize, VkMemoryMapFlags, void **);
static void test_unmap(VkDevice, VkDeviceMemory);
static void test_destroy(VkDevice, const VkAllocationCallbacks *);
#define vkCreateDevice test_device
#define vkCreateInstance test_instance
#define vkCreatePipelineLayout test_layout
#define vkCreateRenderPass test_pass
#define vkCreateGraphicsPipelines test_pipeline
#define vkCmdDraw test_draw
#define vkMapMemory test_map
#define vkUnmapMemory test_unmap
#define vkDestroyDevice test_destroy
#define main image_fixture_main
#include "kosmickrisp_geometry_shader.c"
#undef main
#undef vkCreateDevice
#undef vkCreateInstance
#undef vkCreatePipelineLayout
#undef vkCreateRenderPass
#undef vkCreateGraphicsPipelines
#undef vkCmdDraw
#undef vkMapMemory
#undef vkUnmapMemory
#undef vkDestroyDevice
static VkDevice test_dev;
static VkPhysicalDevice test_phys;
static VkBuffer indirect;
static VkDeviceMemory indirect_mem, mapped_mem;
static void *readback_pixels;
static const char *tes_path;
static unsigned checked_images;
static unsigned draw_count = 8;
static VkPipeline producer;
static VkPipeline tess_test_game;
static VkPipelineLayout producer_layout;
static uint64_t indirect_address;
static const char *producer_path;
static bool counted;

static VkResult test_layout(VkDevice dev, const VkPipelineLayoutCreateInfo *info,
                            const VkAllocationCallbacks *alloc, VkPipelineLayout *out)
{
   VkPipelineLayoutCreateInfo copy = *info;
   VkPushConstantRange range = {.stageFlags=VK_SHADER_STAGE_VERTEX_BIT, .size=16};
   if (producer_path) { copy.pushConstantRangeCount=1; copy.pPushConstantRanges=&range; }
   VkResult r = vkCreatePipelineLayout(dev, &copy, alloc, out);
   producer_layout = *out;
   return r;
}

static VkResult test_pass(VkDevice dev, const VkRenderPassCreateInfo *info,
                          const VkAllocationCallbacks *alloc, VkRenderPass *out)
{
   if (!producer_path) return vkCreateRenderPass(dev, info, alloc, out);
   assert(info->dependencyCount == 1);
   VkSubpassDependency deps[2] = {info->pDependencies[0], {
      .srcSubpass=0, .dstSubpass=0,
      .srcStageMask=VK_PIPELINE_STAGE_VERTEX_SHADER_BIT,
      .dstStageMask=VK_PIPELINE_STAGE_DRAW_INDIRECT_BIT,
      .srcAccessMask=VK_ACCESS_SHADER_WRITE_BIT,
      .dstAccessMask=VK_ACCESS_INDIRECT_COMMAND_READ_BIT}};
   VkRenderPassCreateInfo copy = *info;
   copy.dependencyCount=2; copy.pDependencies=deps;
   return vkCreateRenderPass(dev, &copy, alloc, out);
}

static VkResult test_instance(const VkInstanceCreateInfo *info,
                              const VkAllocationCallbacks *alloc, VkInstance *out)
{
   VkInstanceCreateInfo copy = *info;
   VkApplicationInfo app = *info->pApplicationInfo;
   app.pApplicationName = "limen-tess-encoders-probe";
   copy.pApplicationInfo = &app;
   return vkCreateInstance(&copy, alloc, out);
}

static VkResult test_device(VkPhysicalDevice phys, const VkDeviceCreateInfo *info,
                           const VkAllocationCallbacks *alloc, VkDevice *out)
{
   VkDeviceCreateInfo copy = *info;
   VkPhysicalDeviceFeatures features = *info->pEnabledFeatures;
   features.tessellationShader = features.multiDrawIndirect = features.drawIndirectFirstInstance = VK_TRUE;
   copy.pEnabledFeatures = &features;
   VkPhysicalDeviceVulkan12Features v12 = {.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,
      .pNext=(void *)copy.pNext, .bufferDeviceAddress=VK_TRUE, .drawIndirectCount=VK_TRUE};
   VkPhysicalDeviceVulkan11Features v11 = {.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES,
      .pNext=(void *)copy.pNext, .shaderDrawParameters=VK_TRUE};
   if (producer_path) {
      features.vertexPipelineStoresAndAtomics=features.shaderInt64=VK_TRUE;
      v12.pNext=&v11;
      copy.pNext=&v12;
   }
   VkResult r = vkCreateDevice(phys, &copy, alloc, out);
   test_dev = *out; test_phys = phys;
   return r;
}

static VkResult test_pipeline(VkDevice dev, VkPipelineCache cache, uint32_t count,
                             const VkGraphicsPipelineCreateInfo *info,
                             const VkAllocationCallbacks *alloc, VkPipeline *out)
{
   assert(count == 1 && info->stageCount == 3);
   VkShaderModule tes = load_shader(dev, tes_path);
   assert(tes);
   VkPipelineShaderStageCreateInfo stages[4] = {info->pStages[0], info->pStages[1], info->pStages[1], info->pStages[2]};
   stages[1].stage = VK_SHADER_STAGE_TESSELLATION_CONTROL_BIT;
   stages[2].stage = VK_SHADER_STAGE_TESSELLATION_EVALUATION_BIT;
   stages[2].module = tes;
   VkGraphicsPipelineCreateInfo copy = *info;
   VkPipelineInputAssemblyStateCreateInfo ia = *info->pInputAssemblyState;
   ia.topology = VK_PRIMITIVE_TOPOLOGY_PATCH_LIST;
   VkPipelineTessellationStateCreateInfo ts = {
      .sType = VK_STRUCTURE_TYPE_PIPELINE_TESSELLATION_STATE_CREATE_INFO, .patchControlPoints = 3};
   copy.pStages = stages; copy.stageCount = 4;
   copy.pInputAssemblyState = &ia; copy.pTessellationState = &ts;
   VkResult r = vkCreateGraphicsPipelines(dev, cache, 1, &copy, alloc, out);
   tess_test_game = *out;
   if (r == VK_SUCCESS && producer_path) {
      VkShaderModule module=load_shader(dev, producer_path);
      assert(module);
      VkPipelineShaderStageCreateInfo stage={.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
         .stage=VK_SHADER_STAGE_VERTEX_BIT, .module=module, .pName="main"};
      VkPipelineRasterizationStateCreateInfo rs=*copy.pRasterizationState;
      rs.rasterizerDiscardEnable=VK_TRUE;
      ia.topology=VK_PRIMITIVE_TOPOLOGY_POINT_LIST;
      copy.stageCount=1; copy.pStages=&stage; copy.pTessellationState=NULL;
      copy.pRasterizationState=&rs;
      r=vkCreateGraphicsPipelines(dev, cache, 1, &copy, alloc, &producer);
      vkDestroyShaderModule(dev, module, NULL);
   }
   vkDestroyShaderModule(dev, tes, NULL);
   return r;
}

static void test_draw(VkCommandBuffer cmd, uint32_t vertices, uint32_t instances,
                      uint32_t first, uint32_t base)
{
   (void)vertices; (void)instances; (void)first; (void)base;
   if (!indirect) {
      VkBufferCreateInfo bi = {.sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
         .size=draw_count*sizeof(VkDrawIndirectCommand)+4, .usage=VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT};
      if (producer_path) bi.usage |= VK_BUFFER_USAGE_STORAGE_BUFFER_BIT|VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT;
      assert(vkCreateBuffer(test_dev, &bi, NULL, &indirect) == VK_SUCCESS);
      VkMemoryRequirements req; vkGetBufferMemoryRequirements(test_dev, indirect, &req);
      VkMemoryAllocateInfo ai = {.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
         .allocationSize=req.size, .memoryTypeIndex=memory_type(test_phys, req.memoryTypeBits,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT|VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)};
      assert(ai.memoryTypeIndex != UINT32_MAX);
      VkMemoryAllocateFlagsInfo flags={.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_FLAGS_INFO,
         .flags=VK_MEMORY_ALLOCATE_DEVICE_ADDRESS_BIT};
      if (producer_path) ai.pNext=&flags;
      assert(vkAllocateMemory(test_dev, &ai, NULL, &indirect_mem) == VK_SUCCESS);
      assert(vkBindBufferMemory(test_dev, indirect, indirect_mem, 0) == VK_SUCCESS);
      VkDrawIndirectCommand *draws;
      assert(vkMapMemory(test_dev, indirect_mem, 0, bi.size, 0, (void **)&draws) == VK_SUCCESS);
      for (unsigned i=0; i<draw_count; i++) draws[i]=(VkDrawIndirectCommand){3, 1, 0, i%8};
      if (producer_path) memset(draws,0,(size_t)bi.size);
      vkUnmapMemory(test_dev, indirect_mem);
      if (producer_path) {
         VkBufferDeviceAddressInfo address={.sType=VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO, .buffer=indirect};
         indirect_address=vkGetBufferDeviceAddress(test_dev,&address);
         assert(indirect_address);
      }
   }
   const char *delay = getenv("LIMEN_TESS_TEST_DELAY_US");
   if (delay) usleep((useconds_t)strtoul(delay, NULL, 10));
   if (producer_path) {
      uint32_t config[4]={(uint32_t)indirect_address,(uint32_t)(indirect_address>>32),draw_count,draw_count-1};
      vkCmdBindPipeline(cmd,VK_PIPELINE_BIND_POINT_GRAPHICS,producer);
      vkCmdPushConstants(cmd,producer_layout,VK_SHADER_STAGE_VERTEX_BIT,0,sizeof(config),config);
      vkCmdDraw(cmd,1,1,0,0);
      VkMemoryBarrier barrier={.sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,
         .srcAccessMask=VK_ACCESS_SHADER_WRITE_BIT,.dstAccessMask=VK_ACCESS_INDIRECT_COMMAND_READ_BIT};
      vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_VERTEX_SHADER_BIT,VK_PIPELINE_STAGE_DRAW_INDIRECT_BIT,
         0,1,&barrier,0,NULL,0,NULL);
      vkCmdBindPipeline(cmd,VK_PIPELINE_BIND_POINT_GRAPHICS,tess_test_game);
   }
   if (counted)
      vkCmdDrawIndirectCount(cmd,indirect,0,indirect,draw_count*sizeof(VkDrawIndirectCommand),draw_count,sizeof(VkDrawIndirectCommand));
   else
      vkCmdDrawIndirect(cmd, indirect, 0, draw_count, sizeof(VkDrawIndirectCommand));
}

static VkResult test_map(VkDevice dev, VkDeviceMemory mem, VkDeviceSize off,
                         VkDeviceSize size, VkMemoryMapFlags flags, void **out)
{
   VkResult r = vkMapMemory(dev, mem, off, size, flags, out);
   if (r == VK_SUCCESS && size == IMAGE_BYTES) { mapped_mem=mem; readback_pixels=*out; }
   return r;
}

static void test_unmap(VkDevice dev, VkDeviceMemory mem)
{
   if (mem == mapped_mem && readback_pixels) {
      const uint8_t *pixels=readback_pixels;
      for (unsigned i=0; i<8; i++) {
         const uint8_t *pixel=pixels+(32*64+4+i*8)*4;
         int red=(int)((i+1)*255.0/8.0+0.5);
         if (counted) {
            unsigned last=draw_count-2;
            unsigned draw=last-((last+8-i)%8);
            red=(int)((draw+1)*255.0/64.0+0.5);
         }
         if (abs((int)pixel[0]-red)>1 || pixel[1]!=255 || pixel[2]!=0 || pixel[3]!=255) {
            fprintf(stderr,"TESS_BATCH_PIXEL_FAIL:draw=%u:actual=%u,%u,%u,%u:expected=%d,255,0,255\n",
               i,pixel[0],pixel[1],pixel[2],pixel[3],red); abort();
         }
      }
      checked_images++; readback_pixels=NULL;
   }
   vkUnmapMemory(dev, mem);
}

static void test_destroy(VkDevice dev, const VkAllocationCallbacks *alloc)
{
   if (getenv("LIMEN_TESS_TEST_ENCODERS")) {
      VkCommandPoolCreateInfo pi = {.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
      VkCommandPool pool;
      assert(vkCreateCommandPool(dev, &pi, NULL, &pool) == VK_SUCCESS);
      VkCommandBufferAllocateInfo ai = {.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
         .commandPool=pool, .level=VK_COMMAND_BUFFER_LEVEL_PRIMARY, .commandBufferCount=1};
      VkCommandBuffer cmd;
      assert(vkAllocateCommandBuffers(dev, &ai, &cmd) == VK_SUCCESS);
      VkCommandBufferBeginInfo bi = {.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
      assert(vkBeginCommandBuffer(cmd, &bi) == VK_SUCCESS);
      /* Flush the driver's five-second counter window after all image work. */
      sleep(6);
      assert(vkEndCommandBuffer(cmd) == VK_SUCCESS);
      vkDestroyCommandPool(dev, pool, NULL);
   }
   if (indirect) vkDestroyBuffer(dev,indirect,NULL);
   if (indirect_mem) vkFreeMemory(dev,indirect_mem,NULL);
   if (producer) vkDestroyPipeline(dev,producer,NULL);
   vkDestroyDevice(dev,alloc);
}

int main(int argc, char **argv)
{
   if (argc!=5) return 2;
   producer_path=getenv("LIMEN_TESS_TEST_PRODUCER_SPV");
   counted=getenv("LIMEN_TESS_TEST_COUNTED")!=NULL;
   if (counted && !producer_path) return 2;
   const char *draws = getenv("LIMEN_TESS_TEST_DRAWS");
   if (draws) {
      char *end;
      unsigned long parsed = strtoul(draws, &end, 10);
      if (*end || parsed < 8 || parsed > 64 || parsed%8) return 2;
      draw_count = (unsigned)parsed;
   }
   tes_path=argv[3];
   char *args[]={argv[0],argv[1],argv[2],argv[4],"triangles","3","1"};
   int r=image_fixture_main(7,args);
   if (!r) printf("TESS_BATCH_PASS:images=%u:triangles-per-image=8:draws-per-image=%u:checked-components=%u\n",checked_images,draw_count,checked_images*32);
   return r;
}
