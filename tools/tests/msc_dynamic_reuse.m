/* Repeat real-kernel output checks across dynamic offset snapshots and command-pool resets. */
#import <Foundation/Foundation.h>
#include <vulkan/vulkan.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(call) do { VkResult r = (call); if (r != VK_SUCCESS) { \
   fprintf(stderr, "%s failed: %d\n", #call, r); exit(1); } } while (0)

int main(int argc, char **argv)
{
   @autoreleasepool {
      if (argc != 2) return 2;
      VkApplicationInfo app = {.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
                              .apiVersion = VK_API_VERSION_1_3};
      const char *portability = VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
      VkInstanceCreateInfo instance_info = {.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
         .flags = VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,
         .pApplicationInfo = &app, .enabledExtensionCount = 1,
         .ppEnabledExtensionNames = &portability};
      VkInstance instance;
      CHECK(vkCreateInstance(&instance_info, NULL, &instance));
      uint32_t count = 1;
      VkPhysicalDevice physical;
      CHECK(vkEnumeratePhysicalDevices(instance, &count, &physical));
      if (count != 1) return 1;
      VkPhysicalDeviceDriverProperties driver = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
      VkPhysicalDeviceProperties2 properties = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
                                               .pNext = &driver};
      vkGetPhysicalDeviceProperties2(physical, &properties);
      fprintf(stderr, "driverID=%u driverName=%s\n", driver.driverID, driver.driverName);
      if (driver.driverID != VK_DRIVER_ID_MESA_KOSMICKRISP) return 1;
      VkPhysicalDeviceVulkan13Features f13 = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES};
      VkPhysicalDeviceVulkan12Features f12 = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,
                                           .pNext = &f13};
      VkPhysicalDeviceVulkan11Features f11 = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES,
                                           .pNext = &f12};
      VkPhysicalDeviceFeatures2 features = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
                                          .pNext = &f11};
      vkGetPhysicalDeviceFeatures2(physical, &features);
      if (!features.features.shaderStorageBufferArrayDynamicIndexing ||
          !f12.runtimeDescriptorArray || !f12.bufferDeviceAddress) return 2;
      features.features = (VkPhysicalDeviceFeatures){.shaderStorageBufferArrayDynamicIndexing = VK_TRUE};
      f12 = (VkPhysicalDeviceVulkan12Features){.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,
         .runtimeDescriptorArray = VK_TRUE, .bufferDeviceAddress = VK_TRUE};
      features.pNext = &f12;
      fprintf(stderr, "feature_profile=minimal; shaderStorageBufferArrayDynamicIndexing=1 runtimeDescriptorArray=1 bufferDeviceAddress=1; all_other_features=0\n");
      float priority = 1;
      VkDeviceQueueCreateInfo queue_info = {.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
         .queueFamilyIndex = 0, .queueCount = 1, .pQueuePriorities = &priority};
      VkDeviceCreateInfo device_info = {.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
         .pNext = &features, .queueCreateInfoCount = 1, .pQueueCreateInfos = &queue_info};
      VkDevice device;
      CHECK(vkCreateDevice(physical, &device_info, NULL, &device));
      VkQueue queue;
      vkGetDeviceQueue(device, 0, 0, &queue);


      /* One real kernel clears one word in the selected descriptor. Record
       * three offset changes before submitting, then reuse the same command
       * buffer across six resets; verify every data/guard word each time. */
      NSData *spv = [NSData dataWithContentsOfFile:
         [NSString stringWithFormat:@"%s/re4_99834e43113c307d.comp.spv", argv[1]]];
      if (!spv || spv.length % 4 || spv.length < 20) return 1;
      enum { bytes = 16384, descriptors = 4, stride = 4096 };
      if (properties.properties.limits.maxDescriptorSetStorageBuffersDynamic < descriptors)
         return 1;
      VkBufferCreateInfo buffer_info = {.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
         .size = bytes, .usage = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT};
      VkBuffer buffer;
      CHECK(vkCreateBuffer(device, &buffer_info, NULL, &buffer));
      VkMemoryRequirements requirements;
      vkGetBufferMemoryRequirements(device, buffer, &requirements);
      VkPhysicalDeviceMemoryProperties memory;
      vkGetPhysicalDeviceMemoryProperties(physical, &memory);
      unsigned type = 0;
      VkMemoryPropertyFlags wanted = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
      while (type < memory.memoryTypeCount &&
             (!(requirements.memoryTypeBits & (1u << type)) ||
              (memory.memoryTypes[type].propertyFlags & wanted) != wanted)) type++;
      if (type == memory.memoryTypeCount) return 1;
      VkMemoryAllocateInfo allocation = {.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
         .allocationSize = requirements.size, .memoryTypeIndex = type};
      VkDeviceMemory backing;
      CHECK(vkAllocateMemory(device, &allocation, NULL, &backing));
      CHECK(vkBindBufferMemory(device, buffer, backing, 0));
      uint32_t *mapped;
      CHECK(vkMapMemory(device, backing, 0, bytes, 0, (void **)&mapped));
      VkDescriptorSetLayout layouts[3];
      VkDescriptorSetLayoutBinding binding = {0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER_DYNAMIC,
         descriptors, VK_SHADER_STAGE_COMPUTE_BIT, NULL};
      for (unsigned s = 0; s < 3; s++) {
         VkDescriptorSetLayoutCreateInfo info = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
            .bindingCount = s == 2, .pBindings = s == 2 ? &binding : NULL};
         CHECK(vkCreateDescriptorSetLayout(device, &info, NULL, &layouts[s]));
      }
      uint32_t push[64] = {0};
      push[2] = descriptors - 1;
      VkPushConstantRange range = {VK_SHADER_STAGE_COMPUTE_BIT, 0, sizeof(push)};
      VkPipelineLayoutCreateInfo layout_info = {.sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
         .setLayoutCount = 3, .pSetLayouts = layouts, .pushConstantRangeCount = 1, .pPushConstantRanges = &range};
      VkPipelineLayout layout;
      CHECK(vkCreatePipelineLayout(device, &layout_info, NULL, &layout));
      VkShaderModuleCreateInfo module_info = {.sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
         .codeSize = spv.length, .pCode = spv.bytes};
      VkShaderModule module;
      CHECK(vkCreateShaderModule(device, &module_info, NULL, &module));
      VkComputePipelineCreateInfo pipeline_info = {.sType = VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
         .stage = {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
            .stage = VK_SHADER_STAGE_COMPUTE_BIT, .module = module, .pName = "main"}, .layout = layout};
      VkPipeline pipeline;
      CHECK(vkCreateComputePipelines(device, VK_NULL_HANDLE, 1, &pipeline_info, NULL, &pipeline));
      VkDescriptorPoolSize pool_size = {VK_DESCRIPTOR_TYPE_STORAGE_BUFFER_DYNAMIC, descriptors};
      VkDescriptorPoolCreateInfo pool_info = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
         .maxSets = 1, .poolSizeCount = 1, .pPoolSizes = &pool_size};
      VkDescriptorPool pool;
      CHECK(vkCreateDescriptorPool(device, &pool_info, NULL, &pool));
      VkDescriptorSetAllocateInfo set_info = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
         .descriptorPool = pool, .descriptorSetCount = 1, .pSetLayouts = &layouts[2]};
      VkDescriptorSet set;
      CHECK(vkAllocateDescriptorSets(device, &set_info, &set));
      VkDescriptorBufferInfo addresses[descriptors];
      for (unsigned i = 0; i < descriptors; i++) addresses[i] = (VkDescriptorBufferInfo){buffer, 0, stride};
      VkWriteDescriptorSet write = {.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
         .dstSet = set, .dstBinding = 0, .descriptorCount = descriptors,
         .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER_DYNAMIC, .pBufferInfo = addresses};
      vkUpdateDescriptorSets(device, 1, &write, 0, NULL);
      VkCommandPoolCreateInfo commands_info = {.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
      VkCommandPool commands;
      CHECK(vkCreateCommandPool(device, &commands_info, NULL, &commands));
      VkCommandBufferAllocateInfo command_info = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
         .commandPool = commands, .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY, .commandBufferCount = 1};
      VkCommandBuffer command;
      CHECK(vkAllocateCommandBuffers(device, &command_info, &command));
      VkFenceCreateInfo fence_info = {.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
      VkFence fence;
      CHECK(vkCreateFence(device, &fence_info, NULL, &fence));
      unsigned failures = 0;
      printf("round,dispatches,mismatches,wait_result\n");
      for (unsigned round = 0; round < 6; round++) {
         if (round) {
            CHECK(vkResetCommandPool(device, commands, 0));
            CHECK(vkResetFences(device, 1, &fence));
         }
         uint32_t expected[bytes / 4];
         for (unsigned i = 0; i < bytes / 4; i++) expected[i] = mapped[i] = 0xa5000000u + i + round;
         VkCommandBufferBeginInfo begin = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
         CHECK(vkBeginCommandBuffer(command, &begin));
         vkCmdBindPipeline(command, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline);
         vkCmdPushConstants(command, layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, sizeof(push), push);
         for (unsigned dispatch = 0; dispatch < 3; dispatch++) {
            uint32_t offsets[descriptors] = {0};
            unsigned slot = round % 2 ? 3 - dispatch : dispatch;
            offsets[descriptors - 1] = slot * stride;
            expected[slot * stride / 4] = 0;
            vkCmdBindDescriptorSets(command, VK_PIPELINE_BIND_POINT_COMPUTE, layout,
               2, 1, &set, descriptors, offsets);
            vkCmdDispatch(command, 1, 1, 1);
         }
         VkMemoryBarrier barrier = {.sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
            .srcAccessMask = VK_ACCESS_SHADER_WRITE_BIT, .dstAccessMask = VK_ACCESS_HOST_READ_BIT};
         vkCmdPipelineBarrier(command, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
            VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &barrier, 0, NULL, 0, NULL);
         CHECK(vkEndCommandBuffer(command));
         VkSubmitInfo submit = {.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
            .commandBufferCount = 1, .pCommandBuffers = &command};
         CHECK(vkQueueSubmit(queue, 1, &submit, fence));
         CHECK(vkWaitForFences(device, 1, &fence, VK_TRUE, 5000000000ull));
         unsigned bad = 0;
         for (unsigned i = 0; i < bytes / 4; i++) bad += mapped[i] != expected[i];
         printf("%u,3,%u,0\n", round, bad);
         failures += bad != 0;
      }
      vkDestroyFence(device, fence, NULL);
      vkDestroyCommandPool(device, commands, NULL);
      vkDestroyDescriptorPool(device, pool, NULL);
      vkDestroyPipeline(device, pipeline, NULL);
      vkDestroyShaderModule(device, module, NULL);
      vkDestroyPipelineLayout(device, layout, NULL);
      for (unsigned s = 0; s < 3; s++) vkDestroyDescriptorSetLayout(device, layouts[s], NULL);
      vkUnmapMemory(device, backing);
      vkDestroyBuffer(device, buffer, NULL);
      vkFreeMemory(device, backing, NULL);
      vkDestroyDevice(device, NULL);
      vkDestroyInstance(instance, NULL);
      return failures != 0;
   }
}
