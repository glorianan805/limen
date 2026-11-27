/* Native MoltenVK semaphore lifetime regression.
 *
 * This intentionally creates a large set of binary VkSemaphores before
 * submitting signal operations through vkQueueSubmit2. Every Vulkan semaphore
 * remains alive until vkQueueWaitIdle completes, so a failure is not explained
 * by application-side premature destruction.
 */
#include <vulkan/vulkan.h>

#include <errno.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(call) do { \
    VkResult _result = (call); \
    if (_result != VK_SUCCESS) { \
        fprintf(stderr, "%s failed: VkResult=%d line=%d\n", #call, _result, __LINE__); \
        return 1; \
    } \
} while (0)

static uint32_t parse_count(const char *text) {
    errno = 0;
    char *end = NULL;
    unsigned long value = strtoul(text, &end, 10);
    if (errno || !end || *end || value < 1 || value > 1000000UL) {
        fprintf(stderr, "invalid semaphore count: %s\n", text);
        exit(2);
    }
    return (uint32_t)value;
}

int main(int argc, char **argv) {
    uint32_t semaphore_count = argc > 1 ? parse_count(argv[1]) : 65536;
    uint32_t chunk_size = argc > 2 ? parse_count(argv[2]) : 256;
    if (argc > 3 || chunk_size > semaphore_count) return 2;

    VkApplicationInfo application = {
        .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .pApplicationName = "limen-moltenvk-semaphore-lifetime",
        .apiVersion = VK_API_VERSION_1_3,
    };
    VkInstanceCreateInfo instance_info = {
        .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        .pApplicationInfo = &application,
        .flags = VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,
    };
    VkInstance instance = VK_NULL_HANDLE;
    CHECK(vkCreateInstance(&instance_info, NULL, &instance));

    uint32_t physical_count = 1;
    VkPhysicalDevice physical = VK_NULL_HANDLE;
    CHECK(vkEnumeratePhysicalDevices(instance, &physical_count, &physical));
    if (!physical_count || physical == VK_NULL_HANDLE) {
        fputs("no Vulkan physical device\n", stderr);
        return 2;
    }

    uint32_t family_count = 0;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &family_count, NULL);
    VkQueueFamilyProperties *families = calloc(family_count, sizeof(*families));
    if (!families) return 2;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &family_count, families);
    uint32_t queue_family = UINT32_MAX;
    for (uint32_t index = 0; index < family_count; ++index) {
        if (families[index].queueCount &&
            (families[index].queueFlags & (VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT))) {
            queue_family = index;
            break;
        }
    }
    free(families);
    if (queue_family == UINT32_MAX) {
        fputs("no usable Vulkan queue family\n", stderr);
        return 2;
    }

    float priority = 1.0f;
    VkDeviceQueueCreateInfo queue_info = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex = queue_family,
        .queueCount = 1,
        .pQueuePriorities = &priority,
    };
    VkPhysicalDeviceSynchronization2Features sync2 = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SYNCHRONIZATION_2_FEATURES,
        .synchronization2 = VK_TRUE,
    };
    const char *device_extensions[] = { "VK_KHR_portability_subset" };
    VkDeviceCreateInfo device_info = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .pNext = &sync2,
        .queueCreateInfoCount = 1,
        .pQueueCreateInfos = &queue_info,
        .enabledExtensionCount = 1,
        .ppEnabledExtensionNames = device_extensions,
    };
    VkDevice device = VK_NULL_HANDLE;
    CHECK(vkCreateDevice(physical, &device_info, NULL, &device));
    VkQueue queue = VK_NULL_HANDLE;
    vkGetDeviceQueue(device, queue_family, 0, &queue);

    VkSemaphore *semaphores = calloc(semaphore_count, sizeof(*semaphores));
    VkSemaphoreSubmitInfo *signals = calloc(chunk_size, sizeof(*signals));
    if (!semaphores || !signals) return 2;
    VkSemaphoreCreateInfo semaphore_info = {
        .sType = VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO,
    };

    for (uint32_t index = 0; index < semaphore_count; ++index) {
        VkResult result = vkCreateSemaphore(device, &semaphore_info, NULL, &semaphores[index]);
        if (result != VK_SUCCESS || semaphores[index] == VK_NULL_HANDLE) {
            fprintf(stderr,
                    "vkCreateSemaphore failed at index=%" PRIu32 ": VkResult=%d handle=%p\n",
                    index, result, (void *)semaphores[index]);
            return 1;
        }
    }
    fprintf(stderr, "created=%" PRIu32 " binary semaphores\n", semaphore_count);

    for (uint32_t base = 0; base < semaphore_count; base += chunk_size) {
        uint32_t count = semaphore_count - base;
        if (count > chunk_size) count = chunk_size;
        for (uint32_t offset = 0; offset < count; ++offset) {
            signals[offset] = (VkSemaphoreSubmitInfo) {
                .sType = VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
                .semaphore = semaphores[base + offset],
                .value = 0,
                .stageMask = VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
                .deviceIndex = 0,
            };
        }
        VkSubmitInfo2 submit = {
            .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
            .signalSemaphoreInfoCount = count,
            .pSignalSemaphoreInfos = signals,
        };
        VkResult submit_result = vkQueueSubmit2(queue, 1, &submit, VK_NULL_HANDLE);
        if (submit_result != VK_SUCCESS) {
            fprintf(stderr,
                    "vkQueueSubmit2 failed at base=%" PRIu32 ": VkResult=%d\n",
                    base, submit_result);
            return 1;
        }
    }
    CHECK(vkQueueWaitIdle(queue));

    for (uint32_t index = 0; index < semaphore_count; ++index) {
        vkDestroySemaphore(device, semaphores[index], NULL);
    }
    free(signals);
    free(semaphores);
    vkDestroyDevice(device, NULL);
    vkDestroyInstance(instance, NULL);
    fprintf(stderr,
            "PASS: signaled=%" PRIu32 " binary semaphores through vkQueueSubmit2\n",
            semaphore_count);
    return 0;
}
