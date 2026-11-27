/* SPDX-License-Identifier: MIT OR Apache-2.0
 * Real Vulkan loader + existing synthetic ICD. No GPU or VM. */
#include <vulkan/vulkan.h>
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>

int main(void)
{
    VkApplicationInfo app = { .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
                             .pApplicationName = "limen-frame-limiter-cpu-test",
                             .pEngineName = getenv("LIMEN_TEST_ENGINE"),
                             .apiVersion = VK_API_VERSION_1_1 };
    VkInstanceCreateInfo ci = { .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
                               .pApplicationInfo = &app };
    VkInstance instance;
    assert(vkCreateInstance(&ci, NULL, &instance) == VK_SUCCESS);
    uint32_t count = 1;
    VkPhysicalDevice physical;
    assert(vkEnumeratePhysicalDevices(instance, &count, &physical) == VK_SUCCESS && count == 1);
    float priority = 1;
    VkDeviceQueueCreateInfo qi = { .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
                                   .queueCount = 1, .pQueuePriorities = &priority };
    VkDeviceCreateInfo di = { .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
                              .queueCreateInfoCount = 1, .pQueueCreateInfos = &qi };
    VkDevice devices[2];
    for (int n = 0; n < 2; ++n) {
        assert(vkCreateDevice(physical, &di, NULL, &devices[n]) == VK_SUCCESS);
        VkQueue queue;
        vkGetDeviceQueue(devices[n], 0, 0, &queue);
        assert(queue);
        assert(vkGetDeviceProcAddr(devices[n], "vkDeviceWaitIdle"));
        assert(!vkGetDeviceProcAddr(devices[n], "vkQueuePresentKHR"));
        assert(vkDeviceWaitIdle(devices[n]) == VK_SUCCESS);
    }
    for (int n = 0; n < 2; ++n) vkDestroyDevice(devices[n], NULL);
    vkDestroyInstance(instance, NULL);
    puts("loader: instance, physical dispatch, 2 devices, queues and destruction passed (no GPU)");
}
