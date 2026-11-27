/* Native idle-device lifetime control; creates no shader or pipeline.
 * Assisted-by: LLM. stdin gates let the runner inspect real child processes. */
#include <vulkan/vulkan.h>
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>

int main(void)
{
   VkApplicationInfo app = {.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
      .pApplicationName = "limen-idle-msc-control", .apiVersion = VK_API_VERSION_1_3};
   VkInstanceCreateInfo ci = {.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
      .pApplicationInfo = &app};
   VkInstance instance;
   assert(vkCreateInstance(&ci, NULL, &instance) == VK_SUCCESS);
   uint32_t count = 1;
   VkPhysicalDevice physical;
   assert(vkEnumeratePhysicalDevices(instance, &count, &physical) == VK_SUCCESS && count);
   vkGetPhysicalDeviceQueueFamilyProperties(physical, &count, NULL);
   VkQueueFamilyProperties *families = calloc(count, sizeof(*families));
   assert(families);
   vkGetPhysicalDeviceQueueFamilyProperties(physical, &count, families);
   uint32_t family = 0;
   while (family < count && !(families[family].queueFlags & VK_QUEUE_GRAPHICS_BIT)) ++family;
   free(families);
   assert(family < count);
   float priority = 1;
   VkDeviceQueueCreateInfo queue = {.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
      .queueFamilyIndex = family, .queueCount = 1, .pQueuePriorities = &priority};
   VkDeviceCreateInfo device_ci = {.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
      .queueCreateInfoCount = 1, .pQueueCreateInfos = &queue};
   VkDevice device;
   assert(vkCreateDevice(physical, &device_ci, NULL, &device) == VK_SUCCESS);
   puts("device-created"); fflush(stdout);
   assert(getchar() == '\n');
   vkDestroyDevice(device, NULL);
   puts("device-destroyed"); fflush(stdout);
   assert(getchar() == '\n');
   vkDestroyInstance(instance, NULL);
   return 0;
}
