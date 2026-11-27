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
      VkPhysicalDeviceRobustness2FeaturesEXT robust = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ROBUSTNESS_2_FEATURES_EXT};
      VkPhysicalDeviceVulkan13Features f13 = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES, .pNext = &robust};
      VkPhysicalDeviceVulkan12Features f12 = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,
                                           .pNext = &f13};
      VkPhysicalDeviceVulkan11Features f11 = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES,
                                           .pNext = &f12};
      VkPhysicalDeviceFeatures2 features = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
                                          .pNext = &f11};
      vkGetPhysicalDeviceFeatures2(physical, &features);
      if (!robust.robustBufferAccess2 || !robust.nullDescriptor ||
          !features.features.robustBufferAccess || !f12.scalarBlockLayout ||
          !f12.descriptorBindingPartiallyBound || !f12.descriptorBindingVariableDescriptorCount) return 2;
      features.features = (VkPhysicalDeviceFeatures){.robustBufferAccess = VK_TRUE};
      robust = (VkPhysicalDeviceRobustness2FeaturesEXT){
         .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ROBUSTNESS_2_FEATURES_EXT,
         .robustBufferAccess2 = VK_TRUE, .nullDescriptor = VK_TRUE};
      f12 = (VkPhysicalDeviceVulkan12Features){.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,
         .pNext = &robust, .scalarBlockLayout = VK_TRUE, .descriptorBindingPartiallyBound = VK_TRUE,
         .descriptorBindingVariableDescriptorCount = VK_TRUE};
      features.pNext = &f12;
      fprintf(stderr, "feature_profile=minimal; robustBufferAccess=1 robustBufferAccess2=1 nullDescriptor=1 scalarBlockLayout=1 descriptorBindingPartiallyBound=1 descriptorBindingVariableDescriptorCount=1; all_other_features=0\n");
      const char *extension = VK_EXT_ROBUSTNESS_2_EXTENSION_NAME;
      float priority = 1;
      VkDeviceQueueCreateInfo queue_info = {.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
         .queueFamilyIndex = 0, .queueCount = 1, .pQueuePriorities = &priority};
      VkDeviceCreateInfo device_info = {.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
         .pNext = &features, .queueCreateInfoCount = 1, .pQueueCreateInfos = &queue_info,
         .enabledExtensionCount = 1, .ppEnabledExtensionNames = &extension};
      VkDevice device;
      CHECK(vkCreateDevice(physical, &device_info, NULL, &device));
      VkQueue queue;
      vkGetDeviceQueue(device, 0, 0, &queue);

      const unsigned ranges[] = {0, 1, 3, 4, 15, 16, 31, 32, 63, 64};
      unsigned failures = 0;
      printf("range,output_mismatches,guard_mismatches,wait_result\n");
      for (unsigned kernel = 0; kernel < 1; kernel++) {
         NSString *path = [NSString stringWithFormat:@"%s/msc_robust_buffer.spv", argv[1]];
         NSData *spv = [NSData dataWithContentsOfFile:path];
         if (!spv || spv.length % 4 || spv.length < 20) return 1;
         const uint32_t *words = spv.bytes;
         unsigned local = 0;
         for (size_t i = 5; i < spv.length / 4;) {
            unsigned n = words[i] >> 16;
            if (!n || n > spv.length / 4 - i) return 1;
            if ((words[i] & 65535) == 16 && n >= 6 && words[i + 2] == 17)
               local = words[i + 3];
            i += n;
         }
         if (!local || local > 256) return 1;
         for (unsigned test = 0; test < sizeof(ranges) / sizeof(ranges[0]); test++) {
            unsigned length = ranges[test];
            enum { bytes = 4096 };
            uint32_t expected[bytes / 4];
            for (unsigned i = 0; i < bytes / 4; i++) expected[i] = 0xa5000000u + i;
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
            void *mapped;
            CHECK(vkMapMemory(device, backing, 0, bytes, 0, &mapped));
            memcpy(mapped, expected, bytes);
            expected[0] = length / 4;
            expected[1] = length > 16 ? (length - 16) / 4 : 0;
            for (unsigned i = 2; i < 8; i++) expected[i] = 0;
            for (unsigned i = 0; i < length / 4; i++)
               expected[64 + i] = i < 4 ? 42 + i : 133;
            VkDescriptorSetLayout layouts[3];
            VkDescriptorSetLayoutBinding binding = {0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 16, VK_SHADER_STAGE_COMPUTE_BIT, NULL};
            VkDescriptorBindingFlags flags = VK_DESCRIPTOR_BINDING_PARTIALLY_BOUND_BIT |
               VK_DESCRIPTOR_BINDING_VARIABLE_DESCRIPTOR_COUNT_BIT;
            VkDescriptorSetLayoutBindingFlagsCreateInfo binding_flags = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_BINDING_FLAGS_CREATE_INFO,
               .bindingCount = 1, .pBindingFlags = &flags};
            for (unsigned s = 0; s < 3; s++) {
               VkDescriptorSetLayoutCreateInfo info = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
                  .pNext = s == 2 ? &binding_flags : NULL, .bindingCount = s == 2,
                  .pBindings = s == 2 ? &binding : NULL};
               CHECK(vkCreateDescriptorSetLayout(device, &info, NULL, &layouts[s]));
            }
            VkPipelineLayoutCreateInfo layout_info = {.sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
               .setLayoutCount = 3, .pSetLayouts = layouts};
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
            VkDescriptorPoolSize pool_size = {VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 16};
            VkDescriptorPoolCreateInfo pool_info = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
               .maxSets = 1, .poolSizeCount = 1, .pPoolSizes = &pool_size};
            VkDescriptorPool pool;
            CHECK(vkCreateDescriptorPool(device, &pool_info, NULL, &pool));
            uint32_t allocated_descriptors = 4;
            VkDescriptorSetVariableDescriptorCountAllocateInfo variable = {
               .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_VARIABLE_DESCRIPTOR_COUNT_ALLOCATE_INFO,
               .descriptorSetCount = 1, .pDescriptorCounts = &allocated_descriptors};
            VkDescriptorSetAllocateInfo set_info = {.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
               .pNext = &variable, .descriptorPool = pool, .descriptorSetCount = 1, .pSetLayouts = &layouts[2]};
            VkDescriptorSet set;
            CHECK(vkAllocateDescriptorSets(device, &set_info, &set));
            VkDescriptorBufferInfo addresses[4] = {{buffer,0,4096},{buffer,0,4096},{buffer,0,4096},{length ? buffer : VK_NULL_HANDLE,length ? 256 : 0,length ? length : VK_WHOLE_SIZE}};
            VkWriteDescriptorSet write = {.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
               .dstSet = set, .dstBinding = 0, .dstArrayElement = 0, .descriptorCount = 4,
               .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .pBufferInfo = addresses};
            vkUpdateDescriptorSets(device, 1, &write, 0, NULL);
            VkCommandPoolCreateInfo commands_info = {.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
            VkCommandPool commands;
            CHECK(vkCreateCommandPool(device, &commands_info, NULL, &commands));
            VkCommandBufferAllocateInfo command_info = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
               .commandPool = commands, .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY, .commandBufferCount = 1};
            VkCommandBuffer command;
            CHECK(vkAllocateCommandBuffers(device, &command_info, &command));
            VkCommandBufferBeginInfo begin = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
            CHECK(vkBeginCommandBuffer(command, &begin));
            vkCmdBindPipeline(command, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline);
            vkCmdBindDescriptorSets(command, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 2, 1, &set, 0, NULL);
            vkCmdDispatch(command, 1, 1, 1);
            VkMemoryBarrier barrier = {.sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
               .srcAccessMask = VK_ACCESS_SHADER_WRITE_BIT, .dstAccessMask = VK_ACCESS_HOST_READ_BIT};
            vkCmdPipelineBarrier(command, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
               VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &barrier, 0, NULL, 0, NULL);
            CHECK(vkEndCommandBuffer(command));
            VkFenceCreateInfo fence_info = {.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
            VkFence fence;
            CHECK(vkCreateFence(device, &fence_info, NULL, &fence));
            VkSubmitInfo submit = {.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
               .commandBufferCount = 1, .pCommandBuffers = &command};
            CHECK(vkQueueSubmit(queue, 1, &submit, fence));
            CHECK(vkWaitForFences(device, 1, &fence, VK_TRUE, 5000000000ull));
            unsigned output_bad = 0, guard_bad = 0;
            for (unsigned i = 0; i < bytes / 4; i++) {
               if (((uint32_t *)mapped)[i] == expected[i]) continue;
               if (i < 8) output_bad++; else guard_bad++;
               if (output_bad + guard_bad < 5)
                  fprintf(stderr, "range=%u word=%u expected=%u actual=%u\n",
                          length, i, expected[i], ((uint32_t *)mapped)[i]);
            }
            printf("%u,%u,%u,0\n", length, output_bad, guard_bad);
            fflush(stdout);
            failures += output_bad || guard_bad;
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
         }
      }
      vkDestroyDevice(device, NULL);
      vkDestroyInstance(instance, NULL);
      return failures ? 1 : 0;
   }
}
