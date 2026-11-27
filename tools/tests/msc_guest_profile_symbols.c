/* CPU-only Linux ELF control for the actual capture-layer shared object.
 * Links no Vulkan loader/ICD and creates no instance, device or GPU object.
 * The exported functions below model the loader's already-global Vulkan names.
 */
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>
#include <vulkan/vk_layer.h>
#include <dlfcn.h>
#include <stdio.h>
#include <string.h>

VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetInstanceProcAddr(VkInstance, const char *);
VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetDeviceProcAddr(VkDevice, const char *);

VKAPI_ATTR VkResult VKAPI_CALL vkCreateInstance(const VkInstanceCreateInfo *a,
    const VkAllocationCallbacks *b, VkInstance *c)
{ (void)a; (void)b; (void)c; return VK_ERROR_INITIALIZATION_FAILED; }
VKAPI_ATTR void VKAPI_CALL vkDestroyInstance(VkInstance a, const VkAllocationCallbacks *b)
{ (void)a; (void)b; }
VKAPI_ATTR VkResult VKAPI_CALL vkCreateDevice(VkPhysicalDevice a,
    const VkDeviceCreateInfo *b, const VkAllocationCallbacks *c, VkDevice *d)
{ (void)a; (void)b; (void)c; (void)d; return VK_ERROR_INITIALIZATION_FAILED; }
VKAPI_ATTR void VKAPI_CALL vkDestroyDevice(VkDevice a, const VkAllocationCallbacks *b)
{ (void)a; (void)b; }

static PFN_vkVoidFunction loader_callback(const char *name)
{
#define PUBLIC_CALLBACK(fn) if (!strcmp(name, #fn)) return (PFN_vkVoidFunction)fn
    PUBLIC_CALLBACK(vkGetInstanceProcAddr);
    PUBLIC_CALLBACK(vkGetDeviceProcAddr);
    PUBLIC_CALLBACK(vkCreateInstance);
    PUBLIC_CALLBACK(vkDestroyInstance);
    PUBLIC_CALLBACK(vkCreateDevice);
    PUBLIC_CALLBACK(vkDestroyDevice);
#undef PUBLIC_CALLBACK
    return NULL;
}
VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetInstanceProcAddr(VkInstance instance, const char *name)
{ (void)instance; return loader_callback(name); }
VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetDeviceProcAddr(VkDevice device, const char *name)
{ (void)device; return loader_callback(name); }

int main(int argc, char **argv)
{
    if (argc != 3 || (strcmp(argv[2], "private") && strcmp(argv[2], "preempted")))
        return 2;
    void *layer = dlopen(argv[1], RTLD_LAZY | RTLD_LOCAL);
    if (!layer) { fprintf(stderr, "%s\n", dlerror()); return 3; }
    PFN_vkNegotiateLoaderLayerInterfaceVersion negotiate =
        (PFN_vkNegotiateLoaderLayerInterfaceVersion)dlsym(layer, "vkNegotiateLoaderLayerInterfaceVersion");
    if (!negotiate) return 4;
    VkNegotiateLayerInterface info = { .sType = LAYER_NEGOTIATE_INTERFACE_STRUCT,
                                     .loaderLayerInterfaceVersion = 2 };
    if (negotiate(&info) != VK_SUCCESS || info.loaderLayerInterfaceVersion != 2 ||
        !info.pfnGetInstanceProcAddr || !info.pfnGetDeviceProcAddr)
        return 5;
    unsigned private_callbacks = 0, exported_callbacks = 0;
    const char *names[] = { "vkGetInstanceProcAddr", "vkGetDeviceProcAddr", "vkCreateInstance",
                           "vkDestroyInstance", "vkCreateDevice", "vkDestroyDevice" };
    for (unsigned i = 0; i < sizeof(names) / sizeof(names[0]); ++i) {
        PFN_vkVoidFunction callback = info.pfnGetInstanceProcAddr(VK_NULL_HANDLE, names[i]);
        if (callback && callback != loader_callback(names[i])) ++private_callbacks;
        if (dlsym(layer, names[i])) ++exported_callbacks;
    }
    int gipa_local = info.pfnGetInstanceProcAddr != vkGetInstanceProcAddr;
    int gdpa_local = info.pfnGetDeviceProcAddr != vkGetDeviceProcAddr;
    int expected_private = !strcmp(argv[2], "private");
    int matched = expected_private
        ? gipa_local && gdpa_local && private_callbacks == 6 && exported_callbacks == 0
        : !gipa_local && !gdpa_local && private_callbacks == 0 && exported_callbacks == 6;
    printf("{\"scope\":\"CPU ELF callbacks; no Vulkan loader or GPU\","
           "\"gipa_local\":%s,\"gdpa_local\":%s,\"private_callbacks\":%u,"
           "\"exported_callbacks\":%u,\"expected\":\"%s\",\"matched\":%s}\n",
           gipa_local ? "true" : "false", gdpa_local ? "true" : "false",
           private_callbacks, exported_callbacks, argv[2], matched ? "true" : "false");
    dlclose(layer);
    return matched ? 0 : 1;
}
