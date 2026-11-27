/* Deterministic MoltenVK base-MTLTexture residency retirement reproducer.
 *
 * A MoltenVK-created image is materialized as a base MTLTexture and therefore
 * entered into MoltenVK's device-wide MTLResidencySet, which is attached to the
 * exported Metal queue. A native Metal command buffer from that exact queue is
 * created with retainedReferences=NO, waits on a shared event, and blits from
 * the base texture. A normal Vulkan no-op is then submitted behind it on the
 * same queue. While both are committed/in flight, vkDestroyImage removes the
 * texture from the residency set and drops MoltenVK ownership.
 *
 * Canonical MoltenVK therefore exposes Metal's unretained-resource lifetime
 * failure deterministically. A bounded MoltenVK retirement fix keeps the base
 * allocation alive until the later tracked Vulkan submission retires; queue
 * ordering guarantees the earlier native command buffer has retired first.
 *
 * The native Metal command buffer is only a deterministic test harness for the
 * underlying residency contract. Production code remains ordinary Vulkan.
 */
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

#include <vulkan/vulkan.h>
#include <vulkan/vulkan_metal.h>

#include <stdint.h>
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

static int has_device_extension(VkPhysicalDevice physical, const char *name) {
    uint32_t count = 0;
    if (vkEnumerateDeviceExtensionProperties(physical, NULL, &count, NULL) != VK_SUCCESS) return 0;
    VkExtensionProperties *properties = calloc(count, sizeof(*properties));
    if (!properties) return 0;
    if (vkEnumerateDeviceExtensionProperties(physical, NULL, &count, properties) != VK_SUCCESS) {
        free(properties);
        return 0;
    }
    int found = 0;
    for (uint32_t i = 0; i < count; ++i) {
        if (!strcmp(properties[i].extensionName, name)) {
            found = 1;
            break;
        }
    }
    free(properties);
    return found;
}

static uint32_t find_memory_type(VkPhysicalDevice physical,
                                 uint32_t type_bits,
                                 VkMemoryPropertyFlags preferred) {
    VkPhysicalDeviceMemoryProperties properties;
    vkGetPhysicalDeviceMemoryProperties(physical, &properties);
    for (uint32_t i = 0; i < properties.memoryTypeCount; ++i) {
        if ((type_bits & (1u << i)) &&
            (properties.memoryTypes[i].propertyFlags & preferred) == preferred) {
            return i;
        }
    }
    for (uint32_t i = 0; i < properties.memoryTypeCount; ++i) {
        if (type_bits & (1u << i)) return i;
    }
    fputs("no compatible memory type\n", stderr);
    exit(2);
}

int main(void) {
    @autoreleasepool {
        VkApplicationInfo app = {
            .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
            .pApplicationName = "limen-moltenvk-residency-native",
            .apiVersion = VK_API_VERSION_1_3,
        };
        VkInstanceCreateInfo instance_info = {
            .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
            .pApplicationInfo = &app,
            .flags = VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,
        };
        VkInstance instance = VK_NULL_HANDLE;
        CHECK(vkCreateInstance(&instance_info, NULL, &instance));

        uint32_t physical_count = 1;
        VkPhysicalDevice physical = VK_NULL_HANDLE;
        CHECK(vkEnumeratePhysicalDevices(instance, &physical_count, &physical));
        if (!physical_count || !physical) {
            fputs("no Vulkan physical device\n", stderr);
            return 2;
        }
        if (!has_device_extension(physical, "VK_KHR_portability_subset") ||
            !has_device_extension(physical, VK_EXT_METAL_OBJECTS_EXTENSION_NAME)) {
            fputs("required MoltenVK Metal export extensions unavailable\n", stderr);
            return 2;
        }

        uint32_t family_count = 0;
        vkGetPhysicalDeviceQueueFamilyProperties(physical, &family_count, NULL);
        VkQueueFamilyProperties *families = calloc(family_count, sizeof(*families));
        if (!families) return 2;
        vkGetPhysicalDeviceQueueFamilyProperties(physical, &family_count, families);
        uint32_t queue_family = UINT32_MAX;
        for (uint32_t i = 0; i < family_count; ++i) {
            if (families[i].queueCount && (families[i].queueFlags & VK_QUEUE_GRAPHICS_BIT)) {
                queue_family = i;
                break;
            }
        }
        free(families);
        if (queue_family == UINT32_MAX) {
            fputs("no graphics queue family\n", stderr);
            return 2;
        }

        float priority = 1.0f;
        VkDeviceQueueCreateInfo queue_info = {
            .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
            .queueFamilyIndex = queue_family,
            .queueCount = 1,
            .pQueuePriorities = &priority,
        };
        const char *extensions[] = {
            "VK_KHR_portability_subset",
            VK_EXT_METAL_OBJECTS_EXTENSION_NAME,
        };
        VkDeviceCreateInfo device_info = {
            .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
            .queueCreateInfoCount = 1,
            .pQueueCreateInfos = &queue_info,
            .enabledExtensionCount = 2,
            .ppEnabledExtensionNames = extensions,
        };
        VkDevice device = VK_NULL_HANDLE;
        CHECK(vkCreateDevice(physical, &device_info, NULL, &device));

        VkQueue queue = VK_NULL_HANDLE;
        vkGetDeviceQueue(device, queue_family, 0, &queue);

        VkExportMetalCommandQueueInfoEXT queue_export = {
            .sType = VK_STRUCTURE_TYPE_EXPORT_METAL_COMMAND_QUEUE_INFO_EXT,
            .queue = queue,
        };
        VkExportMetalDeviceInfoEXT device_export = {
            .sType = VK_STRUCTURE_TYPE_EXPORT_METAL_DEVICE_INFO_EXT,
            .pNext = &queue_export,
        };
        VkExportMetalObjectsInfoEXT metal_exports = {
            .sType = VK_STRUCTURE_TYPE_EXPORT_METAL_OBJECTS_INFO_EXT,
            .pNext = &device_export,
        };
        vkExportMetalObjectsEXT(device, &metal_exports);
        id<MTLDevice> mtl_device = device_export.mtlDevice;
        id<MTLCommandQueue> mtl_queue = queue_export.mtlCommandQueue;
        if (!mtl_device || !mtl_queue) {
            fputs("failed to export MoltenVK Metal device/queue\n", stderr);
            return 2;
        }

        VkImageCreateInfo image_info = {
            .sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
            .imageType = VK_IMAGE_TYPE_2D,
            .format = VK_FORMAT_R8G8B8A8_UNORM,
            .extent = { .width = 1280, .height = 720, .depth = 1 },
            .mipLevels = 1,
            .arrayLayers = 1,
            .samples = VK_SAMPLE_COUNT_1_BIT,
            .tiling = VK_IMAGE_TILING_OPTIMAL,
            .usage = VK_IMAGE_USAGE_TRANSFER_SRC_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT |
                     VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
            .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
            .initialLayout = VK_IMAGE_LAYOUT_UNDEFINED,
        };
        VkImage image = VK_NULL_HANDLE;
        CHECK(vkCreateImage(device, &image_info, NULL, &image));

        VkMemoryRequirements requirements;
        vkGetImageMemoryRequirements(device, image, &requirements);
        VkMemoryAllocateInfo memory_info = {
            .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            .allocationSize = requirements.size,
            .memoryTypeIndex = find_memory_type(
                physical, requirements.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT),
        };
        VkDeviceMemory image_memory = VK_NULL_HANDLE;
        CHECK(vkAllocateMemory(device, &memory_info, NULL, &image_memory));
        CHECK(vkBindImageMemory(device, image, image_memory, 0));

        VkExportMetalTextureInfoEXT texture_export = {
            .sType = VK_STRUCTURE_TYPE_EXPORT_METAL_TEXTURE_INFO_EXT,
            .image = image,
            .plane = VK_IMAGE_ASPECT_COLOR_BIT,
        };
        VkExportMetalObjectsInfoEXT texture_exports = {
            .sType = VK_STRUCTURE_TYPE_EXPORT_METAL_OBJECTS_INFO_EXT,
            .pNext = &texture_export,
        };
        vkExportMetalObjectsEXT(device, &texture_exports);
        id<MTLTexture> texture = texture_export.mtlTexture;   /* borrowed; do not retain */
        if (!texture || texture.parentTexture != nil) {
            fprintf(stderr, "expected resident base MTLTexture, texture=%p parent=%p\n",
                    texture, texture ? texture.parentTexture : nil);
            return 2;
        }
        fprintf(stderr,
                "base_mtl_texture=%p storage=%lu pixelFormat=%lu size=%lux%lu usage=0x%lx\n",
                texture,
                (unsigned long)texture.storageMode,
                (unsigned long)texture.pixelFormat,
                (unsigned long)texture.width,
                (unsigned long)texture.height,
                (unsigned long)texture.usage);

        const NSUInteger bytes_per_row = 1280u * 4u;
        id<MTLBuffer> destination =
            [mtl_device newBufferWithLength:bytes_per_row * 720u
                                   options:MTLResourceStorageModeShared];
        id<MTLSharedEvent> gate = [mtl_device newSharedEvent];
        if (!destination || !gate) {
            fputs("failed to create Metal test resources\n", stderr);
            return 2;
        }
        gate.signaledValue = 0;

        MTLCommandBufferDescriptor *descriptor = [[MTLCommandBufferDescriptor alloc] init];
        descriptor.retainedReferences = NO;
        id<MTLCommandBuffer> native_cb =
            [mtl_queue commandBufferWithDescriptor:descriptor];
        [descriptor release];
        native_cb.label = @"Limen residency retirement native reproducer";
        [native_cb encodeWaitForEvent:gate value:1];

        id<MTLBlitCommandEncoder> blit = [native_cb blitCommandEncoder];
        [blit copyFromTexture:texture
                 sourceSlice:0
                 sourceLevel:0
                sourceOrigin:MTLOriginMake(0, 0, 0)
                  sourceSize:MTLSizeMake(1280, 720, 1)
                    toBuffer:destination
           destinationOffset:0
      destinationBytesPerRow:bytes_per_row
    destinationBytesPerImage:bytes_per_row * 720u];
        [blit endEncoding];
        [native_cb commit];
        fputs("native retainedReferences=NO command buffer committed and gated\n", stderr);

        VkCommandPoolCreateInfo pool_info = {
            .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            .queueFamilyIndex = queue_family,
        };
        VkCommandPool pool = VK_NULL_HANDLE;
        CHECK(vkCreateCommandPool(device, &pool_info, NULL, &pool));

        VkCommandBufferAllocateInfo alloc_info = {
            .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            .commandPool = pool,
            .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            .commandBufferCount = 1,
        };
        VkCommandBuffer no_op = VK_NULL_HANDLE;
        CHECK(vkAllocateCommandBuffers(device, &alloc_info, &no_op));
        VkCommandBufferBeginInfo begin = {
            .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            .flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
        };
        CHECK(vkBeginCommandBuffer(no_op, &begin));
        CHECK(vkEndCommandBuffer(no_op));

        VkCommandBufferSubmitInfo cb_info = {
            .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
            .commandBuffer = no_op,
        };
        VkSubmitInfo2 submit = {
            .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
            .commandBufferInfoCount = 1,
            .pCommandBufferInfos = &cb_info,
        };
        CHECK(vkQueueSubmit2(queue, 1, &submit, VK_NULL_HANDLE));
        fputs("tracked Vulkan no-op committed behind native command buffer\n", stderr);

        vkDestroyImage(device, image, NULL);
        vkFreeMemory(device, image_memory, NULL);
        fputs("destroyed Vulkan image before native Metal completion\n", stderr);

        gate.signaledValue = 1;
        [native_cb waitUntilCompleted];
        fprintf(stderr, "native command buffer status=%ld error=%s\n",
                (long)native_cb.status,
                native_cb.error ? native_cb.error.localizedDescription.UTF8String : "none");

        VkResult idle_result = vkQueueWaitIdle(queue);
        if (idle_result != VK_SUCCESS) {
            fprintf(stderr, "vkQueueWaitIdle failed after native completion: %d\n", idle_result);
            return 1;
        }

        vkDestroyCommandPool(device, pool, NULL);
        [gate release];
        [destination release];

        vkDestroyDevice(device, NULL);
        vkDestroyInstance(instance, NULL);

        if (native_cb.status == MTLCommandBufferStatusError || native_cb.error) {
            fputs("FAIL: native Metal command buffer observed destroyed base texture\n", stderr);
            return 1;
        }
        fputs("PASS: base MTLTexture survived until command-buffer retirement\n", stderr);
        return 0;
    }
}
