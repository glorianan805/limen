/* Deterministic MoltenVK residency-set retirement race reproducer.
 *
 * Vulkan creates the MoltenVK-owned resident base texture. A retainedReferences
 * = NO Metal command buffer from MoltenVK's own queue consumes that texture
 * indirectly through a raw Metal3-style MTLResourceID. GPU start/end timestamp
 * samples prove the texture-consuming compute encoder is actively executing
 * when Vulkan destroys the image and MoltenVK retires the base texture.
 *
 * This is a MoltenVK implementation-lifetime regression test, not a Vulkan
 * application-lifetime conformance test.
 */
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

#include <dispatch/dispatch.h>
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
        return 2; \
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
            .pApplicationName = "limen-moltenvk-residency-inflight",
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
        VkExportMetalObjectsInfoEXT exports = {
            .sType = VK_STRUCTURE_TYPE_EXPORT_METAL_OBJECTS_INFO_EXT,
            .pNext = &device_export,
        };
        vkExportMetalObjectsEXT(device, &exports);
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
            .usage = VK_IMAGE_USAGE_TRANSFER_SRC_BIT |
                     VK_IMAGE_USAGE_SAMPLED_BIT |
                     VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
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
        id<MTLTexture> texture = texture_export.mtlTexture; /* borrowed */
        if (!texture || texture.parentTexture != nil) {
            fprintf(stderr, "expected base MTLTexture, texture=%p parent=%p\n",
                    texture, texture ? texture.parentTexture : nil);
            return 2;
        }

        fprintf(stderr,
                "CREATE queue=%p base_texture=%p parent=%p storage=%lu pixelFormat=%lu "
                "size=%lux%lu usage=0x%lx\n",
                mtl_queue, texture, texture.parentTexture,
                (unsigned long)texture.storageMode,
                (unsigned long)texture.pixelFormat,
                (unsigned long)texture.width,
                (unsigned long)texture.height,
                (unsigned long)texture.usage);

        /*
         * Reproduce MoltenVK's Metal3 descriptor shape exactly enough for the
         * lifetime edge: descriptor memory contains only the raw MTLResourceID,
         * and useResource() declares the texture as an indirect dependency.
         *
         * The compute pass has timestamp samples at both encoder boundaries.
         * We destroy only after the start sample is visible and while the end
         * sample is still absent, which proves the texture-consuming encoder is
         * executing. No CPU sleep is used as the correctness condition.
         */
        static const NSUInteger thread_count = 4u * 1024u * 1024u;
        static const NSUInteger reads_per_thread = 256u;
        NSString *source =
            @"#include <metal_stdlib>\n"
             "using namespace metal;\n"
             "struct Args { texture2d<float, access::read> tex [[id(0)]]; };\n"
             "kernel void stress(constant Args& args [[buffer(0)]], "
             "device uint* out [[buffer(1)]], uint gid [[thread_position_in_grid]]) { "
             "float acc = 0.0f; "
             "uint x0 = gid % 1280u; uint y0 = (gid / 1280u) % 720u; "
             "for (uint i = 0; i < 256u; ++i) { "
             "uint2 p = uint2((x0 + i * 17u) % 1280u, (y0 + i * 31u) % 720u); "
             "acc += args.tex.read(p).x; "
             "} "
             "out[gid] = as_type<uint>(acc); }\n";
        NSError *metal_error = nil;
        id<MTLLibrary> library = [mtl_device newLibraryWithSource:source
                                                         options:nil
                                                           error:&metal_error];
        if (!library) {
            fprintf(stderr, "Metal library compile failed: %s\n",
                    metal_error.localizedDescription.UTF8String);
            return 2;
        }
        id<MTLFunction> stress_function = [library newFunctionWithName:@"stress"];
        id<MTLComputePipelineState> stress_pipeline =
            [mtl_device newComputePipelineStateWithFunction:stress_function error:&metal_error];
        id<MTLArgumentEncoder> argument_encoder =
            [stress_function newArgumentEncoderWithBufferIndex:0];
        if (!stress_function || !stress_pipeline || !argument_encoder) {
            fprintf(stderr, "Metal compute setup failed: %s\n",
                    metal_error ? metal_error.localizedDescription.UTF8String : "unknown");
            return 2;
        }

        id<MTLBuffer> argument_buffer =
            [mtl_device newBufferWithLength:argument_encoder.encodedLength
                                   options:MTLResourceStorageModeShared];
        id<MTLBuffer> output =
            [mtl_device newBufferWithLength:thread_count * sizeof(uint32_t)
                                   options:MTLResourceStorageModeShared];
        if (!argument_buffer || !output) {
            fputs("failed to create Metal buffers\n", stderr);
            return 2;
        }

        MTLResourceID resource_id = texture.gpuResourceID;
        memcpy(argument_buffer.contents, &resource_id, sizeof(resource_id));

        id<MTLCounterSet> timestamp_set = nil;
        for (id<MTLCounterSet> counter_set in mtl_device.counterSets) {
            if ([counter_set.name isEqualToString:MTLCommonCounterSetTimestamp]) {
                timestamp_set = counter_set;
                break;
            }
        }
        if (!timestamp_set ||
            ![mtl_device supportsCounterSampling:MTLCounterSamplingPointAtStageBoundary]) {
            fputs("timestamp stage-boundary counter sampling unavailable\n", stderr);
            return 2;
        }
        MTLCounterSampleBufferDescriptor *counter_desc =
            [[MTLCounterSampleBufferDescriptor alloc] init];
        counter_desc.counterSet = timestamp_set;
        counter_desc.storageMode = MTLStorageModeShared;
        counter_desc.sampleCount = 2;
        id<MTLCounterSampleBuffer> counter_buffer =
            [mtl_device newCounterSampleBufferWithDescriptor:counter_desc error:&metal_error];
        [counter_desc release];
        if (!counter_buffer) {
            fprintf(stderr, "counter sample buffer creation failed: %s\n",
                    metal_error.localizedDescription.UTF8String);
            return 2;
        }

        [argument_encoder release];
        [stress_function release];
        [library release];

        MTLCommandBufferDescriptor *descriptor = [[MTLCommandBufferDescriptor alloc] init];
        descriptor.retainedReferences = NO;
        id<MTLCommandBuffer> command_buffer =
            [mtl_queue commandBufferWithDescriptor:descriptor];
        [descriptor release];
        if (!command_buffer) {
            fputs("failed to create Metal command buffer\n", stderr);
            return 2;
        }
        command_buffer.label = @"Limen residency active-encoder reproducer";

        MTLComputePassDescriptor *compute_pass = [MTLComputePassDescriptor computePassDescriptor];
        compute_pass.sampleBufferAttachments[0].sampleBuffer = counter_buffer;
        compute_pass.sampleBufferAttachments[0].startOfEncoderSampleIndex = 0;
        compute_pass.sampleBufferAttachments[0].endOfEncoderSampleIndex = 1;
        id<MTLComputeCommandEncoder> compute =
            [command_buffer computeCommandEncoderWithDescriptor:compute_pass];
        [compute setComputePipelineState:stress_pipeline];
        [compute setBuffer:argument_buffer offset:0 atIndex:0];
        [compute setBuffer:output offset:0 atIndex:1];
        [compute useResource:texture usage:MTLResourceUsageRead];
        [compute dispatchThreads:MTLSizeMake(thread_count, 1, 1)
             threadsPerThreadgroup:MTLSizeMake(256, 1, 1)];
        [compute endEncoding];

        fprintf(stderr,
                "COMMIT cb=%p retainedReferences=NO threads=%lu reads_per_thread=%lu\n",
                command_buffer,
                (unsigned long)thread_count,
                (unsigned long)reads_per_thread);
        [command_buffer commit];

        uint64_t start_timestamp = 0;
        uint64_t end_timestamp = 0;
        bool observed_active_window = false;
        for (uint32_t attempt = 0; attempt < 100000; ++attempt) {
            NSData *resolved = [counter_buffer resolveCounterRange:NSMakeRange(0, 2)];
            if (resolved.length >= 2 * sizeof(MTLCounterResultTimestamp)) {
                const MTLCounterResultTimestamp *samples =
                    (const MTLCounterResultTimestamp *)resolved.bytes;
                start_timestamp = samples[0].timestamp;
                end_timestamp = samples[1].timestamp;
                bool start_valid =
                    start_timestamp != 0 && start_timestamp != MTLCounterErrorValue;
                bool end_valid = end_timestamp != 0 && end_timestamp != MTLCounterErrorValue;
                if (start_valid && !end_valid) {
                    observed_active_window = true;
                    break;
                }
                if (start_valid && end_valid) break;
            }
            usleep(100);
        }
        if (!observed_active_window) {
            fprintf(stderr,
                    "ACTIVE_WINDOW_MISSED start=%llu end=%llu cb_status=%ld error=%s\n",
                    (unsigned long long)start_timestamp,
                    (unsigned long long)end_timestamp,
                    (long)command_buffer.status,
                    command_buffer.error ? command_buffer.error.localizedDescription.UTF8String : "none");
            [command_buffer waitUntilCompleted];
            return 2;
        }
        fprintf(stderr,
                "CHECKPOINT start=%llu end=not-yet-written cb=%p status=%ld; compute encoder is executing\n",
                (unsigned long long)start_timestamp,
                command_buffer,
                (long)command_buffer.status);

        fprintf(stderr, "DESTROY_BEGIN image=%p base_texture=%p cb=%p\n",
                (void*)image, texture, command_buffer);
        vkDestroyImage(device, image, NULL);
        fprintf(stderr, "DESTROY_IMAGE_RETURNED cb_status=%ld\n", (long)command_buffer.status);
        vkFreeMemory(device, image_memory, NULL);
        fputs("FREE_MEMORY_RETURNED\n", stderr);

        [command_buffer waitUntilCompleted];
        fprintf(stderr, "COMPLETE cb=%p status=%ld error=%s\n",
                command_buffer,
                (long)command_buffer.status,
                command_buffer.error ? command_buffer.error.localizedDescription.UTF8String : "none");

        [counter_buffer release];
        [stress_pipeline release];
        [argument_buffer release];
        [output release];

        vkDestroyDevice(device, NULL);
        vkDestroyInstance(instance, NULL);

        if (command_buffer.status == MTLCommandBufferStatusError || command_buffer.error) {
            fputs("REPRODUCED: command buffer failed after base-texture retirement\n", stderr);
            return 1;
        }

        fputs("NO_FAILURE: canonical lifetime error was not reproduced\n", stderr);
        return 0;
    }
}
