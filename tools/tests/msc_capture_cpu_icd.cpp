// Minimal CPU-only ICD for testing the actual Vulkan loader/layer chain.
// No device nodes, queues, GPU work, shader compiler or hardware dependencies.
// Assisted-by: LLM. SPDX-License-Identifier: MIT
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>
#include <vulkan/vk_icd.h>
#include <atomic>
#include <cstdio>
#include <cstring>

struct CpuHandle { VK_LOADER_DATA dispatch; };
static CpuHandle instance_handle, physical_handle, devices[32], queues[32];
static std::atomic<unsigned> device_count{0};

static VKAPI_ATTR VkResult VKAPI_CALL version(uint32_t *out) {
    *out = VK_API_VERSION_1_3; return VK_SUCCESS;
}
static VKAPI_ATTR VkResult VKAPI_CALL instance_extensions(const char *, uint32_t *count, VkExtensionProperties *) {
    *count = 0; return VK_SUCCESS;
}
static VKAPI_ATTR VkResult VKAPI_CALL device_extensions(VkPhysicalDevice, const char *, uint32_t *count, VkExtensionProperties *) {
    *count = 0; return VK_SUCCESS;
}
static VKAPI_ATTR VkResult VKAPI_CALL create_instance(const VkInstanceCreateInfo *, const VkAllocationCallbacks *, VkInstance *out) {
    set_loader_magic_value(&instance_handle); set_loader_magic_value(&physical_handle);
    *out = reinterpret_cast<VkInstance>(&instance_handle);
    fprintf(stderr, "LIMEN_CPU_ICD_INSTANCE no-GPU\n");
    return VK_SUCCESS;
}
static VKAPI_ATTR void VKAPI_CALL destroy_instance(VkInstance, const VkAllocationCallbacks *) {}
static VKAPI_ATTR VkResult VKAPI_CALL enumerate(VkInstance, uint32_t *count, VkPhysicalDevice *out) {
    if (!out) { *count = 1; return VK_SUCCESS; }
    if (!*count) return VK_INCOMPLETE;
    out[0] = reinterpret_cast<VkPhysicalDevice>(&physical_handle);
    *count = 1; return VK_SUCCESS;
}
static VKAPI_ATTR VkResult VKAPI_CALL enumerate_groups(VkInstance, uint32_t *count, VkPhysicalDeviceGroupProperties *out) {
    if (!out) { *count = 1; return VK_SUCCESS; }
    if (!*count) return VK_INCOMPLETE;
    out[0].physicalDeviceCount = 1;
    out[0].physicalDevices[0] = reinterpret_cast<VkPhysicalDevice>(&physical_handle);
    out[0].subsetAllocation = VK_FALSE;
    *count = 1; return VK_SUCCESS;
}
static VKAPI_ATTR void VKAPI_CALL properties(VkPhysicalDevice, VkPhysicalDeviceProperties *out) {
    memset(out, 0, sizeof(*out));
    strcpy(out->deviceName, "Limen CPU synthetic ICD; no GPU");
    out->apiVersion = VK_API_VERSION_1_3;
    out->deviceType = VK_PHYSICAL_DEVICE_TYPE_CPU;
    out->limits.maxPushConstantsSize = 256;
}
static VKAPI_ATTR void VKAPI_CALL properties2(VkPhysicalDevice physical, VkPhysicalDeviceProperties2 *out) {
    properties(physical, &out->properties);
}
static VKAPI_ATTR void VKAPI_CALL features(VkPhysicalDevice, VkPhysicalDeviceFeatures *out) {
    memset(out, 0, sizeof(*out));
    out->robustBufferAccess = VK_TRUE; out->geometryShader = VK_TRUE;
}
static VKAPI_ATTR void VKAPI_CALL features2(VkPhysicalDevice physical, VkPhysicalDeviceFeatures2 *out) {
    features(physical, &out->features);
}
static VKAPI_ATTR void VKAPI_CALL queue_properties(VkPhysicalDevice, uint32_t *count, VkQueueFamilyProperties *out) {
    if (!out) { *count = 1; return; }
    if (*count) {
        memset(out, 0, sizeof(*out)); out->queueCount = 1;
        out->queueFlags = VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT | VK_QUEUE_TRANSFER_BIT;
        out->minImageTransferGranularity = {1, 1, 1}; *count = 1;
    }
}
static VKAPI_ATTR void VKAPI_CALL queue_properties2(VkPhysicalDevice physical, uint32_t *count, VkQueueFamilyProperties2 *out) {
    if (!out) { *count = 1; return; }
    queue_properties(physical, count, &out->queueFamilyProperties);
}
static VKAPI_ATTR void VKAPI_CALL memory_properties(VkPhysicalDevice, VkPhysicalDeviceMemoryProperties *out) {
    memset(out, 0, sizeof(*out));
    out->memoryHeapCount = 1; out->memoryHeaps[0].size = 1024 * 1024 * 1024;
    out->memoryHeaps[0].flags = VK_MEMORY_HEAP_DEVICE_LOCAL_BIT;
    out->memoryTypeCount = 1;
    out->memoryTypes[0].propertyFlags = VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT |
        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
}
static VKAPI_ATTR void VKAPI_CALL memory_properties2(VkPhysicalDevice physical, VkPhysicalDeviceMemoryProperties2 *out) {
    memory_properties(physical, &out->memoryProperties);
}
static VKAPI_ATTR void VKAPI_CALL format_properties(VkPhysicalDevice, VkFormat, VkFormatProperties *out) {
    memset(out, 0, sizeof(*out));
}
static VKAPI_ATTR VkResult VKAPI_CALL image_properties(VkPhysicalDevice, VkFormat, VkImageType,
    VkImageTiling, VkImageUsageFlags, VkImageCreateFlags, VkImageFormatProperties *) {
    return VK_ERROR_FORMAT_NOT_SUPPORTED;
}
static VKAPI_ATTR void VKAPI_CALL sparse_properties(VkPhysicalDevice, VkFormat, VkImageType,
    VkSampleCountFlagBits, VkImageUsageFlags, VkImageTiling, uint32_t *count, VkSparseImageFormatProperties *) {
    *count = 0;
}
static VKAPI_ATTR VkResult VKAPI_CALL create_device(VkPhysicalDevice, const VkDeviceCreateInfo *,
    const VkAllocationCallbacks *, VkDevice *out) {
    unsigned index = device_count.fetch_add(1);
    if (index >= 32) return VK_ERROR_TOO_MANY_OBJECTS;
    set_loader_magic_value(&devices[index]); set_loader_magic_value(&queues[index]);
    *out = reinterpret_cast<VkDevice>(&devices[index]); return VK_SUCCESS;
}
static VKAPI_ATTR void VKAPI_CALL destroy_device(VkDevice, const VkAllocationCallbacks *) {}
static VKAPI_ATTR void VKAPI_CALL get_queue(VkDevice device, uint32_t, uint32_t, VkQueue *out) {
    auto index = reinterpret_cast<CpuHandle *>(device) - devices;
    *out = reinterpret_cast<VkQueue>(&queues[index]);
}
static VKAPI_ATTR VkResult VKAPI_CALL idle(VkDevice) { return VK_SUCCESS; }
static VKAPI_ATTR VkResult VKAPI_CALL shader(VkDevice, const VkShaderModuleCreateInfo *,
    const VkAllocationCallbacks *, VkShaderModule *out) {
    *out = reinterpret_cast<VkShaderModule>(uintptr_t(100)); return VK_SUCCESS;
}
static VKAPI_ATTR VkResult VKAPI_CALL layout(VkDevice, const VkPipelineLayoutCreateInfo *,
    const VkAllocationCallbacks *, VkPipelineLayout *out) {
    *out = reinterpret_cast<VkPipelineLayout>(uintptr_t(200)); return VK_SUCCESS;
}
static VKAPI_ATTR VkResult VKAPI_CALL compute(VkDevice, VkPipelineCache, uint32_t count,
    const VkComputePipelineCreateInfo *, const VkAllocationCallbacks *, VkPipeline *out) {
    for (uint32_t i = 0; i < count; ++i) out[i] = reinterpret_cast<VkPipeline>(uintptr_t(300 + i));
    return VK_SUCCESS;
}
static VKAPI_ATTR void VKAPI_CALL destroy_shader(VkDevice, VkShaderModule, const VkAllocationCallbacks *) {}
static VKAPI_ATTR void VKAPI_CALL destroy_layout(VkDevice, VkPipelineLayout, const VkAllocationCallbacks *) {}
static VKAPI_ATTR void VKAPI_CALL destroy_pipeline(VkDevice, VkPipeline, const VkAllocationCallbacks *) {}
static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL device_proc(VkDevice, const char *name) {
#define ENTRY(vulkan, function) if (!strcmp(name, #vulkan)) return reinterpret_cast<PFN_vkVoidFunction>(function)
    ENTRY(vkGetDeviceProcAddr, device_proc);
    ENTRY(vkDestroyDevice, destroy_device); ENTRY(vkGetDeviceQueue, get_queue);
    ENTRY(vkDeviceWaitIdle, idle);
    ENTRY(vkCreateShaderModule, shader); ENTRY(vkCreatePipelineLayout, layout);
    ENTRY(vkCreateComputePipelines, compute);
    ENTRY(vkDestroyShaderModule, destroy_shader); ENTRY(vkDestroyPipelineLayout, destroy_layout);
    ENTRY(vkDestroyPipeline, destroy_pipeline);
    return nullptr;
}
extern "C" VKAPI_ATTR VkResult VKAPI_CALL vk_icdNegotiateLoaderICDInterfaceVersion(uint32_t *version) {
    if (*version > 5) *version = 5;
    return VK_SUCCESS;
}
extern "C" VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vk_icdGetInstanceProcAddr(VkInstance, const char *name) {
    ENTRY(vkEnumerateInstanceVersion, version);
    ENTRY(vkEnumerateInstanceExtensionProperties, instance_extensions);
    ENTRY(vkEnumerateDeviceExtensionProperties, device_extensions);
    ENTRY(vkCreateInstance, create_instance); ENTRY(vkDestroyInstance, destroy_instance);
    ENTRY(vkEnumeratePhysicalDevices, enumerate);
    ENTRY(vkEnumeratePhysicalDeviceGroups, enumerate_groups);
    ENTRY(vkGetPhysicalDeviceProperties, properties); ENTRY(vkGetPhysicalDeviceProperties2, properties2);
    ENTRY(vkGetPhysicalDeviceProperties2KHR, properties2);
    ENTRY(vkGetPhysicalDeviceFeatures, features); ENTRY(vkGetPhysicalDeviceFeatures2, features2);
    ENTRY(vkGetPhysicalDeviceFeatures2KHR, features2);
    ENTRY(vkGetPhysicalDeviceQueueFamilyProperties, queue_properties);
    ENTRY(vkGetPhysicalDeviceQueueFamilyProperties2, queue_properties2);
    ENTRY(vkGetPhysicalDeviceMemoryProperties, memory_properties);
    ENTRY(vkGetPhysicalDeviceMemoryProperties2, memory_properties2);
    ENTRY(vkGetPhysicalDeviceFormatProperties, format_properties);
    ENTRY(vkGetPhysicalDeviceImageFormatProperties, image_properties);
    ENTRY(vkGetPhysicalDeviceSparseImageFormatProperties, sparse_properties);
    ENTRY(vkCreateDevice, create_device);
    return device_proc(VK_NULL_HANDLE, name);
}
extern "C" VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vk_icdGetPhysicalDeviceProcAddr(VkInstance instance, const char *name) {
    return vk_icdGetInstanceProcAddr(instance, name);
}
