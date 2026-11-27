/* SPDX-License-Identifier: MIT OR Apache-2.0
 * Game-only implicit Vulkan layer. No Vulkan/WSI settings are rewritten.
 * Zink and native Vulkan use this limiter. DXVK can opt in. vkd3d bypasses it.
 * Dispatchable children share their parent's loader dispatch-table pointer.
 * Vulkan requires external synchronization for device/swapchain destruction;
 * our map lock protects lookups, and each device lock protects its pacers.
 */
#define _POSIX_C_SOURCE 200809L
#include <vulkan/vk_layer.h>
#include <errno.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <time.h>
#include "pacer.h"

#define EXPORT __attribute__((visibility("default")))
EXPORT VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetInstanceProcAddr(VkInstance, const char *);
EXPORT VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetDeviceProcAddr(VkDevice, const char *);

struct instance {
    void *key;
    VkInstance handle;
    PFN_vkGetInstanceProcAddr gipa;
    PFN_GetPhysicalDeviceProcAddr gppa;
    PFN_vkDestroyInstance destroy;
    uint64_t period;
    struct instance *next;
};
struct swapchain {
    VkSwapchainKHR handle;
    uint64_t next;
    struct swapchain *link;
};
struct device {
    void *key;
    PFN_vkGetDeviceProcAddr gdpa;
    PFN_vkDestroyDevice destroy;
    PFN_vkCreateSwapchainKHR create_swapchain;
    PFN_vkDestroySwapchainKHR destroy_swapchain;
    PFN_vkQueuePresentKHR present;
    uint64_t period;
    pthread_mutex_t lock;
    struct swapchain *swapchains;
    struct device *next;
};
static pthread_mutex_t maps = PTHREAD_MUTEX_INITIALIZER;
static struct instance *instances;
static struct device *devices;

static void *dispatch_key(const void *handle) { return *(void *const *)handle; }
static struct instance *instance_for(const void *handle)
{
    void *key = dispatch_key(handle);
    pthread_mutex_lock(&maps);
    struct instance *i = instances;
    while (i && i->key != key) i = i->next;
    pthread_mutex_unlock(&maps);
    return i;
}
static struct device *device_for(const void *handle)
{
    void *key = dispatch_key(handle);
    pthread_mutex_lock(&maps);
    struct device *d = devices;
    while (d && d->key != key) d = d->next;
    pthread_mutex_unlock(&maps);
    return d;
}
static uint64_t period_for(const VkApplicationInfo *app)
{
    const char *engine = app ? app->pEngineName : NULL;
    bool dxvk = engine && !strcasecmp(engine, "DXVK");
    const char *dxvk_override = getenv("LIMEN_FRAME_LIMITER_DXVK");
    if ((dxvk && !(dxvk_override && !strcmp(dxvk_override, "1"))) ||
        (engine && !strncasecmp(engine, "vkd3d", 5))) {
        fprintf(stderr, "LIMEN_FRAME_LIMITER:engine=translator:mode=bypass\n");
        return 0;
    }
    const char *value = getenv("LIMEN_VK_FRAME_RATE");
    if (!value || !*value) return 0;
    for (const char *p = value; *p; ++p)
        if (*p < '0' || *p > '9') return 0;
    errno = 0;
    char *end;
    unsigned long hz = strtoul(value, &end, 10);
    if (errno || *end || !hz || hz > 1000) return 0;
    fprintf(stderr, "LIMEN_FRAME_LIMITER:engine=%s:hz=%lu\n", dxvk ? "dxvk" : "vulkan", hz);
    return 1000000000ULL / hz;
}
static VKAPI_ATTR VkResult VKAPI_CALL create_instance(
    const VkInstanceCreateInfo *info, const VkAllocationCallbacks *alloc, VkInstance *out)
{
    VkLayerInstanceCreateInfo *link = (void *)info->pNext;
    while (link && (link->sType != VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO ||
                   link->function != VK_LAYER_LINK_INFO)) link = (void *)link->pNext;
    if (!link || !link->u.pLayerInfo) return VK_ERROR_INITIALIZATION_FAILED;
    struct instance *i = calloc(1, sizeof(*i));
    if (!i) return VK_ERROR_OUT_OF_HOST_MEMORY;
    i->gipa = link->u.pLayerInfo->pfnNextGetInstanceProcAddr;
    i->gppa = link->u.pLayerInfo->pfnNextGetPhysicalDeviceProcAddr;
    link->u.pLayerInfo = link->u.pLayerInfo->pNext;
    PFN_vkCreateInstance create = (PFN_vkCreateInstance)i->gipa(VK_NULL_HANDLE, "vkCreateInstance");
    VkResult result = create(info, alloc, out);
    if (result != VK_SUCCESS) { free(i); return result; }
    i->handle = *out;
    i->key = dispatch_key(*out);
    i->destroy = (PFN_vkDestroyInstance)i->gipa(*out, "vkDestroyInstance");
    i->period = period_for(info->pApplicationInfo);
    pthread_mutex_lock(&maps);
    i->next = instances;
    instances = i;
    pthread_mutex_unlock(&maps);
    return result;
}
static VKAPI_ATTR void VKAPI_CALL destroy_instance(VkInstance handle, const VkAllocationCallbacks *alloc)
{
    struct instance *i = instance_for(handle);
    pthread_mutex_lock(&maps);
    struct instance **p = &instances;
    while (*p != i) p = &(*p)->next;
    *p = i->next;
    pthread_mutex_unlock(&maps);
    i->destroy(handle, alloc);
    free(i);
}
static VKAPI_ATTR VkResult VKAPI_CALL create_device(
    VkPhysicalDevice physical, const VkDeviceCreateInfo *info,
    const VkAllocationCallbacks *alloc, VkDevice *out)
{
    struct instance *i = instance_for(physical);
    VkLayerDeviceCreateInfo *link = (void *)info->pNext;
    while (link && (link->sType != VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO ||
                   link->function != VK_LAYER_LINK_INFO)) link = (void *)link->pNext;
    if (!i || !link || !link->u.pLayerInfo) return VK_ERROR_INITIALIZATION_FAILED;
    struct device *d = calloc(1, sizeof(*d));
    if (!d) return VK_ERROR_OUT_OF_HOST_MEMORY;
    if (pthread_mutex_init(&d->lock, NULL)) { free(d); return VK_ERROR_OUT_OF_HOST_MEMORY; }
    PFN_vkGetInstanceProcAddr gipa = link->u.pLayerInfo->pfnNextGetInstanceProcAddr;
    d->gdpa = link->u.pLayerInfo->pfnNextGetDeviceProcAddr;
    link->u.pLayerInfo = link->u.pLayerInfo->pNext;
    PFN_vkCreateDevice create = (PFN_vkCreateDevice)gipa(i->handle, "vkCreateDevice");
    VkResult result = create(physical, info, alloc, out);
    if (result != VK_SUCCESS) { pthread_mutex_destroy(&d->lock); free(d); return result; }
    d->key = dispatch_key(*out);
    d->period = i->period;
    d->destroy = (PFN_vkDestroyDevice)d->gdpa(*out, "vkDestroyDevice");
    d->create_swapchain = (PFN_vkCreateSwapchainKHR)d->gdpa(*out, "vkCreateSwapchainKHR");
    d->destroy_swapchain = (PFN_vkDestroySwapchainKHR)d->gdpa(*out, "vkDestroySwapchainKHR");
    d->present = (PFN_vkQueuePresentKHR)d->gdpa(*out, "vkQueuePresentKHR");
    pthread_mutex_lock(&maps);
    d->next = devices;
    devices = d;
    pthread_mutex_unlock(&maps);
    return result;
}
static VKAPI_ATTR void VKAPI_CALL destroy_device(VkDevice handle, const VkAllocationCallbacks *alloc)
{
    struct device *d = device_for(handle);
    pthread_mutex_lock(&maps);
    struct device **p = &devices;
    while (*p != d) p = &(*p)->next;
    *p = d->next;
    pthread_mutex_unlock(&maps);
    d->destroy(handle, alloc);
    while (d->swapchains) {
        struct swapchain *s = d->swapchains;
        d->swapchains = s->link;
        free(s);
    }
    pthread_mutex_destroy(&d->lock);
    free(d);
}
static VKAPI_ATTR VkResult VKAPI_CALL create_swapchain(
    VkDevice handle, const VkSwapchainCreateInfoKHR *info,
    const VkAllocationCallbacks *alloc, VkSwapchainKHR *out)
{
    struct device *d = device_for(handle);
    if (!d->period) return d->create_swapchain(handle, info, alloc, out);
    struct swapchain *s = calloc(1, sizeof(*s));
    if (!s) return VK_ERROR_OUT_OF_HOST_MEMORY;
    VkResult result = d->create_swapchain(handle, info, alloc, out);
    if (result != VK_SUCCESS) { free(s); return result; }
    s->handle = *out;
    pthread_mutex_lock(&d->lock);
    s->link = d->swapchains;
    d->swapchains = s;
    pthread_mutex_unlock(&d->lock);
    return result;
}
static VKAPI_ATTR void VKAPI_CALL destroy_swapchain(
    VkDevice handle, VkSwapchainKHR swapchain, const VkAllocationCallbacks *alloc)
{
    struct device *d = device_for(handle);
    pthread_mutex_lock(&d->lock);
    struct swapchain **p = &d->swapchains;
    while (*p && (*p)->handle != swapchain) p = &(*p)->link;
    if (*p) { struct swapchain *s = *p; *p = s->link; free(s); }
    pthread_mutex_unlock(&d->lock);
    d->destroy_swapchain(handle, swapchain, alloc);
}
static uint64_t monotonic_ns(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (uint64_t)t.tv_sec * 1000000000ULL + (uint64_t)t.tv_nsec;
}
static VKAPI_ATTR VkResult VKAPI_CALL present(VkQueue queue, const VkPresentInfoKHR *info)
{
    struct device *d = device_for(queue);
    /* Pass through first: a finished frame is never held back before display.
     * Pacing the return delays the next frame without requesting FIFO/vsync. */
    VkResult result = d->present(queue, info);
    if (!d->period || (result != VK_SUCCESS && result != VK_SUBOPTIMAL_KHR)) return result;
    pthread_mutex_lock(&d->lock);
    uint64_t now = monotonic_ns(), target = now;
    for (uint32_t n = 0; n < info->swapchainCount; ++n) {
        if (info->pResults && info->pResults[n] != VK_SUCCESS &&
            info->pResults[n] != VK_SUBOPTIMAL_KHR) continue;
        for (struct swapchain *s = d->swapchains; s; s = s->link) {
            if (s->handle == info->pSwapchains[n]) {
                uint64_t t = limen_pace(&s->next, now, d->period);
                if (t > target) target = t;
            }
        }
    }
    /* A batched present waits once, not once per swapchain. */
    if (target > now) {
        struct timespec deadline = { (time_t)(target / 1000000000ULL), (long)(target % 1000000000ULL) };
        while (clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &deadline, NULL) == EINTR) {}
    }
    pthread_mutex_unlock(&d->lock);
    return result;
}
static PFN_vkVoidFunction intercept(const char *name)
{
#define ENTRY(n, f) if (!strcmp(name, #n)) return (PFN_vkVoidFunction)f
    ENTRY(vkGetInstanceProcAddr, vkGetInstanceProcAddr);
    ENTRY(vkGetDeviceProcAddr, vkGetDeviceProcAddr);
    ENTRY(vkCreateInstance, create_instance);
    ENTRY(vkDestroyInstance, destroy_instance);
    ENTRY(vkCreateDevice, create_device);
    ENTRY(vkDestroyDevice, destroy_device);
    ENTRY(vkCreateSwapchainKHR, create_swapchain);
    ENTRY(vkDestroySwapchainKHR, destroy_swapchain);
    ENTRY(vkQueuePresentKHR, present);
#undef ENTRY
    return NULL;
}
EXPORT VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetInstanceProcAddr(VkInstance handle, const char *name)
{
    PFN_vkVoidFunction f = intercept(name);
    if (f) return f;
    struct instance *i = handle ? instance_for(handle) : NULL;
    return i ? i->gipa(handle, name) : NULL;
}
EXPORT VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetDeviceProcAddr(VkDevice handle, const char *name)
{
    struct device *d = handle ? device_for(handle) : NULL;
    if (!d) return NULL;
    PFN_vkVoidFunction next = d->gdpa(handle, name);
    /* Don't advertise WSI functions if VK_KHR_swapchain wasn't enabled. */
    PFN_vkVoidFunction f = intercept(name);
    return next && f ? f : next;
}
static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL physical_proc(VkInstance handle, const char *name)
{
    struct instance *i = instance_for(handle);
    return i->gppa ? i->gppa(handle, name) : i->gipa(handle, name);
}
EXPORT VKAPI_ATTR VkResult VKAPI_CALL vkNegotiateLoaderLayerInterfaceVersion(VkNegotiateLayerInterface *info)
{
    if (info->loaderLayerInterfaceVersion < 2) return VK_ERROR_INITIALIZATION_FAILED;
    info->loaderLayerInterfaceVersion = 2;
    info->pfnGetInstanceProcAddr = vkGetInstanceProcAddr;
    info->pfnGetDeviceProcAddr = vkGetDeviceProcAddr;
    info->pfnGetPhysicalDeviceProcAddr = physical_proc;
    return VK_SUCCESS;
}
