/* Deterministic MoltenVK base-texture residency retirement race reproducer.
 *
 * A MoltenVK-created Metal command buffer first reads a 1280x720 RGBA8 image
 * through the Metal3 argument-buffer path, then signals a Vulkan event, then
 * waits on a second host-signaled Vulkan event. The CPU waits until the first
 * event proves the texture use has executed, destroys the Vulkan image while
 * that same Metal command buffer is still in flight, then releases the wait.
 *
 * This deliberately stresses MoltenVK's internal Metal lifetime boundary; it is
 * not a Vulkan application-lifetime conformance test.
 */
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

#include <vulkan/vulkan.h>
#include <vulkan/vulkan_metal.h>

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define CHECK(call) do { \
    VkResult _result = (call); \
    if (_result != VK_SUCCESS) { \
        fprintf(stderr, "%s failed: VkResult=%d line=%d\n", #call, _result, __LINE__); \
        return 1; \
    } \
} while (0)

static uint32_t *read_words(const char *path, size_t *byte_count) {
    FILE *file = fopen(path, "rb");
    if (!file) {
        perror(path);
        exit(2);
    }
    if (fseek(file, 0, SEEK_END) ||
        (*byte_count = (size_t)ftell(file)) == 0 ||
        (*byte_count % sizeof(uint32_t)) != 0 ||
        fseek(file, 0, SEEK_SET)) {
        fputs("invalid SPIR-V file\n", stderr);
        fclose(file);
        exit(2);
    }
    uint32_t *words = malloc(*byte_count);
    if (!words || fread(words, 1, *byte_count, file) != *byte_count) {
        fputs("could not read SPIR-V file\n", stderr);
        fclose(file);
        exit(2);
    }
    fclose(file);
    return words;
}

static uint32_t find_memory_type(VkPhysicalDevice physical,
                                 uint32_t type_bits,
                                 VkMemoryPropertyFlags required,
                                 VkMemoryPropertyFlags forbidden) {
    VkPhysicalDeviceMemoryProperties properties;
    vkGetPhysicalDeviceMemoryProperties(physical, &properties);
    for (uint32_t index = 0; index < properties.memoryTypeCount; ++index) {
        VkMemoryPropertyFlags flags = properties.memoryTypes[index].propertyFlags;
        if ((type_bits & (1u << index)) &&
            (flags & required) == required &&
            !(flags & forbidden)) {
            return index;
        }
    }
    fprintf(stderr, "no memory type required=0x%x forbidden=0x%x\n",
            required, forbidden);
    exit(2);
}

static int has_device_extension(VkPhysicalDevice physical, const char *name) {
    uint32_t count = 0;
    CHECK(vkEnumerateDeviceExtensionProperties(physical, NULL, &count, NULL));
    VkExtensionProperties *properties = calloc(count, sizeof(*properties));
    if (!properties) exit(2);
    CHECK(vkEnumerateDeviceExtensionProperties(physical, NULL, &count, properties));

    int found = 0;
    for (uint32_t index = 0; index < count; ++index) {
        if (!strcmp(properties[index].extensionName, name)) {
            found = 1;
            break;
        }
    }
    free(properties);
    return found;
}

int main(int argc, char **argv) {
    @autoreleasepool {
        if (argc != 2) {
            fprintf(stderr, "usage: %s SHADER_SPV\n", argv[0]);
            return 2;
        }

        VkApplicationInfo application = {
            .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
            .pApplicationName = "limen-moltenvk-residency-retirement",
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
        if (!has_device_extension(physical, "VK_KHR_portability_subset") ||
            !has_device_extension(physical, VK_EXT_METAL_OBJECTS_EXTENSION_NAME)) {
            fputs("required MoltenVK device extensions unavailable\n", stderr);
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
                (families[index].queueFlags & VK_QUEUE_COMPUTE_BIT)) {
                queue_family = index;
                break;
            }
        }
        free(families);
        if (queue_family == UINT32_MAX) {
            fputs("no compute queue family\n", stderr);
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
        VkPhysicalDeviceTimelineSemaphoreFeatures timeline = {
            .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES,
            .pNext = &sync2,
            .timelineSemaphore = VK_TRUE,
        };
        const char *extensions[] = {
            "VK_KHR_portability_subset",
            VK_EXT_METAL_OBJECTS_EXTENSION_NAME,
        };
        VkDeviceCreateInfo device_info = {
            .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
            .pNext = &timeline,
            .queueCreateInfoCount = 1,
            .pQueueCreateInfos = &queue_info,
            .enabledExtensionCount = 2,
            .ppEnabledExtensionNames = extensions,
        };
        VkDevice device = VK_NULL_HANDLE;
        CHECK(vkCreateDevice(physical, &device_info, NULL, &device));

        VkQueue queue = VK_NULL_HANDLE;
        vkGetDeviceQueue(device, queue_family, 0, &queue);

        VkImageCreateInfo image_info = {
            .sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
            .imageType = VK_IMAGE_TYPE_2D,
            .format = VK_FORMAT_R8G8B8A8_UNORM,
            .extent = { .width = 1280, .height = 720, .depth = 1 },
            .mipLevels = 1,
            .arrayLayers = 1,
            .samples = VK_SAMPLE_COUNT_1_BIT,
            .tiling = VK_IMAGE_TILING_OPTIMAL,
            .usage = VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
            .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
            .initialLayout = VK_IMAGE_LAYOUT_UNDEFINED,
        };
        VkImage image = VK_NULL_HANDLE;
        CHECK(vkCreateImage(device, &image_info, NULL, &image));

        VkMemoryRequirements image_requirements;
        vkGetImageMemoryRequirements(device, image, &image_requirements);
        VkMemoryAllocateInfo image_memory_info = {
            .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            .allocationSize = image_requirements.size,
            .memoryTypeIndex = find_memory_type(
                physical,
                image_requirements.memoryTypeBits,
                VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
                VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT),
        };
        VkDeviceMemory image_memory = VK_NULL_HANDLE;
        CHECK(vkAllocateMemory(device, &image_memory_info, NULL, &image_memory));
        CHECK(vkBindImageMemory(device, image, image_memory, 0));

        VkImageViewCreateInfo view_info = {
            .sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
            .image = image,
            .viewType = VK_IMAGE_VIEW_TYPE_2D,
            .format = VK_FORMAT_R8G8B8A8_UNORM,
            .subresourceRange = {
                .aspectMask = VK_IMAGE_ASPECT_COLOR_BIT,
                .baseMipLevel = 0,
                .levelCount = 1,
                .baseArrayLayer = 0,
                .layerCount = 1,
            },
        };
        VkImageView image_view = VK_NULL_HANDLE;
        CHECK(vkCreateImageView(device, &view_info, NULL, &image_view));

        VkSamplerCreateInfo sampler_info = {
            .sType = VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
            .magFilter = VK_FILTER_NEAREST,
            .minFilter = VK_FILTER_NEAREST,
            .mipmapMode = VK_SAMPLER_MIPMAP_MODE_NEAREST,
            .addressModeU = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
            .addressModeV = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
            .addressModeW = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
            .maxLod = 0.0f,
        };
        VkSampler sampler = VK_NULL_HANDLE;
        CHECK(vkCreateSampler(device, &sampler_info, NULL, &sampler));

        VkBufferCreateInfo output_info = {
            .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
            .size = 4096,
            .usage = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
            .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
        };
        VkBuffer output = VK_NULL_HANDLE;
        CHECK(vkCreateBuffer(device, &output_info, NULL, &output));
        VkMemoryRequirements output_requirements;
        vkGetBufferMemoryRequirements(device, output, &output_requirements);
        VkMemoryAllocateInfo output_memory_info = {
            .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            .allocationSize = output_requirements.size,
            .memoryTypeIndex = find_memory_type(
                physical,
                output_requirements.memoryTypeBits,
                VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
                0),
        };
        VkDeviceMemory output_memory = VK_NULL_HANDLE;
        CHECK(vkAllocateMemory(device, &output_memory_info, NULL, &output_memory));
        CHECK(vkBindBufferMemory(device, output, output_memory, 0));

        size_t shader_bytes = 0;
        uint32_t *shader_words = read_words(argv[1], &shader_bytes);
        VkShaderModuleCreateInfo shader_info = {
            .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
            .codeSize = shader_bytes,
            .pCode = shader_words,
        };
        VkShaderModule shader = VK_NULL_HANDLE;
        CHECK(vkCreateShaderModule(device, &shader_info, NULL, &shader));
        free(shader_words);

        VkDescriptorSetLayoutBinding bindings[2] = {
            {
                .binding = 0,
                .descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                .descriptorCount = 1,
                .stageFlags = VK_SHADER_STAGE_COMPUTE_BIT,
            },
            {
                .binding = 1,
                .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
                .descriptorCount = 1,
                .stageFlags = VK_SHADER_STAGE_COMPUTE_BIT,
            },
        };
        VkDescriptorSetLayoutCreateInfo set_layout_info = {
            .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
            .bindingCount = 2,
            .pBindings = bindings,
        };
        VkDescriptorSetLayout set_layout = VK_NULL_HANDLE;
        CHECK(vkCreateDescriptorSetLayout(device, &set_layout_info, NULL, &set_layout));

        VkPipelineLayoutCreateInfo pipeline_layout_info = {
            .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
            .setLayoutCount = 1,
            .pSetLayouts = &set_layout,
        };
        VkPipelineLayout pipeline_layout = VK_NULL_HANDLE;
        CHECK(vkCreatePipelineLayout(device, &pipeline_layout_info, NULL, &pipeline_layout));

        VkPipelineShaderStageCreateInfo stage_info = {
            .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
            .stage = VK_SHADER_STAGE_COMPUTE_BIT,
            .module = shader,
            .pName = "main",
        };
        VkComputePipelineCreateInfo pipeline_info = {
            .sType = VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
            .stage = stage_info,
            .layout = pipeline_layout,
        };
        VkPipeline pipeline = VK_NULL_HANDLE;
        CHECK(vkCreateComputePipelines(device, VK_NULL_HANDLE, 1, &pipeline_info, NULL, &pipeline));

        VkDescriptorPoolSize pool_sizes[2] = {
            { .type = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, .descriptorCount = 1 },
            { .type = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .descriptorCount = 1 },
        };
        VkDescriptorPoolCreateInfo pool_info = {
            .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
            .flags = VK_DESCRIPTOR_POOL_CREATE_FREE_DESCRIPTOR_SET_BIT,
            .maxSets = 1,
            .poolSizeCount = 2,
            .pPoolSizes = pool_sizes,
        };
        VkDescriptorPool descriptor_pool = VK_NULL_HANDLE;
        CHECK(vkCreateDescriptorPool(device, &pool_info, NULL, &descriptor_pool));

        VkDescriptorSetAllocateInfo set_info = {
            .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
            .descriptorPool = descriptor_pool,
            .descriptorSetCount = 1,
            .pSetLayouts = &set_layout,
        };
        VkDescriptorSet descriptor_set = VK_NULL_HANDLE;
        CHECK(vkAllocateDescriptorSets(device, &set_info, &descriptor_set));

        VkDescriptorImageInfo descriptor_image = {
            .sampler = sampler,
            .imageView = image_view,
            .imageLayout = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
        };
        VkDescriptorBufferInfo descriptor_buffer = {
            .buffer = output,
            .offset = 0,
            .range = VK_WHOLE_SIZE,
        };
        VkWriteDescriptorSet writes[2] = {
            {
                .sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                .dstSet = descriptor_set,
                .dstBinding = 0,
                .descriptorCount = 1,
                .descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
                .pImageInfo = &descriptor_image,
            },
            {
                .sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                .dstSet = descriptor_set,
                .dstBinding = 1,
                .descriptorCount = 1,
                .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
                .pBufferInfo = &descriptor_buffer,
            },
        };
        vkUpdateDescriptorSets(device, 2, writes, 0, NULL);

        VkExportMetalTextureInfoEXT texture_info = {
            .sType = VK_STRUCTURE_TYPE_EXPORT_METAL_TEXTURE_INFO_EXT,
            .image = image,
            .plane = VK_IMAGE_ASPECT_COLOR_BIT,
        };
        VkExportMetalObjectsInfoEXT metal_objects = {
            .sType = VK_STRUCTURE_TYPE_EXPORT_METAL_OBJECTS_INFO_EXT,
            .pNext = &texture_info,
        };
        vkExportMetalObjectsEXT(device, &metal_objects);
        id<MTLTexture> base_texture = texture_info.mtlTexture;
        if (!base_texture || base_texture.parentTexture != nil) {
            fprintf(stderr, "expected base MTLTexture parent=nil, texture=%p parent=%p\n",
                    base_texture, base_texture ? base_texture.parentTexture : nil);
            return 2;
        }
        fprintf(stderr,
                "base_mtl_texture=%p parent=nil storage=%lu pixelFormat=%lu size=%lux%lu usage=0x%lx\n",
                base_texture,
                (unsigned long)base_texture.storageMode,
                (unsigned long)base_texture.pixelFormat,
                (unsigned long)base_texture.width,
                (unsigned long)base_texture.height,
                (unsigned long)base_texture.usage);

        VkCommandPoolCreateInfo command_pool_info = {
            .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
            .queueFamilyIndex = queue_family,
        };
        VkCommandPool command_pool = VK_NULL_HANDLE;
        CHECK(vkCreateCommandPool(device, &command_pool_info, NULL, &command_pool));

        VkCommandBufferAllocateInfo command_info = {
            .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            .commandPool = command_pool,
            .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
            .commandBufferCount = 1,
        };
        VkCommandBuffer command_buffer = VK_NULL_HANDLE;
        CHECK(vkAllocateCommandBuffers(device, &command_info, &command_buffer));

        VkEventCreateInfo event_info = {
            .sType = VK_STRUCTURE_TYPE_EVENT_CREATE_INFO,
        };
        VkEvent started_event = VK_NULL_HANDLE;
        VkEvent gate_event = VK_NULL_HANDLE;
        CHECK(vkCreateEvent(device, &event_info, NULL, &started_event));
        CHECK(vkCreateEvent(device, &event_info, NULL, &gate_event));

        VkCommandBufferBeginInfo begin = {
            .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            .flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
        };
        CHECK(vkBeginCommandBuffer(command_buffer, &begin));

        VkImageMemoryBarrier2 image_barrier = {
            .sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER_2,
            .srcStageMask = VK_PIPELINE_STAGE_2_TOP_OF_PIPE_BIT,
            .srcAccessMask = 0,
            .dstStageMask = VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
            .dstAccessMask = VK_ACCESS_2_SHADER_SAMPLED_READ_BIT,
            .oldLayout = VK_IMAGE_LAYOUT_UNDEFINED,
            .newLayout = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
            .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
            .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
            .image = image,
            .subresourceRange = {
                .aspectMask = VK_IMAGE_ASPECT_COLOR_BIT,
                .baseMipLevel = 0,
                .levelCount = 1,
                .baseArrayLayer = 0,
                .layerCount = 1,
            },
        };
        VkDependencyInfo dependency = {
            .sType = VK_STRUCTURE_TYPE_DEPENDENCY_INFO,
            .imageMemoryBarrierCount = 1,
            .pImageMemoryBarriers = &image_barrier,
        };
        vkCmdPipelineBarrier2(command_buffer, &dependency);
        vkCmdBindPipeline(command_buffer, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline);
        vkCmdBindDescriptorSets(command_buffer,
                                VK_PIPELINE_BIND_POINT_COMPUTE,
                                pipeline_layout,
                                0,
                                1,
                                &descriptor_set,
                                0,
                                NULL);

        /*
         * Use the texture once while valid, then signal a GPU checkpoint and
         * block this same Metal command buffer. After the CPU retires the
         * Vulkan image, the second dispatch below consumes the same Metal3
         * argument-buffer resource ID.
         */
        vkCmdDispatch(command_buffer, 1, 1, 1);
        vkCmdSetEvent(command_buffer, started_event, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT);
        vkCmdWaitEvents(command_buffer,
                        1,
                        &gate_event,
                        VK_PIPELINE_STAGE_HOST_BIT,
                        VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
                        0, NULL,
                        0, NULL,
                        0, NULL);
        vkCmdDispatch(command_buffer, 1, 1, 1);
        CHECK(vkEndCommandBuffer(command_buffer));

        VkCommandBufferSubmitInfo command_submit = {
            .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
            .commandBuffer = command_buffer,
        };
        VkSubmitInfo2 submit = {
            .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
            .commandBufferInfoCount = 1,
            .pCommandBufferInfos = &command_submit,
        };

        CHECK(vkQueueSubmit2(queue, 1, &submit, VK_NULL_HANDLE));

        VkResult started_status = VK_EVENT_RESET;
        for (uint32_t attempt = 0; attempt < 10000; ++attempt) {
            started_status = vkGetEventStatus(device, started_event);
            if (started_status == VK_EVENT_SET) break;
            if (started_status != VK_EVENT_RESET) {
                fprintf(stderr, "vkGetEventStatus failed: VkResult=%d\n", started_status);
                return 2;
            }
            usleep(1000);
        }
        if (started_status != VK_EVENT_SET) {
            fputs("GPU command-buffer start checkpoint timeout\n", stderr);
            return 2;
        }
        fputs("MoltenVK Metal command buffer completed first texture use and is blocked before second use\n",
              stderr);

        /*
         * Crucially, leave the descriptor set/pool and sampler alive. The
         * Metal3 descriptor backing still contains the raw MTLResourceID for
         * this base texture while the same Metal command buffer is in flight.
         */
        vkDestroyImageView(device, image_view, NULL);
        fputs("destroying VkImage between two texture uses in the same in-flight Metal command buffer\n",
              stderr);
        vkDestroyImage(device, image, NULL);
        vkFreeMemory(device, image_memory, NULL);

        CHECK(vkSetEvent(device, gate_event));

        VkResult idle_result = vkQueueWaitIdle(queue);
        fprintf(stderr, "vkQueueWaitIdle result=%d\n", idle_result);
        if (idle_result == VK_SUCCESS) {
            vkDestroyEvent(device, gate_event, NULL);
            vkDestroyEvent(device, started_event, NULL);
        }
        vkDestroyCommandPool(device, command_pool, NULL);
        if (descriptor_pool) vkDestroyDescriptorPool(device, descriptor_pool, NULL);
        vkDestroyPipeline(device, pipeline, NULL);
        vkDestroyPipelineLayout(device, pipeline_layout, NULL);
        vkDestroyDescriptorSetLayout(device, set_layout, NULL);
        vkDestroyShaderModule(device, shader, NULL);
        vkDestroySampler(device, sampler, NULL);
        vkDestroyBuffer(device, output, NULL);
        vkFreeMemory(device, output_memory, NULL);
        vkDestroyDevice(device, NULL);
        vkDestroyInstance(instance, NULL);

        if (idle_result != VK_SUCCESS) {
            fputs("REPRODUCED: committed Metal work failed after base-texture retirement\n", stderr);
            return 1;
        }
        fputs("NO_FAILURE: canonical lifetime error was not reproduced\n", stderr);
        return 0;
    }
}
