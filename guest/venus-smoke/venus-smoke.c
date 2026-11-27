#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>

#include <dlfcn.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define PIXEL_COUNT 4096u
#define BUFFER_BYTES (PIXEL_COUNT * sizeof(uint32_t))

#define CHECK_VK(call)                                                         \
    do {                                                                       \
        VkResult check_result = (call);                                        \
        if (check_result != VK_SUCCESS) {                                      \
            fprintf(stderr, "%s failed: %d\n", #call, check_result);          \
            goto fail;                                                        \
        }                                                                      \
    } while (0)

#define LOAD_INSTANCE(name)                                                    \
    name = (PFN_##name)get_instance(instance, #name);                          \
    if (name == NULL) {                                                        \
        fprintf(stderr, "missing Vulkan function %s\n", #name);              \
        goto fail;                                                            \
    }

#define LOAD_DEVICE(name)                                                      \
    name = (PFN_##name)get_device(device, #name);                              \
    if (name == NULL) {                                                        \
        fprintf(stderr, "missing Vulkan function %s\n", #name);              \
        goto fail;                                                            \
    }

static unsigned char *read_file(const char *path, size_t *size_out) {
    FILE *file = fopen(path, "rb");
    long length;
    unsigned char *data;

    if (file == NULL || fseek(file, 0, SEEK_END) != 0) {
        if (file != NULL) fclose(file);
        return NULL;
    }
    length = ftell(file);
    if (length <= 0 || fseek(file, 0, SEEK_SET) != 0) {
        fclose(file);
        return NULL;
    }
    data = malloc((size_t)length);
    if (data == NULL || fread(data, 1, (size_t)length, file) != (size_t)length) {
        free(data);
        fclose(file);
        return NULL;
    }
    fclose(file);
    *size_out = (size_t)length;
    return data;
}

int main(int argc, char **argv) {
    const char *shader_path = argc > 1 ? argv[1] :
        "/usr/local/share/limen/venus-smoke.spv";
    void *loader = NULL;
    PFN_vkGetInstanceProcAddr get_instance = NULL;
    PFN_vkGetDeviceProcAddr get_device = NULL;
    PFN_vkCreateInstance create_instance = NULL;
    PFN_vkDestroyInstance vkDestroyInstance = NULL;
    PFN_vkEnumeratePhysicalDevices vkEnumeratePhysicalDevices = NULL;
    PFN_vkGetPhysicalDeviceQueueFamilyProperties
        vkGetPhysicalDeviceQueueFamilyProperties = NULL;
    PFN_vkGetPhysicalDeviceMemoryProperties
        vkGetPhysicalDeviceMemoryProperties = NULL;
    PFN_vkCreateDevice vkCreateDevice = NULL;
    PFN_vkGetDeviceProcAddr vkGetDeviceProcAddr = NULL;
    PFN_vkDestroyDevice vkDestroyDevice = NULL;
    PFN_vkGetDeviceQueue vkGetDeviceQueue = NULL;
    PFN_vkCreateBuffer vkCreateBuffer = NULL;
    PFN_vkDestroyBuffer vkDestroyBuffer = NULL;
    PFN_vkGetBufferMemoryRequirements vkGetBufferMemoryRequirements = NULL;
    PFN_vkAllocateMemory vkAllocateMemory = NULL;
    PFN_vkFreeMemory vkFreeMemory = NULL;
    PFN_vkBindBufferMemory vkBindBufferMemory = NULL;
    PFN_vkMapMemory vkMapMemory = NULL;
    PFN_vkUnmapMemory vkUnmapMemory = NULL;
    PFN_vkFlushMappedMemoryRanges vkFlushMappedMemoryRanges = NULL;
    PFN_vkInvalidateMappedMemoryRanges vkInvalidateMappedMemoryRanges = NULL;
    PFN_vkCreateDescriptorSetLayout vkCreateDescriptorSetLayout = NULL;
    PFN_vkDestroyDescriptorSetLayout vkDestroyDescriptorSetLayout = NULL;
    PFN_vkCreatePipelineLayout vkCreatePipelineLayout = NULL;
    PFN_vkDestroyPipelineLayout vkDestroyPipelineLayout = NULL;
    PFN_vkCreateShaderModule vkCreateShaderModule = NULL;
    PFN_vkDestroyShaderModule vkDestroyShaderModule = NULL;
    PFN_vkCreateComputePipelines vkCreateComputePipelines = NULL;
    PFN_vkDestroyPipeline vkDestroyPipeline = NULL;
    PFN_vkCreateDescriptorPool vkCreateDescriptorPool = NULL;
    PFN_vkDestroyDescriptorPool vkDestroyDescriptorPool = NULL;
    PFN_vkAllocateDescriptorSets vkAllocateDescriptorSets = NULL;
    PFN_vkUpdateDescriptorSets vkUpdateDescriptorSets = NULL;
    PFN_vkCreateCommandPool vkCreateCommandPool = NULL;
    PFN_vkDestroyCommandPool vkDestroyCommandPool = NULL;
    PFN_vkAllocateCommandBuffers vkAllocateCommandBuffers = NULL;
    PFN_vkBeginCommandBuffer vkBeginCommandBuffer = NULL;
    PFN_vkCmdBindPipeline vkCmdBindPipeline = NULL;
    PFN_vkCmdBindDescriptorSets vkCmdBindDescriptorSets = NULL;
    PFN_vkCmdDispatch vkCmdDispatch = NULL;
    PFN_vkEndCommandBuffer vkEndCommandBuffer = NULL;
    PFN_vkQueueSubmit vkQueueSubmit = NULL;
    PFN_vkQueueWaitIdle vkQueueWaitIdle = NULL;
    VkInstance instance = VK_NULL_HANDLE;
    VkPhysicalDevice physical = VK_NULL_HANDLE;
    VkDevice device = VK_NULL_HANDLE;
    VkBuffer buffer = VK_NULL_HANDLE;
    VkDeviceMemory memory = VK_NULL_HANDLE;
    VkDescriptorSetLayout set_layout = VK_NULL_HANDLE;
    VkPipelineLayout pipeline_layout = VK_NULL_HANDLE;
    VkShaderModule shader = VK_NULL_HANDLE;
    VkPipeline pipeline = VK_NULL_HANDLE;
    VkDescriptorPool descriptor_pool = VK_NULL_HANDLE;
    VkCommandPool command_pool = VK_NULL_HANDLE;
    unsigned char *shader_bytes = NULL;
    void *mapped = NULL;
    size_t shader_size = 0;
    int status = 1;

    loader = dlopen("libvulkan.so.1", RTLD_NOW | RTLD_LOCAL);
    if (loader == NULL) {
        fprintf(stderr, "cannot load libvulkan.so.1: %s\n", dlerror());
        return 1;
    }
    {
        void *symbol = dlsym(loader, "vkGetInstanceProcAddr");
        memcpy(&get_instance, &symbol, sizeof(symbol));
    }
    if (get_instance == NULL) {
        fprintf(stderr, "missing vkGetInstanceProcAddr\n");
        goto fail;
    }
    create_instance = (PFN_vkCreateInstance)get_instance(
        VK_NULL_HANDLE, "vkCreateInstance");
    if (create_instance == NULL) {
        fprintf(stderr, "missing vkCreateInstance\n");
        goto fail;
    }

    VkApplicationInfo app_info = {
        .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .pApplicationName = "limen-venus-smoke",
        .applicationVersion = VK_MAKE_VERSION(1, 0, 0),
        .pEngineName = "limen",
        .engineVersion = VK_MAKE_VERSION(1, 0, 0),
        .apiVersion = VK_API_VERSION_1_1,
    };
    VkInstanceCreateInfo instance_info = {
        .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        .pApplicationInfo = &app_info,
    };
    CHECK_VK(create_instance(&instance_info, NULL, &instance));

    LOAD_INSTANCE(vkDestroyInstance);
    LOAD_INSTANCE(vkEnumeratePhysicalDevices);
    LOAD_INSTANCE(vkGetPhysicalDeviceQueueFamilyProperties);
    LOAD_INSTANCE(vkGetPhysicalDeviceMemoryProperties);
    LOAD_INSTANCE(vkCreateDevice);
    LOAD_INSTANCE(vkGetDeviceProcAddr);
    get_device = vkGetDeviceProcAddr;

    uint32_t physical_count = 1;
    CHECK_VK(vkEnumeratePhysicalDevices(instance, &physical_count, &physical));
    if (physical_count == 0) {
        fprintf(stderr, "no Vulkan physical device\n");
        goto fail;
    }

    uint32_t queue_count = 0;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &queue_count, NULL);
    VkQueueFamilyProperties *queue_properties =
        calloc(queue_count, sizeof(*queue_properties));
    if (queue_properties == NULL) goto fail;
    vkGetPhysicalDeviceQueueFamilyProperties(
        physical, &queue_count, queue_properties);
    uint32_t queue_family = UINT32_MAX;
    for (uint32_t i = 0; i < queue_count; i++) {
        if ((queue_properties[i].queueFlags & VK_QUEUE_COMPUTE_BIT) != 0) {
            queue_family = i;
            break;
        }
    }
    free(queue_properties);
    if (queue_family == UINT32_MAX) {
        fprintf(stderr, "no Vulkan compute queue\n");
        goto fail;
    }

    float queue_priority = 1.0f;
    VkDeviceQueueCreateInfo queue_info = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex = queue_family,
        .queueCount = 1,
        .pQueuePriorities = &queue_priority,
    };
    VkDeviceCreateInfo device_info = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .queueCreateInfoCount = 1,
        .pQueueCreateInfos = &queue_info,
    };
    CHECK_VK(vkCreateDevice(physical, &device_info, NULL, &device));

    LOAD_DEVICE(vkDestroyDevice);
    LOAD_DEVICE(vkGetDeviceQueue);
    LOAD_DEVICE(vkCreateBuffer);
    LOAD_DEVICE(vkDestroyBuffer);
    LOAD_DEVICE(vkGetBufferMemoryRequirements);
    LOAD_DEVICE(vkAllocateMemory);
    LOAD_DEVICE(vkFreeMemory);
    LOAD_DEVICE(vkBindBufferMemory);
    LOAD_DEVICE(vkMapMemory);
    LOAD_DEVICE(vkUnmapMemory);
    LOAD_DEVICE(vkFlushMappedMemoryRanges);
    LOAD_DEVICE(vkInvalidateMappedMemoryRanges);
    LOAD_DEVICE(vkCreateDescriptorSetLayout);
    LOAD_DEVICE(vkDestroyDescriptorSetLayout);
    LOAD_DEVICE(vkCreatePipelineLayout);
    LOAD_DEVICE(vkDestroyPipelineLayout);
    LOAD_DEVICE(vkCreateShaderModule);
    LOAD_DEVICE(vkDestroyShaderModule);
    LOAD_DEVICE(vkCreateComputePipelines);
    LOAD_DEVICE(vkDestroyPipeline);
    LOAD_DEVICE(vkCreateDescriptorPool);
    LOAD_DEVICE(vkDestroyDescriptorPool);
    LOAD_DEVICE(vkAllocateDescriptorSets);
    LOAD_DEVICE(vkUpdateDescriptorSets);
    LOAD_DEVICE(vkCreateCommandPool);
    LOAD_DEVICE(vkDestroyCommandPool);
    LOAD_DEVICE(vkAllocateCommandBuffers);
    LOAD_DEVICE(vkBeginCommandBuffer);
    LOAD_DEVICE(vkCmdBindPipeline);
    LOAD_DEVICE(vkCmdBindDescriptorSets);
    LOAD_DEVICE(vkCmdDispatch);
    LOAD_DEVICE(vkEndCommandBuffer);
    LOAD_DEVICE(vkQueueSubmit);
    LOAD_DEVICE(vkQueueWaitIdle);

    VkQueue queue = VK_NULL_HANDLE;
    vkGetDeviceQueue(device, queue_family, 0, &queue);

    VkBufferCreateInfo buffer_info = {
        .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
        .size = BUFFER_BYTES,
        .usage = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
        .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
    };
    CHECK_VK(vkCreateBuffer(device, &buffer_info, NULL, &buffer));
    VkMemoryRequirements requirements;
    vkGetBufferMemoryRequirements(device, buffer, &requirements);
    VkPhysicalDeviceMemoryProperties memory_properties;
    vkGetPhysicalDeviceMemoryProperties(physical, &memory_properties);
    uint32_t memory_type = UINT32_MAX;
    VkMemoryPropertyFlags memory_flags = 0;
    for (uint32_t i = 0; i < memory_properties.memoryTypeCount; i++) {
        VkMemoryPropertyFlags flags = memory_properties.memoryTypes[i].propertyFlags;
        if ((requirements.memoryTypeBits & (1u << i)) != 0 &&
            (flags & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT) != 0) {
            memory_type = i;
            memory_flags = flags;
            if ((flags & VK_MEMORY_PROPERTY_HOST_COHERENT_BIT) != 0) break;
        }
    }
    if (memory_type == UINT32_MAX) {
        fprintf(stderr, "no host-visible Vulkan memory\n");
        goto fail;
    }
    VkMemoryAllocateInfo allocate_info = {
        .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize = requirements.size,
        .memoryTypeIndex = memory_type,
    };
    CHECK_VK(vkAllocateMemory(device, &allocate_info, NULL, &memory));
    CHECK_VK(vkBindBufferMemory(device, buffer, memory, 0));
    CHECK_VK(vkMapMemory(device, memory, 0, requirements.size, 0, &mapped));
    memset(mapped, 0, BUFFER_BYTES);
    VkMappedMemoryRange mapped_range = {
        .sType = VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE,
        .memory = memory,
        .offset = 0,
        .size = VK_WHOLE_SIZE,
    };
    if ((memory_flags & VK_MEMORY_PROPERTY_HOST_COHERENT_BIT) == 0) {
        CHECK_VK(vkFlushMappedMemoryRanges(device, 1, &mapped_range));
    }

    VkDescriptorSetLayoutBinding binding = {
        .binding = 0,
        .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
        .descriptorCount = 1,
        .stageFlags = VK_SHADER_STAGE_COMPUTE_BIT,
    };
    VkDescriptorSetLayoutCreateInfo set_layout_info = {
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
        .bindingCount = 1,
        .pBindings = &binding,
    };
    CHECK_VK(vkCreateDescriptorSetLayout(
        device, &set_layout_info, NULL, &set_layout));
    VkPipelineLayoutCreateInfo pipeline_layout_info = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        .setLayoutCount = 1,
        .pSetLayouts = &set_layout,
    };
    CHECK_VK(vkCreatePipelineLayout(
        device, &pipeline_layout_info, NULL, &pipeline_layout));

    shader_bytes = read_file(shader_path, &shader_size);
    if (shader_bytes == NULL || shader_size % sizeof(uint32_t) != 0) {
        fprintf(stderr, "cannot read SPIR-V shader %s\n", shader_path);
        goto fail;
    }
    VkShaderModuleCreateInfo shader_info = {
        .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        .codeSize = shader_size,
        .pCode = (const uint32_t *)shader_bytes,
    };
    CHECK_VK(vkCreateShaderModule(device, &shader_info, NULL, &shader));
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
    CHECK_VK(vkCreateComputePipelines(
        device, VK_NULL_HANDLE, 1, &pipeline_info, NULL, &pipeline));

    VkDescriptorPoolSize pool_size = {
        .type = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
        .descriptorCount = 1,
    };
    VkDescriptorPoolCreateInfo pool_info = {
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
        .maxSets = 1,
        .poolSizeCount = 1,
        .pPoolSizes = &pool_size,
    };
    CHECK_VK(vkCreateDescriptorPool(device, &pool_info, NULL, &descriptor_pool));
    VkDescriptorSetAllocateInfo set_allocate_info = {
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
        .descriptorPool = descriptor_pool,
        .descriptorSetCount = 1,
        .pSetLayouts = &set_layout,
    };
    VkDescriptorSet descriptor_set;
    CHECK_VK(vkAllocateDescriptorSets(device, &set_allocate_info, &descriptor_set));
    VkDescriptorBufferInfo descriptor_buffer = {
        .buffer = buffer,
        .offset = 0,
        .range = BUFFER_BYTES,
    };
    VkWriteDescriptorSet descriptor_write = {
        .sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
        .dstSet = descriptor_set,
        .dstBinding = 0,
        .descriptorCount = 1,
        .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
        .pBufferInfo = &descriptor_buffer,
    };
    vkUpdateDescriptorSets(device, 1, &descriptor_write, 0, NULL);

    VkCommandPoolCreateInfo command_pool_info = {
        .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
        .queueFamilyIndex = queue_family,
    };
    CHECK_VK(vkCreateCommandPool(device, &command_pool_info, NULL, &command_pool));
    VkCommandBufferAllocateInfo command_allocate_info = {
        .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        .commandPool = command_pool,
        .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
        .commandBufferCount = 1,
    };
    VkCommandBuffer command_buffer;
    CHECK_VK(vkAllocateCommandBuffers(
        device, &command_allocate_info, &command_buffer));
    VkCommandBufferBeginInfo begin_info = {
        .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
        .flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
    };
    CHECK_VK(vkBeginCommandBuffer(command_buffer, &begin_info));
    vkCmdBindPipeline(command_buffer, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline);
    vkCmdBindDescriptorSets(
        command_buffer, VK_PIPELINE_BIND_POINT_COMPUTE, pipeline_layout,
        0, 1, &descriptor_set, 0, NULL);
    vkCmdDispatch(command_buffer, PIXEL_COUNT / 64u, 1, 1);
    CHECK_VK(vkEndCommandBuffer(command_buffer));
    VkSubmitInfo submit_info = {
        .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
        .commandBufferCount = 1,
        .pCommandBuffers = &command_buffer,
    };
    CHECK_VK(vkQueueSubmit(queue, 1, &submit_info, VK_NULL_HANDLE));
    CHECK_VK(vkQueueWaitIdle(queue));
    if ((memory_flags & VK_MEMORY_PROPERTY_HOST_COHERENT_BIT) == 0) {
        CHECK_VK(vkInvalidateMappedMemoryRanges(device, 1, &mapped_range));
    }

    uint64_t hash = UINT64_C(14695981039346656037);
    uint32_t *pixels = mapped;
    for (uint32_t i = 0; i < PIXEL_COUNT; i++) {
        uint32_t expected = (i * UINT32_C(1664525) + UINT32_C(1013904223)) ^
            UINT32_C(0xa5a5a5a5);
        if (pixels[i] != expected) {
            fprintf(stderr, "pixel %u: got 0x%08x, expected 0x%08x\n",
                i, pixels[i], expected);
            goto fail;
        }
        for (unsigned int byte = 0; byte < sizeof(pixels[i]); byte++) {
            hash ^= (pixels[i] >> (byte * 8u)) & 0xffu;
            hash *= UINT64_C(1099511628211);
        }
    }
    printf("LIMEN_VENUS_PIXELS_OK:fnv64=%016" PRIx64 "\n", hash);
    status = 0;

fail:
    free(shader_bytes);
    if (device != VK_NULL_HANDLE) {
        if (mapped != NULL && vkUnmapMemory != NULL) vkUnmapMemory(device, memory);
        if (command_pool != VK_NULL_HANDLE && vkDestroyCommandPool != NULL)
            vkDestroyCommandPool(device, command_pool, NULL);
        if (descriptor_pool != VK_NULL_HANDLE && vkDestroyDescriptorPool != NULL)
            vkDestroyDescriptorPool(device, descriptor_pool, NULL);
        if (pipeline != VK_NULL_HANDLE && vkDestroyPipeline != NULL)
            vkDestroyPipeline(device, pipeline, NULL);
        if (shader != VK_NULL_HANDLE && vkDestroyShaderModule != NULL)
            vkDestroyShaderModule(device, shader, NULL);
        if (pipeline_layout != VK_NULL_HANDLE && vkDestroyPipelineLayout != NULL)
            vkDestroyPipelineLayout(device, pipeline_layout, NULL);
        if (set_layout != VK_NULL_HANDLE && vkDestroyDescriptorSetLayout != NULL)
            vkDestroyDescriptorSetLayout(device, set_layout, NULL);
        if (buffer != VK_NULL_HANDLE && vkDestroyBuffer != NULL)
            vkDestroyBuffer(device, buffer, NULL);
        if (memory != VK_NULL_HANDLE && vkFreeMemory != NULL)
            vkFreeMemory(device, memory, NULL);
        if (vkDestroyDevice != NULL) vkDestroyDevice(device, NULL);
    }
    if (instance != VK_NULL_HANDLE && vkDestroyInstance != NULL)
        vkDestroyInstance(instance, NULL);
    if (loader != NULL) dlclose(loader);
    return status;
}
