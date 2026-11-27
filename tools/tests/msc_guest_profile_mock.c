/* CPU-only mock loader/driver. Links no Vulkan loader or ICD and creates no GPU
 * device. Captures produced here are synthetic Darwin controls, never evidence
 * of guest enablement. The Python tests explicitly relabel copies as fixtures.
 */
#define LIMEN_MSC_PROFILE_CPU_CONTROL 1
#include "../msc_guest_profile_layer.c"
#include <assert.h>

static int dispatch_key, instance_token, device_token;
static void *mock_instance = &dispatch_key;
static void *mock_physical = &dispatch_key;
static int creates, destroys, mutations;
static VkResult requested_result = VK_SUCCESS;
static const VkDeviceCreateInfo *expected_info;

static VKAPI_ATTR VkResult VKAPI_CALL mock_create_instance(
    const VkInstanceCreateInfo *info, const VkAllocationCallbacks *allocator, VkInstance *result)
{
    (void)info; (void)allocator;
    *result = (VkInstance)&mock_instance; return VK_SUCCESS;
}
static VKAPI_ATTR void VKAPI_CALL mock_destroy_instance(VkInstance instance, const VkAllocationCallbacks *allocator)
{ (void)instance; (void)allocator; ++instance_token; }
static VKAPI_ATTR void VKAPI_CALL mock_properties(VkPhysicalDevice device, VkPhysicalDeviceProperties *out)
{
    assert(device == (VkPhysicalDevice)&mock_physical);
    memset(out, 0, sizeof(*out));
    strcpy(out->deviceName, "CPU mock; no GPU");
    out->apiVersion = VK_API_VERSION_1_3;
    out->limits.maxPushConstantsSize = 256;
    out->limits.minTexelOffset = -8;
    out->limits.maxComputeWorkGroupCount[0] = 65535;
    out->limits.maxSamplerLodBias = 16.0f;
}
static VKAPI_ATTR VkResult VKAPI_CALL mock_create_device(VkPhysicalDevice physical,
    const VkDeviceCreateInfo *info, const VkAllocationCallbacks *allocator, VkDevice *out)
{
    (void)physical; (void)allocator;
    assert(info == expected_info);
    assert(info->enabledExtensionCount == 2);
    assert(!strcmp(info->ppEnabledExtensionNames[0], "VK_EXT_image_view_min_lod"));
    ++creates;
    if (mutations) {
        VkBaseOutStructure *p = (VkBaseOutStructure *)info->pNext;
        for (; p; p = p->pNext)
            if (p->sType == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_VIEW_MIN_LOD_FEATURES_EXT)
                ((VkPhysicalDeviceImageViewMinLodFeaturesEXT *)p)->minLod = VK_FALSE;
    }
    if (requested_result == VK_SUCCESS) *out = (VkDevice)&device_token;
    return requested_result;
}
static VKAPI_ATTR void VKAPI_CALL mock_destroy_device(VkDevice device, const VkAllocationCallbacks *allocator)
{ (void)device; (void)allocator; ++destroys; }
static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL mock_gdpa(VkDevice device, const char *name)
{
    assert(device == (VkDevice)&device_token);
    if (!strcmp(name, "vkDestroyDevice")) return (PFN_vkVoidFunction)mock_destroy_device;
    return NULL;
}
static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL mock_gipa(VkInstance instance, const char *name)
{
    (void)instance;
    if (!strcmp(name, "vkCreateInstance")) return (PFN_vkVoidFunction)mock_create_instance;
    if (!strcmp(name, "vkDestroyInstance")) return (PFN_vkVoidFunction)mock_destroy_instance;
    if (!strcmp(name, "vkCreateDevice")) return (PFN_vkVoidFunction)mock_create_device;
    if (!strcmp(name, "vkGetPhysicalDeviceProperties")) return (PFN_vkVoidFunction)mock_properties;
    return NULL;
}

int main(int argc, char **argv)
{
    assert(argc == 2);
    VkNegotiateLayerInterface negotiate = { .sType = LAYER_NEGOTIATE_INTERFACE_STRUCT,
                                           .loaderLayerInterfaceVersion = 9 };
    assert(vkNegotiateLoaderLayerInterfaceVersion(&negotiate) == VK_SUCCESS);
    assert(negotiate.loaderLayerInterfaceVersion == 2);
    assert(negotiate.pfnGetInstanceProcAddr == vkGetInstanceProcAddr);
    negotiate.loaderLayerInterfaceVersion = 1;
    assert(vkNegotiateLoaderLayerInterfaceVersion(&negotiate) == VK_ERROR_INITIALIZATION_FAILED);
    VkApplicationInfo app = { .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .pApplicationName = !strcmp(argv[1], "probe") ? "d3ddriverquery64.exe" : "Warframe.x64.exe",
        .pEngineName = "DXVK", .apiVersion = VK_API_VERSION_1_3,
        .applicationVersion = 42, .engineVersion = VK_MAKE_VERSION(3,0,0) };
    if (!strcmp(argv[1], "null-names")) { app.pApplicationName = NULL; app.pEngineName = NULL; }
    if (!strcmp(argv[1], "empty-names")) { app.pApplicationName = ""; app.pEngineName = ""; }
    if (!strcmp(argv[1], "api-zero")) app.apiVersion = 0;
    if (!strcmp(argv[1], "api-10")) app.apiVersion = VK_API_VERSION_1_0;
    VkLayerInstanceLink ilink = { .pfnNextGetInstanceProcAddr = mock_gipa };
    VkLayerInstanceCreateInfo ichain = { .sType = VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO,
        .function = VK_LAYER_LINK_INFO, .u.pLayerInfo = &ilink };
    VkInstanceCreateInfo instance_info = { .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        .pNext = &ichain, .pApplicationInfo = &app };
    VkInstance instance;
    if (!strcmp(argv[1], "no-app")) instance_info.pApplicationInfo = NULL;
    assert(vkCreateInstance(&instance_info, NULL, &instance) == VK_SUCCESS);
    assert(!ichain.u.pLayerInfo);
    assert(vkGetInstanceProcAddr(instance, "vkGetPhysicalDeviceProperties") ==
           (PFN_vkVoidFunction)mock_properties);

    VkLayerDeviceLink dlink = { .pfnNextGetInstanceProcAddr = mock_gipa,
                                .pfnNextGetDeviceProcAddr = mock_gdpa };
    VkLayerDeviceCreateInfo dchain = { .sType = VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO,
        .function = VK_LAYER_LINK_INFO, .u.pLayerInfo = &dlink };
    VkPhysicalDeviceImageViewMinLodFeaturesEXT lod = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_VIEW_MIN_LOD_FEATURES_EXT,
        .pNext = &dchain, .minLod = VK_TRUE };
    VkPhysicalDeviceVulkan12Features vk12 = { .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,
        .pNext = &lod, .bufferDeviceAddress = VK_TRUE,
        .vulkanMemoryModel = VK_TRUE, .samplerFilterMinmax = VK_TRUE };
    VkPhysicalDeviceFeatures2 f2 = { .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
        .pNext = &vk12, .features = { .robustBufferAccess = VK_TRUE } };
    VkBaseInStructure unknown = { .sType = (VkStructureType)0x7fffff00,
                                 .pNext = (const VkBaseInStructure *)&f2 };
    const char *extensions[] = { "VK_EXT_image_view_min_lod", "VK_EXT_robustness2" };
    float priority = 1.0f;
    VkDeviceQueueCreateInfo queue = { .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueCount = 1, .pQueuePriorities = &priority };
    VkDeviceCreateInfo device_info = { .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .pNext = !strcmp(argv[1], "unknown") ? (const void *)&unknown : &f2,
        .enabledExtensionCount = 2, .ppEnabledExtensionNames = extensions,
        .queueCreateInfoCount = 1, .pQueueCreateInfos = &queue };
    if (!strcmp(argv[1], "legacy")) { device_info.pNext = &dchain; device_info.pEnabledFeatures = &f2.features; }
    if (!strcmp(argv[1], "none")) device_info.pNext = &dchain;
    if (!strcmp(argv[1], "failure")) requested_result = VK_ERROR_FEATURE_NOT_PRESENT;
    mutations = !strcmp(argv[1], "mutate");
    expected_info = &device_info;
    VkDevice device = VK_NULL_HANDLE;
    assert(vkCreateDevice((VkPhysicalDevice)&mock_physical, &device_info, NULL, &device) == requested_result);
    assert(creates == 1 && !dchain.u.pLayerInfo);
    if (requested_result == VK_SUCCESS) {
        assert(vkGetDeviceProcAddr(device, "vkDestroyDevice") == (PFN_vkVoidFunction)vkDestroyDevice);
        vkDestroyDevice(device, NULL);
        assert(destroys == 1 && !devices);
    } else assert(!devices && destroys == 0);
    if (mutations) assert(lod.minLod == VK_FALSE);
    vkDestroyInstance(instance, NULL);
    assert(instance_token == 1 && !instances);
    puts("CPU mock passed; no Vulkan loader or GPU device");
    return 0;
}
