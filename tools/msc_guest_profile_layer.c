/* Opt-in diagnostic layer. Uses only the public Vulkan loader/layer interface.
 * It observes vkCreateDevice without changing its features or return value.
 * Generate msc_guest_profile_registry.h with tools/msc_guest_profile.py.
 */
#define _GNU_SOURCE
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>
#include <vulkan/vk_layer.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/utsname.h>
#include <unistd.h>

#include "msc_guest_profile_registry.h"

typedef struct instance_state {
    void *key;
    VkInstance instance;
    PFN_vkGetInstanceProcAddr gipa;
    char *name, *engine;
    int application_present;
    uint32_t version, engine_version, api_version;
    struct instance_state *next;
} instance_state;

typedef struct device_state {
    VkDevice device;
    PFN_vkGetDeviceProcAddr gdpa;
    struct device_state *next;
} device_state;

static pthread_mutex_t state_lock = PTHREAD_MUTEX_INITIALIZER;
static instance_state *instances;
static device_state *devices;
static unsigned long capture_sequence;

static void json_string(FILE *out, const char *value)
{
    fputc('"', out);
    for (const unsigned char *p = (const unsigned char *)(value ? value : ""); *p; ++p) {
        if (*p == '"' || *p == '\\') fprintf(out, "\\%c", *p);
        else if (*p < 32) fprintf(out, "\\u%04x", *p);
        else fputc(*p, out);
    }
    fputc('"', out);
}

static void json_optional_string(FILE *out, const char *value)
{
    if (value) json_string(out, value);
    else fputs("null", out);
}

static instance_state *instance_for(void *handle)
{
    if (!handle) return NULL;
    void *key = *(void **)handle;
    instance_state *found = NULL;
    pthread_mutex_lock(&state_lock);
    for (instance_state *p = instances; p; p = p->next)
        if (p->key == key) { found = p; break; }
    pthread_mutex_unlock(&state_lock);
    return found;
}

static VkLayerInstanceCreateInfo *instance_link(const VkInstanceCreateInfo *info)
{
    VkLayerInstanceCreateInfo *p = (VkLayerInstanceCreateInfo *)info->pNext;
    for (unsigned i = 0; p && i < 256; ++i, p = (VkLayerInstanceCreateInfo *)p->pNext)
        if (p->sType == VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO && p->function == VK_LAYER_LINK_INFO)
            return p;
    return NULL;
}

static VkLayerDeviceCreateInfo *device_link(const VkDeviceCreateInfo *info)
{
    VkLayerDeviceCreateInfo *p = (VkLayerDeviceCreateInfo *)info->pNext;
    for (unsigned i = 0; p && i < 256; ++i, p = (VkLayerDeviceCreateInfo *)p->pNext)
        if (p->sType == VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO && p->function == VK_LAYER_LINK_INFO)
            return p;
    return NULL;
}

/* Open before forwarding so downstream layers cannot rewrite the observed
 * feature fields. Finish only after the actual vkCreateDevice result exists.
 * An interrupted call leaves invalid JSON; validation rejects it.
 */
static FILE *capture_begin(instance_state *state, VkPhysicalDevice physical,
                           const VkDeviceCreateInfo *info, int *complete)
{
    const char *dir = getenv("LIMEN_MSC_DEVICE_CAPTURE_DIR");
    if (!dir || !*dir) return NULL;
    unsigned long seq;
    pthread_mutex_lock(&state_lock);
    seq = ++capture_sequence;
    pthread_mutex_unlock(&state_lock);
    char *path = NULL;
    if (asprintf(&path, "%s/device-%ld-%lu.json", dir, (long)getpid(), seq) < 0) return NULL;
    int fd = open(path, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW, 0600);
    free(path);
    if (fd < 0) {
        fprintf(stderr, "LIMEN_MSC_DEVICE_CAPTURE_ERROR cannot_create_record\n");
        return NULL;
    }
    FILE *out = fdopen(fd, "w");
    if (!out) { close(fd); return NULL; }
    *complete = info->flags == 0;
    struct utsname system;
    memset(&system, 0, sizeof(system));
    if (uname(&system) != 0) *complete = 0;
    fputs("{\"schema\":2,\"origin\":\"limen-vkCreateDevice-capture-v2\",\"registry_sha256\":", out);
    json_string(out, LIMEN_PROFILE_REGISTRY_SHA256);
#ifdef LIMEN_MSC_PROFILE_CPU_CONTROL
    fputs(",\"synthetic\":true", out);
#else
    fputs(",\"synthetic\":false", out);
#endif
    fputs(",\"session\":", out);
    json_string(out, getenv("LIMEN_MSC_CAPTURE_SESSION"));
    fprintf(out, ",\"process\":{\"pid\":%ld,\"platform\":", (long)getpid());
    json_string(out, system.sysname);
    fputs(",\"machine\":", out); json_string(out, system.machine);
    fprintf(out, "},\"application\":{\"present\":%s,\"name\":", state->application_present ? "true" : "false");
    json_optional_string(out, state->name);
    fputs(",\"engine\":", out); json_optional_string(out, state->engine);
    fprintf(out, ",\"version\":%u,\"engine_version\":%u,\"api_version\":%u}",
            state->version, state->engine_version, state->api_version);

    VkPhysicalDeviceProperties props;
    memset(&props, 0, sizeof(props));
    PFN_vkGetPhysicalDeviceProperties get_props =
        (PFN_vkGetPhysicalDeviceProperties)state->gipa(state->instance, "vkGetPhysicalDeviceProperties");
    if (get_props) get_props(physical, &props); else *complete = 0;
    fputs(",\"physical_device\":{\"name\":", out); json_string(out, props.deviceName);
    fprintf(out, ",\"api_version\":%u,\"driver_version\":%u,\"vendor_id\":%u,\"device_id\":%u,\"limits\":",
            props.apiVersion, props.driverVersion, props.vendorID, props.deviceID);
    profile_limits(out, &props.limits);
    fprintf(out, "},\"device\":{\"flags\":%u,\"extensions\":[", info->flags);
    for (uint32_t i = 0; i < info->enabledExtensionCount; ++i) {
        if (i) fputc(',', out);
        json_string(out, info->ppEnabledExtensionNames[i]);
    }
    fputs("],\"core_source\":", out);
    VkPhysicalDeviceFeatures zero = {0};
    const VkPhysicalDeviceFeatures *core = info->pEnabledFeatures ? info->pEnabledFeatures : &zero;
    const char *core_source = info->pEnabledFeatures ? "pEnabledFeatures" : "none";
    const VkBaseInStructure *base = info->pNext;
    unsigned count = 0, core_count = 0;
    for (; base && count < 256; base = base->pNext, ++count) {
        if (base->sType == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2) {
            const VkPhysicalDeviceFeatures2 *features = (const VkPhysicalDeviceFeatures2 *)base;
            core = &features->features;
            core_source = "VkPhysicalDeviceFeatures2";
            ++core_count;
        }
    }
    if (base || core_count > 1 || (core_count && info->pEnabledFeatures)) *complete = 0;
    json_string(out, core_source);
    fputs(",\"core_features\":", out); profile_core(out, core);
    fputs(",\"feature_chain\":[", out);
    int first = 1;
    base = info->pNext;
    for (count = 0; base && count < 256; base = base->pNext, ++count) {
        if (base->sType == VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO ||
            base->sType == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2)
            continue;
        if (!profile_feature(NULL, base)) continue;
        if (!first) fputc(',', out);
        profile_feature(out, base);
        first = 0;
    }
    fputs("],\"unknown_pnext\":[", out);
    first = 1;
    base = info->pNext;
    for (count = 0; base && count < 256; base = base->pNext, ++count) {
        if (base->sType == VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO ||
            base->sType == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2 ||
            profile_feature(NULL, base))
            continue;
        if (!first) fputc(',', out);
        fprintf(out, "%u", base->sType);
        first = 0; *complete = 0;
    }
    if (base) {
        if (!first) fputc(',', out);
        fputs("-1", out); *complete = 0;
    }
    fputs("],\"queues\":[", out);
    for (uint32_t i = 0; i < info->queueCreateInfoCount; ++i) {
        const VkDeviceQueueCreateInfo *queue = &info->pQueueCreateInfos[i];
        if (i) fputc(',', out);
        fprintf(out, "{\"flags\":%u,\"family\":%u,\"priorities\":[", queue->flags, queue->queueFamilyIndex);
        if (queue->flags) *complete = 0;
        for (uint32_t j = 0; j < queue->queueCount; ++j) {
            if (j) fputc(',', out);
            fprintf(out, "%.9g", (double)queue->pQueuePriorities[j]);
        }
        fputs("],\"pnext\":[", out);
        base = queue->pNext;
        for (count = 0; base && count < 256; base = base->pNext, ++count) {
            if (count) fputc(',', out);
            fprintf(out, "%u", base->sType); *complete = 0;
        }
        if (base) { fputs(",-1", out); *complete = 0; }
        fputs("]}", out);
    }
    fputs("]}", out);
    fflush(out);
    return out;
}

static void capture_finish(FILE *out, int complete, VkResult result)
{
    if (!out) return;
    fprintf(out, ",\"complete\":%s,\"vkCreateDevice_result\":%d}\n",
            complete && !ferror(out) ? "true" : "false", result);
    if (fclose(out) != 0)
        fprintf(stderr, "LIMEN_MSC_DEVICE_CAPTURE_ERROR cannot_finish_record\n");
}

static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetInstanceProcAddr(VkInstance instance, const char *name);
static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetDeviceProcAddr(VkDevice device, const char *name);

static VKAPI_ATTR VkResult VKAPI_CALL vkCreateInstance(const VkInstanceCreateInfo *info,
    const VkAllocationCallbacks *allocator, VkInstance *instance)
{
    VkLayerInstanceCreateInfo *chain = instance_link(info);
    if (!chain || !chain->u.pLayerInfo) return VK_ERROR_INITIALIZATION_FAILED;
    PFN_vkGetInstanceProcAddr gipa = chain->u.pLayerInfo->pfnNextGetInstanceProcAddr;
    PFN_vkCreateInstance create = (PFN_vkCreateInstance)gipa(VK_NULL_HANDLE, "vkCreateInstance");
    chain->u.pLayerInfo = chain->u.pLayerInfo->pNext;
    if (!create) return VK_ERROR_INITIALIZATION_FAILED;
    instance_state *state = calloc(1, sizeof(*state));
    if (!state) return VK_ERROR_OUT_OF_HOST_MEMORY;
    const VkApplicationInfo *app = info->pApplicationInfo;
    state->application_present = app != NULL;
    state->name = app && app->pApplicationName ? strdup(app->pApplicationName) : NULL;
    state->engine = app && app->pEngineName ? strdup(app->pEngineName) : NULL;
    if (app && ((app->pApplicationName && !state->name) || (app->pEngineName && !state->engine))) {
        free(state->name); free(state->engine); free(state); return VK_ERROR_OUT_OF_HOST_MEMORY;
    }
    state->version = app ? app->applicationVersion : 0;
    state->engine_version = app ? app->engineVersion : 0;
    state->api_version = app ? app->apiVersion : 0;
    VkResult result = create(info, allocator, instance);
    if (result != VK_SUCCESS) { free(state->name); free(state->engine); free(state); return result; }
    state->key = *(void **)*instance; state->instance = *instance; state->gipa = gipa;
    pthread_mutex_lock(&state_lock);
    state->next = instances; instances = state;
    pthread_mutex_unlock(&state_lock);
    return result;
}

static VKAPI_ATTR void VKAPI_CALL vkDestroyInstance(VkInstance instance, const VkAllocationCallbacks *allocator)
{
    instance_state *state = instance_for((void *)instance);
    if (!state) return;
    PFN_vkDestroyInstance destroy = (PFN_vkDestroyInstance)state->gipa(instance, "vkDestroyInstance");
    if (destroy) destroy(instance, allocator);
    pthread_mutex_lock(&state_lock);
    instance_state **link = &instances;
    while (*link && *link != state) link = &(*link)->next;
    if (*link) *link = state->next;
    pthread_mutex_unlock(&state_lock);
    free(state->name); free(state->engine); free(state);
}

static VKAPI_ATTR VkResult VKAPI_CALL vkCreateDevice(VkPhysicalDevice physical,
    const VkDeviceCreateInfo *info, const VkAllocationCallbacks *allocator, VkDevice *device)
{
    instance_state *state = instance_for((void *)physical);
    VkLayerDeviceCreateInfo *chain = device_link(info);
    if (!state || !chain || !chain->u.pLayerInfo) return VK_ERROR_INITIALIZATION_FAILED;
    PFN_vkGetDeviceProcAddr gdpa = chain->u.pLayerInfo->pfnNextGetDeviceProcAddr;
    PFN_vkCreateDevice create = (PFN_vkCreateDevice)
        chain->u.pLayerInfo->pfnNextGetInstanceProcAddr(state->instance, "vkCreateDevice");
    chain->u.pLayerInfo = chain->u.pLayerInfo->pNext;
    if (!create || !gdpa) return VK_ERROR_INITIALIZATION_FAILED;
    device_state *next = calloc(1, sizeof(*next));
    if (!next) return VK_ERROR_OUT_OF_HOST_MEMORY;
    int complete = 0;
    FILE *record = capture_begin(state, physical, info, &complete);
    VkResult result = create(physical, info, allocator, device);
    capture_finish(record, complete, result);
    if (result != VK_SUCCESS) { free(next); return result; }
    next->device = *device; next->gdpa = gdpa;
    pthread_mutex_lock(&state_lock);
    next->next = devices; devices = next;
    pthread_mutex_unlock(&state_lock);
    return result;
}

static VKAPI_ATTR void VKAPI_CALL vkDestroyDevice(VkDevice device, const VkAllocationCallbacks *allocator)
{
    device_state *state = NULL;
    pthread_mutex_lock(&state_lock);
    device_state **link = &devices;
    while (*link && (*link)->device != device) link = &(*link)->next;
    if (*link) { state = *link; *link = state->next; }
    pthread_mutex_unlock(&state_lock);
    if (!state) return;
    PFN_vkDestroyDevice destroy = (PFN_vkDestroyDevice)state->gdpa(device, "vkDestroyDevice");
    if (destroy) destroy(device, allocator);
    free(state);
}

static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetInstanceProcAddr(VkInstance instance, const char *name)
{
    if (!name) return NULL;
#define INTERCEPT(fn) if (!strcmp(name, #fn)) return (PFN_vkVoidFunction)fn
    INTERCEPT(vkGetInstanceProcAddr);
    INTERCEPT(vkGetDeviceProcAddr);
    INTERCEPT(vkCreateInstance);
    INTERCEPT(vkDestroyInstance);
    INTERCEPT(vkCreateDevice);
    INTERCEPT(vkDestroyDevice);
#undef INTERCEPT
    instance_state *state = instance_for((void *)instance);
    return state ? state->gipa(instance, name) : NULL;
}

static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetDeviceProcAddr(VkDevice device, const char *name)
{
    if (!name) return NULL;
    if (!strcmp(name, "vkGetDeviceProcAddr")) return (PFN_vkVoidFunction)vkGetDeviceProcAddr;
    if (!strcmp(name, "vkDestroyDevice")) return (PFN_vkVoidFunction)vkDestroyDevice;
    PFN_vkGetDeviceProcAddr gdpa = NULL;
    pthread_mutex_lock(&state_lock);
    for (device_state *state = devices; state; state = state->next)
        if (state->device == device) { gdpa = state->gdpa; break; }
    pthread_mutex_unlock(&state_lock);
    return gdpa ? gdpa(device, name) : NULL;
}

/* Interface 2 obtains private callbacks through this sole exported entry.
 * Exporting the public vk* callback names lets ELF interpose libvulkan's own
 * functions and send the layer chain back into the loader. */
__attribute__((visibility("default")))
VKAPI_ATTR VkResult VKAPI_CALL vkNegotiateLoaderLayerInterfaceVersion(VkNegotiateLayerInterface *info)
{
    if (!info || info->sType != LAYER_NEGOTIATE_INTERFACE_STRUCT ||
        info->loaderLayerInterfaceVersion < 2) return VK_ERROR_INITIALIZATION_FAILED;
    info->loaderLayerInterfaceVersion = 2;
    info->pfnGetInstanceProcAddr = vkGetInstanceProcAddr;
    info->pfnGetDeviceProcAddr = vkGetDeviceProcAddr;
    info->pfnGetPhysicalDeviceProcAddr = NULL;
    return VK_SUCCESS;
}
