/* Validate the Limen/MoltenVK sync-fd bridge used by Venus.
 *
 * The supported sync-fd contract is deliberately narrow:
 *   - temporary import of fd=-1 means an already-signaled payload;
 *   - export of a signaled, explicitly exportable binary semaphore returns -1.
 */
#include <vulkan/vulkan.h>

#include <stdio.h>
#include <stdlib.h>

#define CHECK(call) do { \
    VkResult _result = (call); \
    if (_result != VK_SUCCESS) { \
        fprintf(stderr, "%s failed: VkResult=%d line=%d\n", #call, _result, __LINE__); \
        return 1; \
    } \
} while (0)

static int submit_signal(VkQueue queue, VkSemaphore semaphore) {
    VkSemaphoreSubmitInfo signal = {
        .sType = VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
        .semaphore = semaphore,
        .stageMask = VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
    };
    VkSubmitInfo2 submit = {
        .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
        .signalSemaphoreInfoCount = 1,
        .pSignalSemaphoreInfos = &signal,
    };
    VkResult result = vkQueueSubmit2(queue, 1, &submit, VK_NULL_HANDLE);
    if (result != VK_SUCCESS) {
        fprintf(stderr, "signal submit failed: VkResult=%d\n", result);
        return 1;
    }
    return 0;
}

static int submit_wait(VkQueue queue, VkSemaphore semaphore) {
    VkSemaphoreSubmitInfo wait = {
        .sType = VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
        .semaphore = semaphore,
        .stageMask = VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
    };
    VkSubmitInfo2 submit = {
        .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
        .waitSemaphoreInfoCount = 1,
        .pWaitSemaphoreInfos = &wait,
    };
    VkResult result = vkQueueSubmit2(queue, 1, &submit, VK_NULL_HANDLE);
    if (result != VK_SUCCESS) {
        fprintf(stderr, "wait submit failed: VkResult=%d\n", result);
        return 1;
    }
    return 0;
}

int main(void) {
    VkApplicationInfo application = {
        .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .pApplicationName = "limen-moltenvk-external-semaphore-fd",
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
    if (!physical_count || physical == VK_NULL_HANDLE) return 2;

    VkPhysicalDeviceExternalSemaphoreInfo external_info = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_SEMAPHORE_INFO,
        .handleType = VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT,
    };
    VkExternalSemaphoreProperties external_properties = {
        .sType = VK_STRUCTURE_TYPE_EXTERNAL_SEMAPHORE_PROPERTIES,
    };
    vkGetPhysicalDeviceExternalSemaphoreProperties(
        physical, &external_info, &external_properties);
    VkExternalSemaphoreFeatureFlags required =
        VK_EXTERNAL_SEMAPHORE_FEATURE_IMPORTABLE_BIT |
        VK_EXTERNAL_SEMAPHORE_FEATURE_EXPORTABLE_BIT;
    if ((external_properties.externalSemaphoreFeatures & required) != required) {
        fprintf(stderr, "SYNC_FD import/export not advertised: flags=0x%x\n",
                external_properties.externalSemaphoreFeatures);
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
    if (queue_family == UINT32_MAX) return 2;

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
    const char *extensions[] = {
        "VK_KHR_portability_subset",
        VK_KHR_EXTERNAL_SEMAPHORE_FD_EXTENSION_NAME,
    };
    VkDeviceCreateInfo device_info = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .pNext = &sync2,
        .queueCreateInfoCount = 1,
        .pQueueCreateInfos = &queue_info,
        .enabledExtensionCount = 2,
        .ppEnabledExtensionNames = extensions,
    };
    VkDevice device = VK_NULL_HANDLE;
    CHECK(vkCreateDevice(physical, &device_info, NULL, &device));
    VkQueue queue = VK_NULL_HANDLE;
    vkGetDeviceQueue(device, queue_family, 0, &queue);

    /* Import fd=-1 into a plain binary semaphore. The temporary payload is
     * already signaled and must be consumed by exactly one wait. */
    VkSemaphoreCreateInfo semaphore_info = {
        .sType = VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO,
    };
    VkSemaphore imported = VK_NULL_HANDLE;
    CHECK(vkCreateSemaphore(device, &semaphore_info, NULL, &imported));
    VkImportSemaphoreFdInfoKHR import_info = {
        .sType = VK_STRUCTURE_TYPE_IMPORT_SEMAPHORE_FD_INFO_KHR,
        .semaphore = imported,
        .flags = VK_SEMAPHORE_IMPORT_TEMPORARY_BIT,
        .handleType = VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT,
        .fd = -1,
    };
    CHECK(vkImportSemaphoreFdKHR(device, &import_info));
    if (submit_wait(queue, imported)) return 1;
    CHECK(vkQueueWaitIdle(queue));

    /* The permanent payload is restored after the temporary wait. Prove that
     * it still has a valid signal -> wait cycle. */
    if (submit_signal(queue, imported) || submit_wait(queue, imported)) return 1;
    CHECK(vkQueueWaitIdle(queue));

    /* Export must use a semaphore that was explicitly created as exportable. */
    VkExportSemaphoreCreateInfo export_create = {
        .sType = VK_STRUCTURE_TYPE_EXPORT_SEMAPHORE_CREATE_INFO,
        .handleTypes = VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT,
    };
    semaphore_info.pNext = &export_create;
    VkSemaphore exported = VK_NULL_HANDLE;
    CHECK(vkCreateSemaphore(device, &semaphore_info, NULL, &exported));
    for (unsigned cycle = 0; cycle < 2; ++cycle) {
        if (submit_signal(queue, exported)) return 1;
        VkSemaphoreGetFdInfoKHR get_fd = {
            .sType = VK_STRUCTURE_TYPE_SEMAPHORE_GET_FD_INFO_KHR,
            .semaphore = exported,
            .handleType = VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT,
        };
        int fd = 123;
        CHECK(vkGetSemaphoreFdKHR(device, &get_fd, &fd));
        if (fd != -1) {
            fprintf(stderr, "expected completed SYNC_FD export to return -1, got %d\n", fd);
            return 1;
        }
    }
    CHECK(vkQueueWaitIdle(queue));

    vkDestroySemaphore(device, exported, NULL);
    vkDestroySemaphore(device, imported, NULL);
    vkDestroyDevice(device, NULL);
    vkDestroyInstance(instance, NULL);
    puts("PASS: temporary fd=-1 import and consuming sync-fd export preserve binary semaphore state");
    return 0;
}
