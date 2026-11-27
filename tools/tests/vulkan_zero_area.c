/* Defensive WSI regression: a bad minimized extent must not kill the worker.
 * Run natively in the AArch64 guest against exactly one explicit Venus ICD.
 * Zero extents violate Vulkan valid usage; this tests containment, not CTS.
 */
#define VK_USE_PLATFORM_XCB_KHR
#include <vulkan/vulkan.h>
#include <xcb/xcb.h>
#include <stdio.h>
#include <stdlib.h>

#define CHECK(call) do { VkResult r = (call); if (r != VK_SUCCESS) { \
    fprintf(stderr, "%s: %d\n", #call, r); return 1; } } while (0)

int main(void)
{
    setvbuf(stdout, NULL, _IONBF, 0);
    xcb_connection_t *connection = xcb_connect(NULL, NULL);
    if (xcb_connection_has_error(connection)) return 2;
    xcb_screen_t *screen = xcb_setup_roots_iterator(xcb_get_setup(connection)).data;
    xcb_window_t window = xcb_generate_id(connection);
    xcb_create_window(connection, XCB_COPY_FROM_PARENT, window, screen->root,
        0, 0, 64, 64, 0, XCB_WINDOW_CLASS_INPUT_OUTPUT, screen->root_visual, 0, NULL);
    xcb_map_window(connection, window);
    xcb_flush(connection);
    const char *extensions[] = {VK_KHR_SURFACE_EXTENSION_NAME, VK_KHR_XCB_SURFACE_EXTENSION_NAME};
    VkInstanceCreateInfo instance_info = {.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        .enabledExtensionCount = 2, .ppEnabledExtensionNames = extensions};
    VkInstance instance;
    CHECK(vkCreateInstance(&instance_info, NULL, &instance));
    VkXcbSurfaceCreateInfoKHR surface_info = {.sType = VK_STRUCTURE_TYPE_XCB_SURFACE_CREATE_INFO_KHR,
        .connection = connection, .window = window};
    VkSurfaceKHR surface;
    CHECK(vkCreateXcbSurfaceKHR(instance, &surface_info, NULL, &surface));
    uint32_t count = 1;
    VkPhysicalDevice physical;
    CHECK(vkEnumeratePhysicalDevices(instance, &count, &physical));
    uint32_t queue_count = 0, family = UINT32_MAX;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &queue_count, NULL);
    VkQueueFamilyProperties *queues = calloc(queue_count, sizeof(*queues));
    if (!queues) return 2;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &queue_count, queues);
    for (uint32_t i = 0; i < queue_count; ++i) {
        VkBool32 supported;
        CHECK(vkGetPhysicalDeviceSurfaceSupportKHR(physical, i, surface, &supported));
        if (supported && (queues[i].queueFlags & VK_QUEUE_GRAPHICS_BIT)) { family = i; break; }
    }
    free(queues);
    if (family == UINT32_MAX) return 2;
    float priority = 1;
    VkDeviceQueueCreateInfo queue_info = {.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex = family, .queueCount = 1, .pQueuePriorities = &priority};
    const char *device_extensions[] = {VK_KHR_SWAPCHAIN_EXTENSION_NAME};
    VkDeviceCreateInfo device_info = {.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .queueCreateInfoCount = 1, .pQueueCreateInfos = &queue_info,
        .enabledExtensionCount = 1, .ppEnabledExtensionNames = device_extensions};
    VkDevice device;
    CHECK(vkCreateDevice(physical, &device_info, NULL, &device));
    VkSurfaceCapabilitiesKHR caps;
    CHECK(vkGetPhysicalDeviceSurfaceCapabilitiesKHR(physical, surface, &caps));
    count = 1;
    VkSurfaceFormatKHR format;
    VkResult formats = vkGetPhysicalDeviceSurfaceFormatsKHR(physical, surface, &count, &format);
    if (formats != VK_SUCCESS && formats != VK_INCOMPLETE) return 2;
    VkSwapchainCreateInfoKHR info = {.sType = VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,
        .surface = surface, .minImageCount = caps.minImageCount,
        .imageFormat = format.format, .imageColorSpace = format.colorSpace,
        .imageExtent = {64, 64}, .imageArrayLayers = 1,
        .imageUsage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
        .imageSharingMode = VK_SHARING_MODE_EXCLUSIVE, .preTransform = caps.currentTransform,
        .compositeAlpha = VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR,
        .presentMode = VK_PRESENT_MODE_FIFO_KHR, .clipped = VK_TRUE};
    VkImageCreateInfo image_info = {.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
        .imageType = VK_IMAGE_TYPE_2D, .format = format.format,
        .extent = {64, 64, 1}, .mipLevels = 1, .arrayLayers = 1,
        .samples = VK_SAMPLE_COUNT_1_BIT, .tiling = VK_IMAGE_TILING_OPTIMAL,
        .usage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT};
    for (unsigned i = 0; i < 12; ++i) {
        image_info.extent = (VkExtent3D){64, 64, 1};
        if (i % 3 == 0) image_info.extent.width = 0;
        if (i % 3 == 1) image_info.extent.height = 0;
        if (i % 3 == 2) image_info.extent.depth = 0;
        VkImage image = VK_NULL_HANDLE;
        VkResult result = vkCreateImage(device, &image_info, NULL, &image);
        printf("zero-image %ux%ux%u: %d\n", image_info.extent.width,
            image_info.extent.height, image_info.extent.depth, result);
        if (result != VK_ERROR_FORMAT_NOT_SUPPORTED || image != VK_NULL_HANDLE) return 4;
    }
    VkSwapchainKHR old;
    CHECK(vkCreateSwapchainKHR(device, &info, NULL, &old));
    info.oldSwapchain = old;
    for (unsigned i = 0; i < 12; ++i) {
        info.imageExtent.width = i % 3 == 2 ? 64 : 0;
        info.imageExtent.height = i % 3 == 1 ? 64 : 0;
        VkSwapchainKHR bad = VK_NULL_HANDLE;
        VkResult result = vkCreateSwapchainKHR(device, &info, NULL, &bad);
        printf("zero-area %ux%u: %d\n", info.imageExtent.width, info.imageExtent.height, result);
        if (result != VK_ERROR_OUT_OF_DATE_KHR) return 3;
    }
    info.imageExtent = (VkExtent2D){64, 64};
    VkSwapchainKHR restored;
    CHECK(vkCreateSwapchainKHR(device, &info, NULL, &restored));
    count = 0;
    CHECK(vkGetSwapchainImagesKHR(device, restored, &count, NULL));
    printf("restored swapchain: %u images\n", count);
    vkDestroySwapchainKHR(device, restored, NULL);
    vkDestroySwapchainKHR(device, old, NULL);
    vkDestroyDevice(device, NULL);
    vkDestroySurfaceKHR(instance, surface, NULL);
    vkDestroyInstance(instance, NULL);
    CHECK(vkCreateInstance(&instance_info, NULL, &instance));
    vkDestroyInstance(instance, NULL);
    xcb_destroy_window(connection, window);
    xcb_disconnect(connection);
    puts("zero-area containment and new instance: OK");
    return 0;
}
