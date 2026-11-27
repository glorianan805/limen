/* MoltenVK partially-bound descriptor lifetime regression.
 *
 * A command buffer dynamically accesses only storage-buffer descriptor 0 from
 * a binding marked VK_DESCRIPTOR_BINDING_PARTIALLY_BOUND_BIT. Descriptor 1 is
 * populated before submission, but the command waits on a host-signaled
 * timeline value. After vkQueueSubmit2() has encoded the Metal command buffer,
 * descriptor 1's VkBuffer and memory are destroyed before the wait is released.
 *
 * Vulkan does not consider a resource referenced by a partially-bound
 * descriptor to be referenced during command execution when no shader
 * invocation dynamically uses that descriptor. MoltenVK therefore has to keep
 * any Metal resource it eagerly binds alive through the Metal command buffer,
 * even when a Metal residency set is available.
 */
#include <vulkan/vulkan.h>

#include <errno.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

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
    if (errno || !end || *end || value < 1 || value > 100000UL) {
        fprintf(stderr, "invalid iteration count: %s\n", text);
        exit(2);
    }
    return (uint32_t)value;
}

static uint32_t find_memory_type(VkPhysicalDevice physical,
                                 uint32_t type_bits,
                                 VkMemoryPropertyFlags required) {
    VkPhysicalDeviceMemoryProperties properties;
    vkGetPhysicalDeviceMemoryProperties(physical, &properties);
    for (uint32_t index = 0; index < properties.memoryTypeCount; ++index) {
        if ((type_bits & (1u << index)) &&
            (properties.memoryTypes[index].propertyFlags & required) == required) {
            return index;
        }
    }
    fprintf(stderr, "no compatible memory type for flags=0x%x\n", required);
    exit(2);
}

static uint32_t *read_words(const char *path, size_t *byte_count) {
    FILE *file = fopen(path, "rb");
    if (!file) {
        perror(path);
        exit(2);
    }
    if (fseek(file, 0, SEEK_END) || (*byte_count = (size_t)ftell(file)) == 0 ||
        (*byte_count % sizeof(uint32_t)) != 0 || fseek(file, 0, SEEK_SET)) {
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

static int make_buffer(VkPhysicalDevice physical,
                       VkDevice device,
                       VkDeviceSize size,
                       VkBuffer *buffer,
                       VkDeviceMemory *memory) {
    VkBufferCreateInfo buffer_info = {
        .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
        .size = size,
        .usage = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
        .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
    };
    CHECK(vkCreateBuffer(device, &buffer_info, NULL, buffer));
    VkMemoryRequirements requirements;
    vkGetBufferMemoryRequirements(device, *buffer, &requirements);
    VkMemoryAllocateInfo memory_info = {
        .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize = requirements.size,
        .memoryTypeIndex = find_memory_type(
            physical,
            requirements.memoryTypeBits,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT),
    };
    CHECK(vkAllocateMemory(device, &memory_info, NULL, memory));
    CHECK(vkBindBufferMemory(device, *buffer, *memory, 0));
    return 0;
}

int main(int argc, char **argv) {
    if (argc < 2 || argc > 3) {
        fprintf(stderr, "usage: %s SHADER_SPV [ITERATIONS]\n", argv[0]);
        return 2;
    }
    const uint32_t iterations = argc == 3 ? parse_count(argv[2]) : 256;

    VkApplicationInfo application = {
        .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .pApplicationName = "limen-moltenvk-partially-bound-lifetime",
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

    VkPhysicalDeviceDescriptorIndexingFeatures descriptor_support = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DESCRIPTOR_INDEXING_FEATURES,
    };
    VkPhysicalDeviceTimelineSemaphoreFeatures timeline_support = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES,
        .pNext = &descriptor_support,
    };
    VkPhysicalDeviceFeatures2 features2 = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
        .pNext = &timeline_support,
    };
    vkGetPhysicalDeviceFeatures2(physical, &features2);
    if (!features2.features.shaderStorageBufferArrayDynamicIndexing ||
        !descriptor_support.descriptorBindingPartiallyBound ||
        !timeline_support.timelineSemaphore) {
        fputs("required descriptor-indexing/timeline features are unavailable\n", stderr);
        return 2;
    }

    uint32_t family_count = 0;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &family_count, NULL);
    VkQueueFamilyProperties *families = calloc(family_count, sizeof(*families));
    if (!families) return 2;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &family_count, families);
    uint32_t queue_family = UINT32_MAX;
    for (uint32_t index = 0; index < family_count; ++index) {
        if (families[index].queueCount && (families[index].queueFlags & VK_QUEUE_COMPUTE_BIT)) {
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
    VkPhysicalDeviceDescriptorIndexingFeatures descriptor_features = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DESCRIPTOR_INDEXING_FEATURES,
        .descriptorBindingPartiallyBound = VK_TRUE,
    };
    VkPhysicalDeviceTimelineSemaphoreFeatures timeline_features = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES,
        .pNext = &descriptor_features,
        .timelineSemaphore = VK_TRUE,
    };
    VkPhysicalDeviceFeatures enabled_features = {
        .shaderStorageBufferArrayDynamicIndexing = VK_TRUE,
    };
    const char *extensions[] = { "VK_KHR_portability_subset" };
    VkDeviceCreateInfo device_info = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .pNext = &timeline_features,
        .queueCreateInfoCount = 1,
        .pQueueCreateInfos = &queue_info,
        .enabledExtensionCount = 1,
        .ppEnabledExtensionNames = extensions,
        .pEnabledFeatures = &enabled_features,
    };
    VkDevice device = VK_NULL_HANDLE;
    CHECK(vkCreateDevice(physical, &device_info, NULL, &device));
    VkQueue queue = VK_NULL_HANDLE;
    vkGetDeviceQueue(device, queue_family, 0, &queue);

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

    VkDescriptorSetLayoutBinding binding = {
        .binding = 0,
        .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
        .descriptorCount = 2,
        .stageFlags = VK_SHADER_STAGE_COMPUTE_BIT,
    };
    VkDescriptorBindingFlags binding_flags = VK_DESCRIPTOR_BINDING_PARTIALLY_BOUND_BIT;
    VkDescriptorSetLayoutBindingFlagsCreateInfo binding_flags_info = {
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_BINDING_FLAGS_CREATE_INFO,
        .bindingCount = 1,
        .pBindingFlags = &binding_flags,
    };
    VkDescriptorSetLayoutCreateInfo set_layout_info = {
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
        .pNext = &binding_flags_info,
        .bindingCount = 1,
        .pBindings = &binding,
    };
    VkDescriptorSetLayout set_layout = VK_NULL_HANDLE;
    CHECK(vkCreateDescriptorSetLayout(device, &set_layout_info, NULL, &set_layout));

    VkPushConstantRange push_range = {
        .stageFlags = VK_SHADER_STAGE_COMPUTE_BIT,
        .offset = 0,
        .size = sizeof(uint32_t),
    };
    VkPipelineLayoutCreateInfo pipeline_layout_info = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        .setLayoutCount = 1,
        .pSetLayouts = &set_layout,
        .pushConstantRangeCount = 1,
        .pPushConstantRanges = &push_range,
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

    VkDescriptorPoolSize pool_size = {
        .type = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
        .descriptorCount = 2,
    };
    VkDescriptorPoolCreateInfo pool_info = {
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
        .maxSets = 1,
        .poolSizeCount = 1,
        .pPoolSizes = &pool_size,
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

    VkBuffer live_buffer = VK_NULL_HANDLE;
    VkDeviceMemory live_memory = VK_NULL_HANDLE;
    if (make_buffer(physical, device, 4096, &live_buffer, &live_memory)) return 2;
    uint32_t *mapped_live = NULL;
    CHECK(vkMapMemory(device, live_memory, 0, 4096, 0, (void **)&mapped_live));
    mapped_live[0] = 0;

    VkCommandPoolCreateInfo command_pool_info = {
        .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
        .flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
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

    VkSemaphoreTypeCreateInfo type_info = {
        .sType = VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO,
        .semaphoreType = VK_SEMAPHORE_TYPE_TIMELINE,
        .initialValue = 0,
    };
    VkSemaphoreCreateInfo semaphore_info = {
        .sType = VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO,
        .pNext = &type_info,
    };
    VkSemaphore timeline = VK_NULL_HANDLE;
    CHECK(vkCreateSemaphore(device, &semaphore_info, NULL, &timeline));

    for (uint32_t iteration = 1; iteration <= iterations; ++iteration) {
        VkBuffer dead_buffer = VK_NULL_HANDLE;
        VkDeviceMemory dead_memory = VK_NULL_HANDLE;
        if (make_buffer(physical, device, 4096, &dead_buffer, &dead_memory)) return 2;

        VkDescriptorBufferInfo descriptor_buffers[2] = {
            { .buffer = live_buffer, .offset = 0, .range = VK_WHOLE_SIZE },
            { .buffer = dead_buffer, .offset = 0, .range = VK_WHOLE_SIZE },
        };
        VkWriteDescriptorSet write = {
            .sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
            .dstSet = descriptor_set,
            .dstBinding = 0,
            .descriptorCount = 2,
            .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
            .pBufferInfo = descriptor_buffers,
        };
        vkUpdateDescriptorSets(device, 1, &write, 0, NULL);

        CHECK(vkResetCommandBuffer(command_buffer, 0));
        VkCommandBufferBeginInfo begin = {
            .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            .flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
        };
        CHECK(vkBeginCommandBuffer(command_buffer, &begin));
        vkCmdBindPipeline(command_buffer, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline);
        vkCmdBindDescriptorSets(command_buffer,
                                VK_PIPELINE_BIND_POINT_COMPUTE,
                                pipeline_layout,
                                0,
                                1,
                                &descriptor_set,
                                0,
                                NULL);
        uint32_t dynamic_index = 0;
        vkCmdPushConstants(command_buffer,
                           pipeline_layout,
                           VK_SHADER_STAGE_COMPUTE_BIT,
                           0,
                           sizeof(dynamic_index),
                           &dynamic_index);
        vkCmdDispatch(command_buffer, 1, 1, 1);
        CHECK(vkEndCommandBuffer(command_buffer));

        const uint64_t wait_value = (uint64_t)iteration * 2u - 1u;
        const uint64_t done_value = (uint64_t)iteration * 2u;
        VkSemaphoreSubmitInfo wait_info = {
            .sType = VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
            .semaphore = timeline,
            .value = wait_value,
            .stageMask = VK_PIPELINE_STAGE_2_COMPUTE_SHADER_BIT,
        };
        VkCommandBufferSubmitInfo command_submit = {
            .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
            .commandBuffer = command_buffer,
        };
        VkSemaphoreSubmitInfo signal_info = {
            .sType = VK_STRUCTURE_TYPE_SEMAPHORE_SUBMIT_INFO,
            .semaphore = timeline,
            .value = done_value,
            .stageMask = VK_PIPELINE_STAGE_2_ALL_COMMANDS_BIT,
        };
        VkSubmitInfo2 submit = {
            .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
            .waitSemaphoreInfoCount = 1,
            .pWaitSemaphoreInfos = &wait_info,
            .commandBufferInfoCount = 1,
            .pCommandBufferInfos = &command_submit,
            .signalSemaphoreInfoCount = 1,
            .pSignalSemaphoreInfos = &signal_info,
        };
        CHECK(vkQueueSubmit2(queue, 1, &submit, VK_NULL_HANDLE));

        vkDestroyBuffer(device, dead_buffer, NULL);
        vkFreeMemory(device, dead_memory, NULL);

        VkSemaphoreSignalInfo host_signal = {
            .sType = VK_STRUCTURE_TYPE_SEMAPHORE_SIGNAL_INFO,
            .semaphore = timeline,
            .value = wait_value,
        };
        CHECK(vkSignalSemaphore(device, &host_signal));
        VkSemaphoreWaitInfo host_wait = {
            .sType = VK_STRUCTURE_TYPE_SEMAPHORE_WAIT_INFO,
            .semaphoreCount = 1,
            .pSemaphores = &timeline,
            .pValues = &done_value,
        };
        CHECK(vkWaitSemaphores(device, &host_wait, UINT64_MAX));

        if (mapped_live[0] != iteration) {
            fprintf(stderr,
                    "FAIL: iteration=%" PRIu32 " live_value=%" PRIu32 " expected=%" PRIu32 "\n",
                    iteration,
                    mapped_live[0],
                    iteration);
            return 1;
        }
        if ((iteration % 64u) == 0u) {
            fprintf(stderr, "completed=%" PRIu32 "\n", iteration);
        }
    }

    CHECK(vkQueueWaitIdle(queue));
    vkDestroySemaphore(device, timeline, NULL);
    vkDestroyCommandPool(device, command_pool, NULL);
    vkUnmapMemory(device, live_memory);
    vkDestroyBuffer(device, live_buffer, NULL);
    vkFreeMemory(device, live_memory, NULL);
    vkDestroyDescriptorPool(device, descriptor_pool, NULL);
    vkDestroyPipeline(device, pipeline, NULL);
    vkDestroyPipelineLayout(device, pipeline_layout, NULL);
    vkDestroyDescriptorSetLayout(device, set_layout, NULL);
    vkDestroyShaderModule(device, shader, NULL);
    vkDestroyDevice(device, NULL);
    vkDestroyInstance(instance, NULL);
    fprintf(stderr,
            "PASS: partially-bound unused resource lifetime iterations=%" PRIu32 "\n",
            iterations);
    return 0;
}
