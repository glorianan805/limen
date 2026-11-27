/* Plain min/max reduction samplers created after the pipeline that samples
 * through them: weighted average first, then MIN and MAX samplers (clamp to
 * edge and opaque-black border), then weighted average again. A CPU oracle
 * checks every result. With LIMEN_KK_GPU_FAMILY=8 on newer hardware this
 * exercises the software reduction an M1/M2 uses; without it, the hardware
 * reduction modes check the oracle itself.
 * usage: msc_software_reduction shader.spv   (TEST_NO_CUSTOM_BORDER=1 leaves
 * customBorderColors disabled)
 * Assisted-by: LLM. SPDX-License-Identifier: MIT */
#include <vulkan/vulkan.h>
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(x) do { VkResult r_ = (x); if (r_) { fprintf(stderr, "%s: %d line=%u\n", #x, r_, __LINE__); return 2; } } while (0)
#define REQUIRE(x) do { if (!(x)) { fprintf(stderr, "failed %s line=%u\n", #x, __LINE__); return 2; } } while (0)
#define SIZE 4
#define RESULTS 16

enum mode { AVERAGE, MINIMUM, MAXIMUM };

static void texel(int x, int y, float out[4])
{
   out[0] = (float)((x * 7 + y * 13) % 16 + 1);
   out[1] = -out[0];
   out[2] = (float)x;
   out[3] = (float)y * 0.5f;
}

/* One bilinear footprint: texels (bx, by)..(bx+1, by+1), weight of the high
 * texel fx/fy; coordinates outside the image read opaque black when
 * `border`, else clamp to the edge. */
static void expect(enum mode mode, int bx, int by, float fx, float fy, int border, float out[4])
{
   for (int c = 0; c < 4; c++)
      out[c] = mode == AVERAGE ? 0.0f : mode == MINIMUM ? INFINITY : -INFINITY;
   for (int j = 0; j < 2; j++) {
      for (int i = 0; i < 2; i++) {
         int x = bx + i, y = by + j;
         float value[4] = {0.0f, 0.0f, 0.0f, 1.0f};
         if (x >= 0 && x < SIZE && y >= 0 && y < SIZE) {
            texel(x, y, value);
         } else if (!border) {
            texel(x < 0 ? 0 : x >= SIZE ? SIZE - 1 : x, y < 0 ? 0 : y >= SIZE ? SIZE - 1 : y, value);
         }
         float weight = (i ? fx : 1.0f - fx) * (j ? fy : 1.0f - fy);
         for (int c = 0; c < 4; c++) {
            if (mode == AVERAGE) out[c] += weight * value[c];
            else if (mode == MINIMUM) out[c] = fminf(out[c], value[c]);
            else out[c] = fmaxf(out[c], value[c]);
         }
      }
   }
}

static int buffer(VkPhysicalDevice physical, VkDevice device, VkDeviceSize size,
                  VkBufferUsageFlags usage, VkBuffer *out, VkDeviceMemory *memory, void **map)
{
   VkBufferCreateInfo info = {.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .size = size, .usage = usage};
   CHECK(vkCreateBuffer(device, &info, 0, out));
   VkMemoryRequirements req;
   vkGetBufferMemoryRequirements(device, *out, &req);
   VkPhysicalDeviceMemoryProperties props;
   vkGetPhysicalDeviceMemoryProperties(physical, &props);
   const VkMemoryPropertyFlags want = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
   uint32_t i = 0;
   for (; i < props.memoryTypeCount; i++)
      if ((req.memoryTypeBits & (1u << i)) && (props.memoryTypes[i].propertyFlags & want) == want) break;
   REQUIRE(i < props.memoryTypeCount);
   VkMemoryAllocateInfo alloc = {.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                                 .allocationSize = req.size, .memoryTypeIndex = i};
   CHECK(vkAllocateMemory(device, &alloc, 0, memory));
   CHECK(vkBindBufferMemory(device, *out, *memory, 0));
   CHECK(vkMapMemory(device, *memory, 0, VK_WHOLE_SIZE, 0, map));
   return 0;
}

static int submit(VkDevice device, VkQueue queue, VkCommandBuffer cmd)
{
   CHECK(vkEndCommandBuffer(cmd));
   VkSubmitInfo info = {.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &cmd};
   VkFenceCreateInfo fence_info = {.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
   VkFence fence;
   CHECK(vkCreateFence(device, &fence_info, 0, &fence));
   CHECK(vkQueueSubmit(queue, 1, &info, fence));
   CHECK(vkWaitForFences(device, 1, &fence, VK_TRUE, UINT64_C(20000000000)));
   vkDestroyFence(device, fence, 0);
   return 0;
}

int main(int argc, char **argv)
{
   if (argc != 2) return 2;
   const int no_border_feature = getenv("TEST_NO_CUSTOM_BORDER") != NULL;
   VkApplicationInfo app = {.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO, .apiVersion = VK_API_VERSION_1_3};
   const char *portability = VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
   VkInstanceCreateInfo instance_info = {.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo = &app,
      .flags = VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR, .enabledExtensionCount = 1,
      .ppEnabledExtensionNames = &portability};
   VkInstance instance;
   CHECK(vkCreateInstance(&instance_info, 0, &instance));
   uint32_t count = 1;
   VkPhysicalDevice physical;
   CHECK(vkEnumeratePhysicalDevices(instance, &count, &physical));
   REQUIRE(count == 1);
   VkPhysicalDeviceDriverProperties driver = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
   VkPhysicalDeviceProperties2 props = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext = &driver};
   vkGetPhysicalDeviceProperties2(physical, &props);
   fprintf(stderr, "driverID=%u driverName=%s\n", driver.driverID, driver.driverName);
   REQUIRE(driver.driverID == VK_DRIVER_ID_MESA_KOSMICKRISP);

   VkPhysicalDeviceCustomBorderColorFeaturesEXT border = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_CUSTOM_BORDER_COLOR_FEATURES_EXT};
   VkPhysicalDeviceVulkan12Features vulkan12 = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES, .pNext = &border};
   VkPhysicalDeviceFeatures2 features = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, .pNext = &vulkan12};
   vkGetPhysicalDeviceFeatures2(physical, &features);
   REQUIRE(vulkan12.samplerFilterMinmax);
   const int custom_border = border.customBorderColors && !no_border_feature;
   border = (VkPhysicalDeviceCustomBorderColorFeaturesEXT){
      .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_CUSTOM_BORDER_COLOR_FEATURES_EXT,
      .customBorderColors = VK_TRUE, .customBorderColorWithoutFormat = border.customBorderColorWithoutFormat};
   vulkan12 = (VkPhysicalDeviceVulkan12Features){.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,
      .pNext = custom_border ? &border : NULL, .samplerFilterMinmax = VK_TRUE};
   fprintf(stderr, "MSC_SOFTWARE_REDUCTION_FEATURES samplerFilterMinmax=1 customBorderColors=%d\n", custom_border);

   uint32_t family_count = 0;
   vkGetPhysicalDeviceQueueFamilyProperties(physical, &family_count, 0);
   VkQueueFamilyProperties families[8];
   if (family_count > 8) family_count = 8;
   vkGetPhysicalDeviceQueueFamilyProperties(physical, &family_count, families);
   uint32_t family = 0;
   for (; family < family_count; family++)
      if (families[family].queueFlags & VK_QUEUE_COMPUTE_BIT) break;
   REQUIRE(family < family_count);
   float priority = 1.0f;
   VkDeviceQueueCreateInfo queue_info = {.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
      .queueFamilyIndex = family, .queueCount = 1, .pQueuePriorities = &priority};
   const char *extensions[] = {VK_EXT_CUSTOM_BORDER_COLOR_EXTENSION_NAME};
   VkDeviceCreateInfo device_info = {.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .pNext = &vulkan12,
      .queueCreateInfoCount = 1, .pQueueCreateInfos = &queue_info,
      .enabledExtensionCount = custom_border ? 1 : 0, .ppEnabledExtensionNames = extensions};
   VkDevice device;
   CHECK(vkCreateDevice(physical, &device_info, 0, &device));
   VkQueue queue;
   vkGetDeviceQueue(device, family, 0, &queue);

   const VkFormat format = VK_FORMAT_R32G32B32A32_SFLOAT;
   VkFormatProperties format_props;
   vkGetPhysicalDeviceFormatProperties(physical, format, &format_props);
   const VkFormatFeatureFlags needed = VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT | VK_FORMAT_FEATURE_TRANSFER_DST_BIT |
      VK_FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_LINEAR_BIT | VK_FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_MINMAX_BIT;
   REQUIRE((format_props.optimalTilingFeatures & needed) == needed);

   VkBuffer upload, output;
   VkDeviceMemory upload_memory, output_memory;
   void *upload_map, *output_map;
   if (buffer(physical, device, SIZE * SIZE * 16, VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &upload, &upload_memory, &upload_map) ||
       buffer(physical, device, RESULTS * 16, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, &output, &output_memory, &output_map))
      return 2;
   float *texels = upload_map, *results = output_map;
   for (int y = 0; y < SIZE; y++)
      for (int x = 0; x < SIZE; x++)
         texel(x, y, &texels[(y * SIZE + x) * 4]);

   VkImageCreateInfo image_info = {.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO, .imageType = VK_IMAGE_TYPE_2D,
      .format = format, .extent = {SIZE, SIZE, 1}, .mipLevels = 1, .arrayLayers = 1, .samples = VK_SAMPLE_COUNT_1_BIT,
      .tiling = VK_IMAGE_TILING_OPTIMAL, .usage = VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_SAMPLED_BIT};
   VkImage image;
   CHECK(vkCreateImage(device, &image_info, 0, &image));
   VkMemoryRequirements req;
   vkGetImageMemoryRequirements(device, image, &req);
   VkPhysicalDeviceMemoryProperties memory_props;
   vkGetPhysicalDeviceMemoryProperties(physical, &memory_props);
   uint32_t type = 0;
   for (; type < memory_props.memoryTypeCount; type++)
      if (req.memoryTypeBits & (1u << type)) break;
   REQUIRE(type < memory_props.memoryTypeCount);
   VkMemoryAllocateInfo alloc = {.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, .allocationSize = req.size, .memoryTypeIndex = type};
   VkDeviceMemory image_memory;
   CHECK(vkAllocateMemory(device, &alloc, 0, &image_memory));
   CHECK(vkBindImageMemory(device, image, image_memory, 0));
   VkImageViewCreateInfo view_info = {.sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, .image = image,
      .viewType = VK_IMAGE_VIEW_TYPE_2D, .format = format, .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
   VkImageView view;
   CHECK(vkCreateImageView(device, &view_info, 0, &view));

   VkCommandPoolCreateInfo pool_info = {.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, .queueFamilyIndex = family};
   VkCommandPool pool;
   CHECK(vkCreateCommandPool(device, &pool_info, 0, &pool));
   VkCommandBufferAllocateInfo cmd_info = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, .commandPool = pool,
      .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY, .commandBufferCount = 1};
   VkCommandBufferBeginInfo begin = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
   VkCommandBuffer cmd;
   CHECK(vkAllocateCommandBuffers(device, &cmd_info, &cmd));
   CHECK(vkBeginCommandBuffer(cmd, &begin));
   VkImageMemoryBarrier barrier = {.sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, .dstAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
      .oldLayout = VK_IMAGE_LAYOUT_UNDEFINED, .newLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
      .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED, .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
      .image = image, .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
   vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, 0, 0, 0, 1, &barrier);
   VkBufferImageCopy copy = {.imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1}, .imageExtent = {SIZE, SIZE, 1}};
   vkCmdCopyBufferToImage(cmd, upload, image, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &copy);
   barrier.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT;
   barrier.dstAccessMask = VK_ACCESS_SHADER_READ_BIT;
   barrier.oldLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;
   barrier.newLayout = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL;
   vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, 0, 0, 0, 0, 0, 1, &barrier);
   if (submit(device, queue, cmd)) return 2;

   VkDescriptorSetLayoutBinding bindings[2] = {
      {0, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, VK_SHADER_STAGE_COMPUTE_BIT, 0},
      {1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT, 0}};
   VkDescriptorSetLayoutCreateInfo layout_info = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
      .bindingCount = 2, .pBindings = bindings};
   VkDescriptorSetLayout set_layout;
   CHECK(vkCreateDescriptorSetLayout(device, &layout_info, 0, &set_layout));
   VkPipelineLayoutCreateInfo pipeline_layout_info = {.sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
      .setLayoutCount = 1, .pSetLayouts = &set_layout};
   VkPipelineLayout pipeline_layout;
   CHECK(vkCreatePipelineLayout(device, &pipeline_layout_info, 0, &pipeline_layout));
   VkDescriptorPoolSize sizes[2] = {{VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1}, {VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1}};
   VkDescriptorPoolCreateInfo descriptor_pool_info = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
      .maxSets = 1, .poolSizeCount = 2, .pPoolSizes = sizes};
   VkDescriptorPool descriptor_pool;
   CHECK(vkCreateDescriptorPool(device, &descriptor_pool_info, 0, &descriptor_pool));
   VkDescriptorSetAllocateInfo set_info = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
      .descriptorPool = descriptor_pool, .descriptorSetCount = 1, .pSetLayouts = &set_layout};
   VkDescriptorSet set;
   CHECK(vkAllocateDescriptorSets(device, &set_info, &set));

   FILE *file = fopen(argv[1], "rb");
   REQUIRE(file);
   REQUIRE(!fseek(file, 0, SEEK_END));
   long bytes = ftell(file);
   rewind(file);
   REQUIRE(bytes > 0 && bytes % 4 == 0);
   uint32_t *code = malloc((size_t)bytes);
   REQUIRE(code && fread(code, 1, (size_t)bytes, file) == (size_t)bytes);
   fclose(file);
   VkShaderModuleCreateInfo module_info = {.sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO, .codeSize = (size_t)bytes, .pCode = code};
   VkShaderModule module;
   CHECK(vkCreateShaderModule(device, &module_info, 0, &module));
   free(code);
   VkComputePipelineCreateInfo pipeline_info = {.sType = VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, .layout = pipeline_layout,
      .stage = {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_COMPUTE_BIT,
                .module = module, .pName = "main"}};
   VkPipeline pipeline;
   CHECK(vkCreateComputePipelines(device, VK_NULL_HANDLE, 1, &pipeline_info, 0, &pipeline));
   CHECK(vkDeviceWaitIdle(device));

   /* phase: sampler mode, border addressing, created before or after the first dispatch. */
   static const struct { const char *name; enum mode mode; int border; } phases[] = {
      {"average-before", AVERAGE, 0}, {"min-late", MINIMUM, 0}, {"max-late", MAXIMUM, 0},
      {"min-border-late", MINIMUM, 1}, {"max-border-late", MAXIMUM, 1}, {"average-after", AVERAGE, 0},
   };
   unsigned mismatches = 0, checked = 0;
   VkSampler samplers[6];
   for (unsigned phase = 0; phase < 6; phase++) {
      VkSamplerReductionModeCreateInfo reduction = {.sType = VK_STRUCTURE_TYPE_SAMPLER_REDUCTION_MODE_CREATE_INFO,
         .reductionMode = phases[phase].mode == MINIMUM ? VK_SAMPLER_REDUCTION_MODE_MIN :
                          phases[phase].mode == MAXIMUM ? VK_SAMPLER_REDUCTION_MODE_MAX :
                          VK_SAMPLER_REDUCTION_MODE_WEIGHTED_AVERAGE};
      const VkSamplerAddressMode address = phases[phase].border ?
         VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_BORDER : VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
      VkSamplerCreateInfo sampler_info = {.sType = VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO, .pNext = &reduction,
         .magFilter = VK_FILTER_LINEAR, .minFilter = VK_FILTER_LINEAR, .mipmapMode = VK_SAMPLER_MIPMAP_MODE_NEAREST,
         .addressModeU = address, .addressModeV = address, .addressModeW = address,
         .borderColor = VK_BORDER_COLOR_FLOAT_OPAQUE_BLACK};
      fprintf(stderr, "MSC_SOFTWARE_REDUCTION_PHASE begin=%s\n", phases[phase].name);
      CHECK(vkCreateSampler(device, &sampler_info, 0, &samplers[phase]));
      VkDescriptorImageInfo image_write = {samplers[phase], view, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
      VkDescriptorBufferInfo buffer_write = {output, 0, RESULTS * 16};
      VkWriteDescriptorSet writes[2] = {
         {.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, .dstSet = set, .dstBinding = 0, .descriptorCount = 1,
          .descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, .pImageInfo = &image_write},
         {.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, .dstSet = set, .dstBinding = 1, .descriptorCount = 1,
          .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .pBufferInfo = &buffer_write}};
      vkUpdateDescriptorSets(device, 2, writes, 0, 0);
      for (unsigned i = 0; i < RESULTS * 4; i++) results[i] = -777.0f;
      CHECK(vkAllocateCommandBuffers(device, &cmd_info, &cmd));
      CHECK(vkBeginCommandBuffer(cmd, &begin));
      vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline);
      vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline_layout, 0, 1, &set, 0, 0);
      vkCmdDispatch(cmd, 1, 1, 1);
      if (submit(device, queue, cmd)) return 2;

      const float tolerance = phases[phase].mode == AVERAGE ? 0.1f : 0.0f;
      for (unsigned index = 0; index < 10; index++) {
         float want[4];
         if (index < 9)
            expect(phases[phase].mode, (int)(index % 3), (int)(index / 3), 0.75f, 0.75f, phases[phase].border, want);
         else /* uv 0.05: unnormalized 0.2, so texels -1 and 0 with the high weight 0.7 */
            expect(phases[phase].mode, -1, -1, 0.7f, 0.7f, phases[phase].border, want);
         for (unsigned c = 0; c < 4; c++) {
            float got = results[index * 4 + c];
            checked++;
            if (!(fabsf(got - want[c]) <= tolerance)) {
               mismatches++;
               printf("{\"kind\":\"mismatch\",\"phase\":\"%s\",\"index\":%u,\"component\":%u,\"got\":%g,\"want\":%g}\n",
                      phases[phase].name, index, c, got, want[c]);
            }
         }
      }
      if (results[10 * 4] != 12345.0f) mismatches++;
      fprintf(stderr, "MSC_SOFTWARE_REDUCTION_PHASE end=%s mismatches=%u\n", phases[phase].name, mismatches);
   }
   printf("{\"kind\":\"summary\",\"checked\":%u,\"mismatches\":%u,\"customBorderColors\":%d}\n",
          checked, mismatches, custom_border);
   CHECK(vkDeviceWaitIdle(device));
   for (unsigned i = 0; i < 6; i++) vkDestroySampler(device, samplers[i], 0);
   vkDestroyPipeline(device, pipeline, 0);
   vkDestroyShaderModule(device, module, 0);
   vkDestroyDescriptorPool(device, descriptor_pool, 0);
   vkDestroyPipelineLayout(device, pipeline_layout, 0);
   vkDestroyDescriptorSetLayout(device, set_layout, 0);
   vkDestroyImageView(device, view, 0);
   vkDestroyImage(device, image, 0);
   vkFreeMemory(device, image_memory, 0);
   vkDestroyBuffer(device, upload, 0);
   vkDestroyBuffer(device, output, 0);
   vkFreeMemory(device, upload_memory, 0);
   vkFreeMemory(device, output_memory, 0);
   vkDestroyCommandPool(device, pool, 0);
   vkDestroyDevice(device, 0);
   vkDestroyInstance(instance, 0);
   return mismatches ? 1 : 0;
}
