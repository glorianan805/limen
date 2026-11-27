#include <vulkan/vulkan.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(x) do { VkResult r = (x); if (r != VK_SUCCESS) { \
   fprintf(stderr, "%s: %d\n", #x, r); exit(2); } } while (0)
enum { LANES = 64, TARGET_BYTES = 4096, OUTPUT_BYTES = 4096, GUARD = 0xa5a5a5a5u };

struct buffer {
   VkBuffer handle;
   VkDeviceMemory memory;
   VkDeviceAddress address;
   uint8_t *mapped;
   VkDeviceSize size;
};
static VkPhysicalDevice physical;
static VkDevice device;

static struct buffer
make_buffer(VkDeviceSize size)
{
   struct buffer b = {.size = size};
   VkBufferCreateInfo ci = {.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
      .size = size, .usage = VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT |
                             VK_BUFFER_USAGE_STORAGE_BUFFER_BIT};
   CHECK(vkCreateBuffer(device, &ci, NULL, &b.handle));
   VkMemoryRequirements req;
   vkGetBufferMemoryRequirements(device, b.handle, &req);
   VkPhysicalDeviceMemoryProperties props;
   vkGetPhysicalDeviceMemoryProperties(physical, &props);
   unsigned type = 0;
   for (; type < props.memoryTypeCount; type++)
      if ((req.memoryTypeBits & (1u << type)) &&
          (props.memoryTypes[type].propertyFlags & 6u) == 6u) break;
   if (type == props.memoryTypeCount) exit(2);
   VkMemoryAllocateFlagsInfo flags = {.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_FLAGS_INFO,
      .flags = VK_MEMORY_ALLOCATE_DEVICE_ADDRESS_BIT};
   VkMemoryAllocateInfo ai = {.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
      .pNext = &flags, .allocationSize = req.size, .memoryTypeIndex = type};
   CHECK(vkAllocateMemory(device, &ai, NULL, &b.memory));
   CHECK(vkBindBufferMemory(device, b.handle, b.memory, 0));
   CHECK(vkMapMemory(device, b.memory, 0, VK_WHOLE_SIZE, 0, (void **)&b.mapped));
   VkBufferDeviceAddressInfo address = {.sType = VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO,
      .buffer = b.handle};
   b.address = vkGetBufferDeviceAddress(device, &address);
   if (!b.address) exit(2);
   memset(b.mapped, 0xa5, (size_t)size);
   return b;
}

static VkBuffer
make_alias(struct buffer *owner, VkDeviceSize offset, VkDeviceSize size)
{
   VkBuffer result;
   VkBufferCreateInfo ci = {.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
      .size = size, .usage = VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT |
                             VK_BUFFER_USAGE_STORAGE_BUFFER_BIT};
   CHECK(vkCreateBuffer(device, &ci, NULL, &result));
   VkMemoryRequirements req;
   vkGetBufferMemoryRequirements(device, result, &req);
   if (offset % req.alignment || offset + req.size > owner->size) exit(2);
   CHECK(vkBindBufferMemory(device, result, owner->memory, offset));
   VkBufferDeviceAddressInfo ai = {.sType = VK_STRUCTURE_TYPE_BUFFER_DEVICE_ADDRESS_INFO,
      .buffer = result};
   fprintf(stderr, "alias offset=%llu size=%llu address=%llx owner=%llx\n",
      (unsigned long long)offset, (unsigned long long)size,
      (unsigned long long)vkGetBufferDeviceAddress(device, &ai),
      (unsigned long long)owner->address);
   return result;
}

static void
destroy_buffer(struct buffer *b)
{
   vkUnmapMemory(device, b->memory);
   vkDestroyBuffer(device, b->handle, NULL);
   vkFreeMemory(device, b->memory, NULL);
}

static VkShaderModule
shader(const char *path)
{
   FILE *f = fopen(path, "rb");
   if (!f) exit(2);
   fseek(f, 0, SEEK_END);
   long size = ftell(f);
   rewind(f);
   if (size < 20 || size % 4) exit(2);
   uint32_t *code = malloc((size_t)size);
   if (!code || fread(code, 1, (size_t)size, f) != (size_t)size) exit(2);
   fclose(f);
   VkShaderModuleCreateInfo ci = {.sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
      .codeSize = (size_t)size, .pCode = code};
   VkShaderModule module;
   CHECK(vkCreateShaderModule(device, &ci, NULL, &module));
   free(code);
   return module;
}

int
main(int argc, char **argv)
{
   if (argc < 2 || argc > 4) return 2;
   unsigned creation_only = 0, memory_model = 0;
   for (int i = 2; i < argc; i++) {
      if (!strcmp(argv[i], "--create-only")) creation_only = 1;
      else if (!strcmp(argv[i], "--memory-model")) memory_model = 1;
      else return 2;
   }
   VkApplicationInfo app = {.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
      .apiVersion = VK_API_VERSION_1_3};
   const char *extension = VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
   VkInstanceCreateInfo ici = {.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
      .flags = VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,
      .pApplicationInfo = &app, .enabledExtensionCount = 1,
      .ppEnabledExtensionNames = &extension};
   VkInstance instance;
   CHECK(vkCreateInstance(&ici, NULL, &instance));
   uint32_t count = 1;
   CHECK(vkEnumeratePhysicalDevices(instance, &count, &physical));
   if (count != 1) return 2;
   VkPhysicalDeviceDriverProperties driver = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
   VkPhysicalDeviceProperties2 properties = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
      .pNext = &driver};
   vkGetPhysicalDeviceProperties2(physical, &properties);
   fprintf(stderr, "driverID=%u driverName=%s\n", driver.driverID, driver.driverName);
   if (driver.driverID != VK_DRIVER_ID_MESA_KOSMICKRISP) return 2;
   VkPhysicalDeviceVulkan12Features f12 = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES};
   VkPhysicalDeviceFeatures2 features = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
      .pNext = &f12};
   vkGetPhysicalDeviceFeatures2(physical, &features);
   if (!features.features.shaderInt64 || !f12.bufferDeviceAddress ||
       (memory_model && (!f12.vulkanMemoryModel || !f12.vulkanMemoryModelDeviceScope))) return 2;
   features.features = (VkPhysicalDeviceFeatures){.shaderInt64 = VK_TRUE};
   f12 = (VkPhysicalDeviceVulkan12Features){
      .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,
      .bufferDeviceAddress = VK_TRUE, .vulkanMemoryModel = memory_model,
      .vulkanMemoryModelDeviceScope = memory_model};
   fprintf(stderr, "feature_profile=explicit shaderInt64=1 bufferDeviceAddress=1 "
      "vulkanMemoryModel=%u vulkanMemoryModelDeviceScope=%u all_other_features=0\n",
      memory_model, memory_model);
   float priority = 1;
   VkDeviceQueueCreateInfo qi = {.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
      .queueFamilyIndex = 0, .queueCount = 1, .pQueuePriorities = &priority};
   VkDeviceCreateInfo di = {.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
      .pNext = &features, .queueCreateInfoCount = 1, .pQueueCreateInfos = &qi};
   CHECK(vkCreateDevice(physical, &di, NULL, &device));
   VkQueue queue;
   vkGetDeviceQueue(device, 0, 0, &queue);
   VkPushConstantRange range = {VK_SHADER_STAGE_COMPUTE_BIT, 0, 24};
   VkPipelineLayoutCreateInfo li = {.sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
      .pushConstantRangeCount = 1, .pPushConstantRanges = &range};
   VkPipelineLayout layout;
   CHECK(vkCreatePipelineLayout(device, &li, NULL, &layout));
   VkShaderModule module = shader(argv[1]);
   VkComputePipelineCreateInfo pi = {.sType = VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
      .stage = {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
         .stage = VK_SHADER_STAGE_COMPUTE_BIT, .module = module, .pName = "main"},
      .layout = layout};
   VkPipeline pipeline;
   CHECK(vkCreateComputePipelines(device, VK_NULL_HANDLE, 1, &pi, NULL, &pipeline));
   printf("pipeline_created=1 output_test=%s\n", creation_only ? "not_run" : "pending");
   if (creation_only) {
      vkDestroyPipeline(device, pipeline, NULL);
      vkDestroyShaderModule(device, module, NULL);
      vkDestroyPipelineLayout(device, layout, NULL);
      vkDestroyDevice(device, NULL);
      vkDestroyInstance(instance, NULL);
      return 0;
   }

   struct buffer table = make_buffer(LANES * 8);
   struct buffer output = make_buffer(OUTPUT_BYTES);
   struct buffer first = make_buffer(TARGET_BYTES);
   VkBuffer aliases[3] = {
      make_alias(&first, 0, 256), make_alias(&first, 0, 1024),
      make_alias(&first, 256, 256)};
   VkCommandPoolCreateInfo pci = {.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
      .flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT, .queueFamilyIndex = 0};
   VkCommandPool pool;
   CHECK(vkCreateCommandPool(device, &pci, NULL, &pool));
   VkCommandBufferAllocateInfo cai = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
      .commandPool = pool, .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY, .commandBufferCount = 1};
   VkCommandBuffer command;
   CHECK(vkAllocateCommandBuffers(device, &cai, &command));
   VkCommandBufferBeginInfo begin = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
   CHECK(vkBeginCommandBuffer(command, &begin));
   vkCmdBindPipeline(command, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline);
   struct { uint64_t table, output; uint32_t round, padding; } push = {
      table.address, output.address, 2, 0};
   vkCmdPushConstants(command, layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, sizeof(push), &push);
   vkCmdDispatch(command, 1, 1, 1);
   VkMemoryBarrier barrier = {.sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
      .srcAccessMask = VK_ACCESS_SHADER_WRITE_BIT, .dstAccessMask = VK_ACCESS_HOST_READ_BIT};
   vkCmdPipelineBarrier(command, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
      VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &barrier, 0, NULL, 0, NULL);
   CHECK(vkEndCommandBuffer(command));

   unsigned mismatches = 0, checked = 0;
   for (unsigned round = 0; round < 2; round++) {
      struct buffer late = make_buffer(TARGET_BYTES + round * 256);
      uint64_t *addresses = (void *)table.mapped;
      memset(first.mapped, 0xa5, TARGET_BYTES);
      memset(output.mapped, 0xa5, OUTPUT_BYTES);
      for (unsigned lane = 0; lane < LANES; lane++) {
         struct buffer *target = lane < LANES / 2 ? &first : &late;
         unsigned offset = (lane % (LANES / 2)) * 64;
         addresses[lane] = target->address + offset;
         uint32_t *words = (void *)(target->mapped + offset);
         words[0] = 0x11000000u + lane + round * 100;
         words[1] = 0x12000000u + lane;
         words[2] = 0x22000000u + lane;
      }
      VkFenceCreateInfo fi = {.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
      VkFence fence;
      CHECK(vkCreateFence(device, &fi, NULL, &fence));
      VkSubmitInfo si = {.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
         .commandBufferCount = 1, .pCommandBuffers = &command};
      CHECK(vkQueueSubmit(queue, 1, &si, fence));
      CHECK(vkWaitForFences(device, 1, &fence, VK_TRUE, UINT64_C(30000000000)));
      uint32_t *out = (void *)output.mapped;
      for (unsigned lane = 0; lane < LANES; lane++) {
         uint32_t initial = 0x11000000u + lane + round * 100;
         uint32_t expected[7] = {initial, 0x12000000u + lane,
            0x22000000u + lane, (lane + 1) % LANES + push.round * 1000,
            initial ^ 0x6a5a4321u, (uint32_t)addresses[lane],
            (uint32_t)(addresses[lane] >> 32)};
         for (unsigned j = 0; j < 7; j++) {
            mismatches += out[lane * 7 + j] != expected[j];
            checked++;
         }
         struct buffer *target = lane < LANES / 2 ? &first : &late;
         uint32_t *words = (void *)(target->mapped + (lane % (LANES / 2)) * 64);
         uint32_t expected_target[5] = {initial, 0x12000007u + lane,
            0x33000000u + lane, initial ^ 0x6a5a4321u, lane + push.round * 1000};
         for (unsigned j = 0; j < 16; j++) {
            mismatches += words[j] != (j < 5 ? expected_target[j] : GUARD);
            checked++;
         }
      }
      for (unsigned i = LANES * 7; i < OUTPUT_BYTES / 4; i++) {
         mismatches += out[i] != GUARD;
         checked++;
      }
      printf("round=%u late_after_record=1 address=%llx checked=%u mismatches=%u\n",
         round, (unsigned long long)late.address, checked, mismatches);
      vkDestroyFence(device, fence, NULL);
      destroy_buffer(&late);
   }
   vkDestroyCommandPool(device, pool, NULL);
   for (unsigned i = 0; i < 3; i++) vkDestroyBuffer(device, aliases[i], NULL);
   destroy_buffer(&first);
   destroy_buffer(&output);
   destroy_buffer(&table);
   vkDestroyPipeline(device, pipeline, NULL);
   vkDestroyShaderModule(device, module, NULL);
   vkDestroyPipelineLayout(device, layout, NULL);
   vkDestroyDevice(device, NULL);
   vkDestroyInstance(instance, NULL);
   printf("output_test=%s checked=%u mismatches=%u\n", mismatches ? "fail" : "pass", checked, mismatches);
   return mismatches != 0;
}
