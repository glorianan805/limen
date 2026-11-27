/* Deterministic MoltenVK residency-set retirement race reproducer.
 *
 * Vulkan creates the MoltenVK-owned resident base texture. A retainedReferences
 * = NO Metal command buffer from MoltenVK's own residency-set-attached queue
 * consumes the texture indirectly through the same raw MTLResourceID shape used
 * by Metal3 argument buffers. A GPU-side shared-event checkpoint immediately
 * precedes a finite texture workload. The CPU destroys the VkImage only after
 * that checkpoint is observed and while the command buffer is still in flight.
 * A MoltenVK-owned Vulkan no-op is queued behind that native command buffer; it
 * does not touch the image, and exists only to provide the documented tracked
 * retirement serial whose completion is ordered after the active Metal work.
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
         * Match MoltenVK's Metal3 descriptor path on a residency-set device:
         * descriptor memory contains the raw MTLResourceID and there is no
         * per-resource -useResource: call. The finite workload is intentionally
         * long enough that the command buffer remains non-complete after the GPU
         * signals the checkpoint immediately before the texture encoder. The
         * checkpoint is event-driven; no CPU sleep is part of the ordering.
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
        fprintf(stderr,
                "RESOURCE_ID base_texture=%p resource_id=0x%llx argument_buffer=%p\n",
                texture, (unsigned long long)resource_id._impl, argument_buffer);

        id<MTLSharedEvent> checkpoint = [mtl_device newSharedEvent];
        if (!checkpoint) { fputs("shared-event creation failed\n", stderr); return 2; }
        checkpoint.signaledValue = 0;

        dispatch_semaphore_t checkpoint_seen = dispatch_semaphore_create(0);
        MTLSharedEventListener *checkpoint_listener =
            [[MTLSharedEventListener alloc] initWithDispatchQueue:
                dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0)];
        [checkpoint notifyListener:checkpoint_listener
                        atValue:1
                          block:^(id<MTLSharedEvent> event, uint64_t value) {
            fprintf(stderr, "CHECKPOINT_NOTIFY event=%p value=%llu\n",
                    event, (unsigned long long)value);
            dispatch_semaphore_signal(checkpoint_seen);
        }];

        [argument_encoder release];
        [stress_function release];
        [library release];

        MTLCommandBufferDescriptor *descriptor = [[MTLCommandBufferDescriptor alloc] init];
        descriptor.retainedReferences = NO;
        descriptor.errorOptions |= MTLCommandBufferErrorOptionEncoderExecutionStatus;
        id<MTLCommandBuffer> command_buffer =
            [mtl_queue commandBufferWithDescriptor:descriptor];
        [descriptor release];
        if (!command_buffer) {
            fputs("failed to create Metal command buffer\n", stderr);
            return 2;
        }
        command_buffer.label = @"Limen residency active-encoder reproducer";

        [command_buffer encodeSignalEvent:checkpoint value:1];
        id<MTLComputeCommandEncoder> compute = [command_buffer computeCommandEncoder];
        [compute setComputePipelineState:stress_pipeline];
        [compute setBuffer:argument_buffer offset:0 atIndex:0];
        [compute setBuffer:output offset:0 atIndex:1];
        [compute dispatchThreads:MTLSizeMake(thread_count, 1, 1)
             threadsPerThreadgroup:MTLSizeMake(256, 1, 1)];
        [compute endEncoding];

        [command_buffer addCompletedHandler:^(id<MTLCommandBuffer> completed_cb) {
            fprintf(stderr,
                    "COMPLETION_HANDLER cb=%p status=%ld code=%ld error=%s\n",
                    completed_cb, (long)completed_cb.status,
                    (long)completed_cb.error.code,
                    completed_cb.error ? completed_cb.error.localizedDescription.UTF8String : "none");
        }];
        fprintf(stderr,
                "COMMIT_BEGIN queue=%p cb=%p retainedReferences=NO resource_id=0x%llx "
                "checkpoint=%llu threads=%lu reads_per_thread=%lu\n",
                mtl_queue, command_buffer, (unsigned long long)resource_id._impl,
                (unsigned long long)checkpoint.signaledValue,
                (unsigned long)thread_count, (unsigned long)reads_per_thread);
        [command_buffer commit];
        fprintf(stderr, "COMMIT_RETURN cb=%p status=%ld checkpoint=%llu\n",
                command_buffer, (long)command_buffer.status,
                (unsigned long long)checkpoint.signaledValue);

        /*
         * Queue one MoltenVK-owned no-op behind the native reproducer command buffer.
         * This does not touch the target texture. It only supplies the production
         * retirement tracker with a serial whose queue-order completion proves that
         * all earlier work on this same Metal queue has retired.
         */
        VkCommandPoolCreateInfo pool_info = {
            .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            .queueFamilyIndex = queue_family,
        };
        VkCommandPool command_pool = VK_NULL_HANDLE;
        CHECK(vkCreateCommandPool(device, &pool_info, NULL, &command_pool));

        VkCommandBufferAllocateInfo command_info = {
            .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            .commandPool = command_pool,
            .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            .commandBufferCount = 1,
        };
        VkCommandBuffer tracked_no_op = VK_NULL_HANDLE;
        CHECK(vkAllocateCommandBuffers(device, &command_info, &tracked_no_op));
        VkCommandBufferBeginInfo begin_info = {
            .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            .flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
        };
        CHECK(vkBeginCommandBuffer(tracked_no_op, &begin_info));
        CHECK(vkEndCommandBuffer(tracked_no_op));
        VkCommandBufferSubmitInfo cb_submit = {
            .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
            .commandBuffer = tracked_no_op,
        };
        VkSubmitInfo2 submit_info = {
            .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
            .commandBufferInfoCount = 1,
            .pCommandBufferInfos = &cb_submit,
        };
        CHECK(vkQueueSubmit2(queue, 1, &submit_info, VK_NULL_HANDLE));
        fputs("TRACKED_NO_OP_COMMITTED behind native active-encoder command buffer\n", stderr);

        long checkpoint_wait = dispatch_semaphore_wait(
            checkpoint_seen, dispatch_time(DISPATCH_TIME_NOW, 5ull * NSEC_PER_SEC));
        if (checkpoint_wait != 0 || checkpoint.signaledValue < 1) {
            fprintf(stderr, "CHECKPOINT_MISSED value=%llu cb_status=%ld error=%s\n",
                    (unsigned long long)checkpoint.signaledValue, (long)command_buffer.status,
                    command_buffer.error ? command_buffer.error.localizedDescription.UTF8String : "none");
            [command_buffer waitUntilCompleted];
            return 2;
        }
        fprintf(stderr,
                "CHECKPOINT_SIGNAL value=%llu cb=%p status=%ld; texture workload follows checkpoint\n",
                (unsigned long long)checkpoint.signaledValue, command_buffer,
                (long)command_buffer.status);
        if (command_buffer.status == MTLCommandBufferStatusCompleted ||
            command_buffer.status == MTLCommandBufferStatusError) {
            fprintf(stderr, "CHECKPOINT_TOO_LATE status=%ld\n", (long)command_buffer.status);
            return 2;
        }

        fprintf(stderr,
                "DESTROY_BEGIN image=%p base_texture=%p resource_id=0x%llx cb=%p "
                "status=%ld checkpoint=%llu\n",
                (void*)image, texture, (unsigned long long)resource_id._impl,
                command_buffer, (long)command_buffer.status,
                (unsigned long long)checkpoint.signaledValue);
        vkDestroyImage(device, image, NULL);
        fprintf(stderr, "DESTROY_IMAGE_RETURNED cb_status=%ld\n", (long)command_buffer.status);
        vkFreeMemory(device, image_memory, NULL);
        fputs("FREE_MEMORY_RETURNED\n", stderr);

        [command_buffer waitUntilCompleted];
        fprintf(stderr, "COMPLETE cb=%p status=%ld code=%ld error=%s\n",
                command_buffer, (long)command_buffer.status,
                (long)command_buffer.error.code,
                command_buffer.error ? command_buffer.error.localizedDescription.UTF8String : "none");
        CHECK(vkQueueWaitIdle(queue));
        vkDestroyCommandPool(device, command_pool, NULL);

        [checkpoint_listener release];
        [checkpoint release];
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
