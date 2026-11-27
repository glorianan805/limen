/* Reproduce D3D12's paired million-entry heaps without a game or VM.
 * Also check freeing a heap returns its MSC slots. Assisted-by: LLM.
 * SPDX-License-Identifier: MIT */
#include <vulkan/vulkan.h>
#include <stdio.h>
#include <stdlib.h>
#define CHECK(call) do { VkResult r = (call); if (r) { \
   fprintf(stderr, "%s: %d\n", #call, r); return 1; } } while (0)
int main(void)
{
   VkApplicationInfo ai = {.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,
                          .apiVersion=VK_API_VERSION_1_2};
   const char *portability = VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
   VkInstanceCreateInfo ici = {.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
      .pApplicationInfo=&ai, .flags=VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,
      .enabledExtensionCount=1, .ppEnabledExtensionNames=&portability};
   VkInstance instance; CHECK(vkCreateInstance(&ici, NULL, &instance));
   uint32_t n=1; VkPhysicalDevice physical;
   CHECK(vkEnumeratePhysicalDevices(instance, &n, &physical));
   VkPhysicalDeviceDriverProperties driver={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
   VkPhysicalDeviceProperties2 properties={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext=&driver};
   vkGetPhysicalDeviceProperties2(physical, &properties);
   printf("driverID=%u driverName=%s\n", driver.driverID, driver.driverName);
   if (driver.driverID != VK_DRIVER_ID_MESA_KOSMICKRISP) return 2;
   VkPhysicalDeviceVulkan12Features features={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,
      .descriptorBindingPartiallyBound=VK_TRUE, .descriptorBindingVariableDescriptorCount=VK_TRUE,
      .runtimeDescriptorArray=VK_TRUE};
   float priority=1;
   VkDeviceQueueCreateInfo qi={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
      .queueFamilyIndex=0, .queueCount=1, .pQueuePriorities=&priority};
   VkDeviceCreateInfo di={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
      .pNext=&features, .queueCreateInfoCount=1, .pQueueCreateInfos=&qi};
   VkDevice device; CHECK(vkCreateDevice(physical, &di, NULL, &device));
   VkDescriptorBindingFlags flags=VK_DESCRIPTOR_BINDING_PARTIALLY_BOUND_BIT |
                                  VK_DESCRIPTOR_BINDING_VARIABLE_DESCRIPTOR_COUNT_BIT;
   VkDescriptorSetLayoutBindingFlagsCreateInfo bf={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_BINDING_FLAGS_CREATE_INFO,
      .bindingCount=1, .pBindingFlags=&flags};
   VkDescriptorSetLayoutBinding binding={.binding=0, .descriptorType=VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
      .descriptorCount=1000000, .stageFlags=VK_SHADER_STAGE_COMPUTE_BIT};
   VkDescriptorSetLayoutCreateInfo li={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
      .pNext=&bf, .bindingCount=1, .pBindings=&binding};
   VkDescriptorSetLayout layout; CHECK(vkCreateDescriptorSetLayout(device, &li, NULL, &layout));
   VkDescriptorPoolSize size={VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 2000000};
   VkDescriptorPoolCreateInfo pi={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
      .flags=VK_DESCRIPTOR_POOL_CREATE_FREE_DESCRIPTOR_SET_BIT, .maxSets=2,
      .poolSizeCount=1, .pPoolSizes=&size};
   VkDescriptorPool pool; CHECK(vkCreateDescriptorPool(device, &pi, NULL, &pool));
   uint32_t counts[2]={1000000,1000000};
   VkDescriptorSetLayout layouts[2]={layout,layout};
   VkDescriptorSetVariableDescriptorCountAllocateInfo vi={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_VARIABLE_DESCRIPTOR_COUNT_ALLOCATE_INFO,
      .descriptorSetCount=2, .pDescriptorCounts=counts};
   VkDescriptorSetAllocateInfo si={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
      .pNext=&vi, .descriptorPool=pool, .descriptorSetCount=2, .pSetLayouts=layouts};
   VkDescriptorSet sets[2];
   for (unsigned repeat=0; repeat<5; repeat++) {
      CHECK(vkAllocateDescriptorSets(device, &si, sets));
      printf("pair=%u allocated=2000000\n", repeat);
      CHECK(vkFreeDescriptorSets(device, pool, 2, sets));
   }
   vkDestroyDescriptorPool(device, pool, NULL);
   vkDestroyDescriptorSetLayout(device, layout, NULL);
   vkDestroyDevice(device, NULL); vkDestroyInstance(instance, NULL);
   puts("PASS: paired large sets and reuse"); return 0;
}
