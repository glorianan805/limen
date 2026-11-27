/* SPDX-License-Identifier: MIT
 * Allocation/capability diagnostic, usable on the host or Venus guest.
 * Always use an explicit VK_DRIVER_FILES and capture the loader's trace.
 */
#include <vulkan/vulkan.h>
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>

#define REQUIRE(x) do { VkResult r = (x); if (r) { \
    fprintf(stderr, "%s: %d\n", #x, r); return 1; } } while (0)
int main(int argc, char **argv) {
    if (argc != 2) return 2;
    void *lib = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    if (!lib) { fprintf(stderr, "%s\n", dlerror()); return 2; }
    PFN_vkGetInstanceProcAddr gipa = (void *)dlsym(lib, "vkGetInstanceProcAddr");
    PFN_vkCreateInstance create = (void *)gipa(NULL, "vkCreateInstance");
    VkApplicationInfo app = {.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .pApplicationName = "limen-depth-probe", .apiVersion = VK_API_VERSION_1_4};
    VkInstanceCreateInfo ici = {.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        .pApplicationInfo = &app};
    VkInstance instance;
    REQUIRE(create(&ici, NULL, &instance));
#define IFN(n) PFN_vk##n n = (void *)gipa(instance, "vk" #n)
    IFN(EnumeratePhysicalDevices); IFN(GetPhysicalDeviceProperties2);
    IFN(GetPhysicalDeviceFormatProperties2); IFN(GetPhysicalDeviceImageFormatProperties2);
    IFN(GetPhysicalDeviceQueueFamilyProperties); IFN(CreateDevice); IFN(DestroyInstance);
    IFN(GetPhysicalDeviceFeatures2);
    uint32_t count = 1; VkPhysicalDevice physical;
    REQUIRE(EnumeratePhysicalDevices(instance, &count, &physical));
    VkPhysicalDeviceTransformFeedbackPropertiesEXT xfb = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TRANSFORM_FEEDBACK_PROPERTIES_EXT};
    VkPhysicalDeviceDriverProperties driver = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES, .pNext = &xfb};
    VkPhysicalDeviceProperties2 props = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext = &driver};
    GetPhysicalDeviceProperties2(physical, &props);
    printf("driver=%s id=%u xfb_buffers=%u streams=%u buffer_size=%llu buffer_data=%u stride=%u\n",
        driver.driverName, driver.driverID, xfb.maxTransformFeedbackBuffers,
        xfb.maxTransformFeedbackStreams, (unsigned long long)xfb.maxTransformFeedbackBufferSize,
        xfb.maxTransformFeedbackBufferDataSize, xfb.maxTransformFeedbackBufferDataStride);
    count = 0; GetPhysicalDeviceQueueFamilyProperties(physical, &count, NULL);
    VkQueueFamilyProperties *families = calloc(count, sizeof(*families));
    GetPhysicalDeviceQueueFamilyProperties(physical, &count, families);
    uint32_t family = 0;
    while (family < count && !(families[family].queueFlags & VK_QUEUE_GRAPHICS_BIT)) family++;
    free(families); if (family == count) return 1;
    float priority = 1;
    VkDeviceQueueCreateInfo q = {.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex = family, .queueCount = 1, .pQueuePriorities = &priority};
    VkPhysicalDeviceVulkan14Features supported = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_4_FEATURES};
    VkPhysicalDeviceFeatures2 features = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
        .pNext = &supported};
    GetPhysicalDeviceFeatures2(physical, &features);
    printf("shaderFloat64=%u shaderInt64=%u robustBufferAccess=%u\n",
        features.features.shaderFloat64, features.features.shaderInt64,
        features.features.robustBufferAccess);
    VkPhysicalDeviceVulkan14Features enabled = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_4_FEATURES,
        .hostImageCopy = supported.hostImageCopy};
    VkDeviceCreateInfo dci = {.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .pNext = &enabled,
        .queueCreateInfoCount = 1, .pQueueCreateInfos = &q};
    VkDevice device; REQUIRE(CreateDevice(physical, &dci, NULL, &device));
    PFN_vkGetDeviceProcAddr gdpa = (void *)gipa(instance, "vkGetDeviceProcAddr");
#define DFN(n) PFN_vk##n n = (void *)gdpa(device, "vk" #n)
    DFN(CreateImage); DFN(DestroyImage); DFN(DestroyDevice);
    DFN(GetImageMemoryRequirements);
    unsigned invalid = 0;
    const VkFormat formats[] = {VK_FORMAT_X8_D24_UNORM_PACK32, VK_FORMAT_D24_UNORM_S8_UINT,
        VK_FORMAT_D32_SFLOAT, VK_FORMAT_D32_SFLOAT_S8_UINT};
    for (unsigned f = 0; f < sizeof(formats)/sizeof(formats[0]); f++) {
        VkFormatProperties2 fp = {.sType = VK_STRUCTURE_TYPE_FORMAT_PROPERTIES_2};
        GetPhysicalDeviceFormatProperties2(physical, formats[f], &fp);
        printf("format=%d linear=0x%x optimal=0x%x\n", formats[f],
            fp.formatProperties.linearTilingFeatures, fp.formatProperties.optimalTilingFeatures);
        for (unsigned variant = 0; variant < (enabled.hostImageCopy ? 4u : 2u); variant++) {
            unsigned t = variant % 2;
            VkPhysicalDeviceImageFormatInfo2 fi = {
                .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2,
                .format = formats[f], .type = VK_IMAGE_TYPE_2D, .tiling = t,
                .usage = VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT | VK_IMAGE_USAGE_SAMPLED_BIT |
                         VK_IMAGE_USAGE_TRANSFER_SRC_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT};
            if (variant >= 2) fi.usage |= VK_IMAGE_USAGE_HOST_TRANSFER_BIT;
            VkImageFormatProperties2 ip = {.sType = VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2};
            VkResult result = GetPhysicalDeviceImageFormatProperties2(physical, &fi, &ip);
            printf("query format=%d tiling=%u usage=0x%x result=%d\n", formats[f], t, fi.usage, result);
            if (result != VK_SUCCESS) continue; /* Never create a known unsupported image. */
            VkImageCreateInfo ci = {.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                .imageType = fi.type, .format = fi.format, .extent = {400,300,1},
                .mipLevels = 1, .arrayLayers = 1, .samples = VK_SAMPLE_COUNT_1_BIT,
                .tiling = fi.tiling, .usage = fi.usage};
            VkImage image;
            result = CreateImage(device, &ci, NULL, &image);
            printf("create format=%d tiling=%u result=%d\n", formats[f], t, result);
            if (result == VK_SUCCESS) {
                VkMemoryRequirements memory;
                GetImageMemoryRequirements(device, image, &memory);
                printf("requirements format=%d usage=0x%x memory_bits=0x%x bytes=%llu\n",
                    formats[f], fi.usage, memory.memoryTypeBits, (unsigned long long)memory.size);
                invalid += !memory.memoryTypeBits;
                DestroyImage(device, image, NULL);
            } else invalid++;
        }
    }
    DestroyDevice(device, NULL); DestroyInstance(instance, NULL); dlclose(lib);
    printf("invalid_supported_allocations=%u\n", invalid);
    return invalid ? 1 : 0;
}
