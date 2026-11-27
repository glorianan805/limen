#include <vulkan/vulkan.h>
#include <inttypes.h>
#include <stdio.h>

int main(void) {
    VkApplicationInfo app = {.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO, .apiVersion = VK_API_VERSION_1_1};
    // Linked directly to the fork, like the existing native XFB fixtures.
    VkInstanceCreateInfo ci = {.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo = &app};
    VkInstance instance;
    if (vkCreateInstance(&ci, NULL, &instance) != VK_SUCCESS) return 2;
    uint32_t count = 1;
    VkPhysicalDevice device;
    if (vkEnumeratePhysicalDevices(instance, &count, &device) != VK_SUCCESS || count != 1) return 2;
    VkPhysicalDeviceTransformFeedbackPropertiesEXT xfb = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TRANSFORM_FEEDBACK_PROPERTIES_EXT};
    VkPhysicalDeviceProperties2 props = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext = &xfb};
    vkGetPhysicalDeviceProperties2(device, &props);
    printf("maxTransformFeedbackBufferSize=%" PRIu64 " minimum=%u\n",
        xfb.maxTransformFeedbackBufferSize, 1u << 27);
    vkDestroyInstance(instance, NULL);
    return xfb.maxTransformFeedbackBufferSize < (1u << 27);
}
