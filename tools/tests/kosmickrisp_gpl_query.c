#include <vulkan/vulkan.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(call) do { VkResult r = (call); if (r != VK_SUCCESS) { \
   fprintf(stderr, "%s returned %d\n", #call, r); return 1; } } while (0)

int main(int argc, char **argv)
{
   if (argc != 2 || (strcmp(argv[1], "0") && strcmp(argv[1], "1")))
      return 2;
   bool expected = !strcmp(argv[1], "1");
   VkApplicationInfo app = { .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
      .pApplicationName = "Limen GPL query", .apiVersion = VK_API_VERSION_1_3 };
   VkInstanceCreateInfo ici = { .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
      .pApplicationInfo = &app };
   VkInstance instance;
   CHECK(vkCreateInstance(&ici, NULL, &instance));
   uint32_t count = 1;
   VkPhysicalDevice device;
   CHECK(vkEnumeratePhysicalDevices(instance, &count, &device));
   if (count != 1)
      return 1;
   VkPhysicalDeviceGraphicsPipelineLibraryFeaturesEXT gpl = {
      .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_GRAPHICS_PIPELINE_LIBRARY_FEATURES_EXT };
   VkPhysicalDeviceFeatures2 features = { .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
      .pNext = &gpl };
   vkGetPhysicalDeviceFeatures2(device, &features);
   VkPhysicalDeviceGraphicsPipelineLibraryPropertiesEXT props = {
      .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_GRAPHICS_PIPELINE_LIBRARY_PROPERTIES_EXT };
   VkPhysicalDeviceDriverProperties driver = {
      .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES, .pNext = &props };
   VkPhysicalDeviceProperties2 properties = { .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
      .pNext = &driver };
   vkGetPhysicalDeviceProperties2(device, &properties);
   CHECK(vkEnumerateDeviceExtensionProperties(device, NULL, &count, NULL));
   VkExtensionProperties *extensions = calloc(count, sizeof(*extensions));
   if (!extensions)
      return 1;
   CHECK(vkEnumerateDeviceExtensionProperties(device, NULL, &count, extensions));
   bool has_gpl = false, has_lib = false;
   for (uint32_t i = 0; i < count; ++i) {
      has_gpl |= !strcmp(extensions[i].extensionName, VK_EXT_GRAPHICS_PIPELINE_LIBRARY_EXTENSION_NAME);
      has_lib |= !strcmp(extensions[i].extensionName, VK_KHR_PIPELINE_LIBRARY_EXTENSION_NAME);
   }
   printf("GPL_QUERY: driverName=%s driverID=%d EXT_graphics_pipeline_library=%u "
          "KHR_pipeline_library=%u graphicsPipelineLibrary : %u fastLinking=%u "
          "independentInterpolation=%u\n", driver.driverName, driver.driverID, has_gpl,
          has_lib, gpl.graphicsPipelineLibrary, props.graphicsPipelineLibraryFastLinking,
          props.graphicsPipelineLibraryIndependentInterpolationDecoration);
   bool ok = driver.driverID == VK_DRIVER_ID_MESA_KOSMICKRISP &&
      has_gpl == expected && has_lib == expected && gpl.graphicsPipelineLibrary == expected &&
      (!expected || (!props.graphicsPipelineLibraryFastLinking &&
                    props.graphicsPipelineLibraryIndependentInterpolationDecoration));
   free(extensions);
   vkDestroyInstance(instance, NULL);
   return ok ? 0 : 1;
}
