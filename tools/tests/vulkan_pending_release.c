/* Native control for gfxstream's release dependency; no window or transport.
 * A fence must stay pending while a submission's timeline wait is unsatisfied.
 * Host sleeps below are diagnostic holds, not a submission-path implementation.
 */
#include <vulkan/vulkan.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define CHECK(call) do { VkResult r = (call); if (r != VK_SUCCESS) { \
    fprintf(stderr, "%s: %d\n", #call, r); return 1; } } while (0)

int main(int argc, char **argv) {
    unsigned hold_seconds = 1;
    int submit2 = 0;
    int empty_submit = 0;
    if (argc > 1) {
        char *end = NULL;
        unsigned long value = strtoul(argv[1], &end, 10);
        if (!end || *end || value < 1 || value > 10) return 2;
        hold_seconds = (unsigned)value;
    }
    for (int i = 2; i < argc; i++) {
        if (!strcmp(argv[i], "--submit2")) submit2 = 1;
        else if (!strcmp(argv[i], "--empty-submit")) empty_submit = 1;
        else return 2;
    }
    VkApplicationInfo app = {.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .pApplicationName = "pending-release-control", .apiVersion = VK_API_VERSION_1_3};
    const char *instance_extensions[] = {VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME};
    VkInstanceCreateInfo ici = {.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        .pApplicationInfo = &app, .flags = VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,
        .enabledExtensionCount = 1, .ppEnabledExtensionNames = instance_extensions};
    VkInstance instance;
    CHECK(vkCreateInstance(&ici, NULL, &instance));
    uint32_t count = 1;
    VkPhysicalDevice physical;
    CHECK(vkEnumeratePhysicalDevices(instance, &count, &physical));
    if (!count) return 1;
    VkQueueFamilyProperties families[32];
    count = 32;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &count, families);
    uint32_t family = 0;
    while (family < count && !(families[family].queueFlags & VK_QUEUE_TRANSFER_BIT)) family++;
    if (family == count) return 1;
    float priority = 1;
    VkDeviceQueueCreateInfo qci = {.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex = family, .queueCount = 1, .pQueuePriorities = &priority};
    VkPhysicalDeviceTimelineSemaphoreFeatures features = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES,
        .timelineSemaphore = VK_TRUE};
    VkPhysicalDeviceSynchronization2Features synchronization2 = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SYNCHRONIZATION_2_FEATURES,
        .synchronization2 = VK_TRUE};
    if (submit2) features.pNext = &synchronization2;
    const char *device_extensions[] = {"VK_KHR_portability_subset"};
    uint32_t extension_count = 0;
    CHECK(vkEnumerateDeviceExtensionProperties(physical, NULL, &extension_count, NULL));
    VkExtensionProperties *extensions = calloc(extension_count, sizeof(*extensions));
    if (!extensions) return 1;
    CHECK(vkEnumerateDeviceExtensionProperties(physical, NULL, &extension_count, extensions));
    int portability = 0;
    for (uint32_t i = 0; i < extension_count; i++) {
        if (!strcmp(extensions[i].extensionName, device_extensions[0])) portability = 1;
    }
    free(extensions);
    VkDeviceCreateInfo dci = {.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .pNext = &features, .queueCreateInfoCount = 1, .pQueueCreateInfos = &qci,
        .enabledExtensionCount = portability, .ppEnabledExtensionNames = device_extensions};
    VkDevice device;
    CHECK(vkCreateDevice(physical, &dci, NULL, &device));
    VkQueue queue;
    vkGetDeviceQueue(device, family, 0, &queue);
    VkCommandPoolCreateInfo pci = {.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
        .queueFamilyIndex = family};
    VkCommandPool pool;
    CHECK(vkCreateCommandPool(device, &pci, NULL, &pool));
    VkCommandBufferAllocateInfo cai = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        .commandPool = pool, .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY, .commandBufferCount = 1};
    VkCommandBuffer cmd;
    CHECK(vkAllocateCommandBuffers(device, &cai, &cmd));
    VkCommandBufferBeginInfo begin = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    CHECK(vkBeginCommandBuffer(cmd, &begin));
    CHECK(vkEndCommandBuffer(cmd));
    VkSemaphoreTypeCreateInfo type = {.sType = VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO,
        .semaphoreType = VK_SEMAPHORE_TYPE_TIMELINE};
    VkSemaphoreCreateInfo sci = {.sType = VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO, .pNext = &type};
    VkSemaphore semaphore;
    CHECK(vkCreateSemaphore(device, &sci, NULL, &semaphore));
    VkSemaphore completed;
    CHECK(vkCreateSemaphore(device, &sci, NULL, &completed));
    VkFenceCreateInfo fci = {.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    VkFence fence;
    CHECK(vkCreateFence(device, &fci, NULL, &fence));
    uint64_t value = 1;
    VkTimelineSemaphoreSubmitInfo tsi = {.sType = VK_STRUCTURE_TYPE_TIMELINE_SEMAPHORE_SUBMIT_INFO,
        .waitSemaphoreValueCount = 1, .pWaitSemaphoreValues = &value,
        .signalSemaphoreValueCount = 1, .pSignalSemaphoreValues = &value};
    VkPipelineStageFlags stage = VK_PIPELINE_STAGE_ALL_COMMANDS_BIT;
    VkSubmitInfo submit = {.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO, .pNext = &tsi,
        .waitSemaphoreCount = 1, .pWaitSemaphores = &semaphore, .pWaitDstStageMask = &stage,
        .commandBufferCount = empty_submit ? 0 : 1, .pCommandBuffers = &cmd,
        .signalSemaphoreCount = 1, .pSignalSemaphores = &completed};
    if (submit2) {
        VkSemaphoreSubmitInfo wait = {.sType = VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
            .semaphore = semaphore, .value = 1, .stageMask = VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT};
        VkSemaphoreSubmitInfo done = {.sType = VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
            .semaphore = completed, .value = 1, .stageMask = VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT};
        VkCommandBufferSubmitInfo command = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
            .commandBuffer = cmd};
        VkSubmitInfo2 info = {.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
            .waitSemaphoreInfoCount = 1, .pWaitSemaphoreInfos = &wait,
            .commandBufferInfoCount = empty_submit ? 0 : 1, .pCommandBufferInfos = &command,
            .signalSemaphoreInfoCount = 1, .pSignalSemaphoreInfos = &done};
        CHECK(vkQueueSubmit2(queue, 1, &info, fence));
    } else {
        CHECK(vkQueueSubmit(queue, 1, &submit, fence));
    }
    int failed = 0;
    for (unsigned second = 0; second < hold_seconds; second++) {
        sleep(1);
        uint64_t counter;
        CHECK(vkGetSemaphoreCounterValue(device, semaphore, &counter));
        uint64_t output;
        CHECK(vkGetSemaphoreCounterValue(device, completed, &output));
        VkResult status = vkGetFenceStatus(device, fence);
        VkResult waited = vkWaitForFences(device, 1, &fence, VK_TRUE, 0);
        fprintf(stderr, "pending control: hold=%u fence=%d wait=%d semaphore=%llu output=%llu\n",
                second + 1, status, waited, (unsigned long long)counter,
                (unsigned long long)output);
        if (status != VK_NOT_READY || waited != VK_TIMEOUT || counter != 0 || output != 0)
            failed = 1;
    }
    VkSemaphoreSignalInfo signal = {.sType = VK_STRUCTURE_TYPE_SEMAPHORE_SIGNAL_INFO,
        .semaphore = semaphore, .value = 1};
    CHECK(vkSignalSemaphore(device, &signal));
    CHECK(vkWaitForFences(device, 1, &fence, VK_TRUE, 10000000000ull));
    uint64_t output;
    CHECK(vkGetSemaphoreCounterValue(device, completed, &output));
    if (output != 1) failed = 1;
    vkDestroyFence(device, fence, NULL);
    vkDestroySemaphore(device, semaphore, NULL);
    vkDestroySemaphore(device, completed, NULL);
    vkDestroyCommandPool(device, pool, NULL);
    vkDestroyDevice(device, NULL);
    vkDestroyInstance(instance, NULL);
    fprintf(stderr, "pending release native control: %s\n", failed ? "FAIL" : "PASS");
    return failed;
}
