/* SPDX-License-Identifier: MIT OR Apache-2.0
 * In-process next-layer fixture: exercise the same entry points a loader uses,
 * including dispatch keys shared by physical devices/queues. No GPU needed. */
#include "layer.c"
#include <assert.h>
#include <stdatomic.h>

static int instance_key, device_keys[2], created, destroyed;
static atomic_int presents;
static void *ih = &instance_key, *dh[2];
static VkResult present_result = VK_SUCCESS;
static VKAPI_ATTR VkResult VKAPI_CALL fake_create_instance(
    const VkInstanceCreateInfo *i, const VkAllocationCallbacks *a, VkInstance *out)
{ (void)i; (void)a; *out = (VkInstance)&ih; return VK_SUCCESS; }
static VKAPI_ATTR void VKAPI_CALL fake_destroy_instance(VkInstance i, const VkAllocationCallbacks *a)
{ (void)i; (void)a; ++destroyed; }
static VKAPI_ATTR VkResult VKAPI_CALL fake_create_device(
    VkPhysicalDevice p, const VkDeviceCreateInfo *i, const VkAllocationCallbacks *a, VkDevice *out)
{
    (void)p; (void)i; (void)a;
    assert(created < 2);
    dh[created] = &device_keys[created];
    *out = (VkDevice)&dh[created++];
    return VK_SUCCESS;
}
static VKAPI_ATTR void VKAPI_CALL fake_destroy_device(VkDevice d, const VkAllocationCallbacks *a)
{ (void)d; (void)a; ++destroyed; }
static VKAPI_ATTR VkResult VKAPI_CALL fake_create_swapchain(
    VkDevice d, const VkSwapchainCreateInfoKHR *i, const VkAllocationCallbacks *a, VkSwapchainKHR *out)
{
    (void)d; (void)i; (void)a;
    static atomic_uintptr_t id;
    *out = (VkSwapchainKHR)(atomic_fetch_add(&id, 1) + 1);
    return VK_SUCCESS;
}
static VKAPI_ATTR void VKAPI_CALL fake_destroy_swapchain(
    VkDevice d, VkSwapchainKHR s, const VkAllocationCallbacks *a)
{ (void)d; (void)s; (void)a; }
static VKAPI_ATTR VkResult VKAPI_CALL fake_present(VkQueue q, const VkPresentInfoKHR *i)
{ (void)q; (void)i; ++presents; return present_result; }
static VKAPI_ATTR void VKAPI_CALL sentinel(void) {}
static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL fake_gdpa(VkDevice d, const char *name)
{
    (void)d;
#define F(n, f) if (!strcmp(name, #n)) return (PFN_vkVoidFunction)f
    F(vkDestroyDevice, fake_destroy_device);
    F(vkCreateSwapchainKHR, fake_create_swapchain);
    F(vkDestroySwapchainKHR, fake_destroy_swapchain);
    F(vkQueuePresentKHR, fake_present);
    F(vkKnownUnmodified, sentinel);
#undef F
    return NULL;
}
static VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL fake_gipa(VkInstance i, const char *name)
{
    (void)i;
#define F(n, f) if (!strcmp(name, #n)) return (PFN_vkVoidFunction)f
    F(vkCreateInstance, fake_create_instance);
    F(vkDestroyInstance, fake_destroy_instance);
    F(vkCreateDevice, fake_create_device);
    F(vkKnownUnmodified, sentinel);
#undef F
    return NULL;
}
static void *thread_present(void *queue)
{
    VkSwapchainKHR s;
    assert(create_swapchain((VkDevice)queue, NULL, NULL, &s) == VK_SUCCESS);
    VkPresentInfoKHR info = { .sType = VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,
                             .swapchainCount = 1, .pSwapchains = &s };
    for (int n = 0; n < 4; ++n) assert(present((VkQueue)queue, &info) == VK_SUCCESS);
    destroy_swapchain((VkDevice)queue, s, NULL);
    return NULL;
}
int main(void)
{
    VkNegotiateLayerInterface negotiate = { .loaderLayerInterfaceVersion = 1 };
    assert(vkNegotiateLoaderLayerInterfaceVersion(&negotiate) == VK_ERROR_INITIALIZATION_FAILED);
    negotiate.loaderLayerInterfaceVersion = 4;
    assert(vkNegotiateLoaderLayerInterfaceVersion(&negotiate) == VK_SUCCESS);
    assert(negotiate.loaderLayerInterfaceVersion == 2 && negotiate.pfnGetPhysicalDeviceProcAddr);
    const char *invalid[] = { "0", "", "-1", "60x", "1001", "99999999999999999999999" };
    for (size_t n = 0; n < sizeof(invalid) / sizeof(*invalid); ++n) {
        setenv("LIMEN_VK_FRAME_RATE", invalid[n], 1);
        assert(period_for(NULL) == 0);
    }
    setenv("LIMEN_VK_FRAME_RATE", "1000", 1);
    assert(period_for(NULL) == 1000000);
    VkApplicationInfo app = { .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO };
    unsetenv("LIMEN_FRAME_LIMITER_DXVK");
    const char *engines[] = { "DXVK", "dxvk", "vkd3d", "vkd3d-proton" };
    for (size_t n = 0; n < sizeof(engines) / sizeof(*engines); ++n) {
        app.pEngineName = engines[n];
        assert(period_for(&app) == 0);
    }
    setenv("LIMEN_FRAME_LIMITER_DXVK", "1", 1);
    app.pEngineName = "DXVK";
    assert(period_for(&app) == 1000000);
    app.pEngineName = "vkd3d-proton";
    assert(period_for(&app) == 0);
    setenv("LIMEN_FRAME_LIMITER_DXVK", "0", 1);
    app.pEngineName = "DXVK";
    assert(period_for(&app) == 0);
    unsetenv("LIMEN_FRAME_LIMITER_DXVK");
    app.pEngineName = "zink";
    assert(period_for(&app) == 1000000);
    VkLayerInstanceLink il = { .pfnNextGetInstanceProcAddr = fake_gipa };
    VkLayerInstanceCreateInfo ic = { .sType = VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO,
                                    .function = VK_LAYER_LINK_INFO, .u.pLayerInfo = &il };
    VkInstanceCreateInfo ci = { .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
                               .pNext = &ic, .pApplicationInfo = &app };
    VkInstance instance;
    assert(create_instance(&ci, NULL, &instance) == VK_SUCCESS);
    assert(!ic.u.pLayerInfo);
    assert(vkGetInstanceProcAddr(instance, "vkKnownUnmodified") == (PFN_vkVoidFunction)sentinel);
    VkLayerDeviceLink dl = { .pfnNextGetInstanceProcAddr = fake_gipa, .pfnNextGetDeviceProcAddr = fake_gdpa };
    VkLayerDeviceCreateInfo dc = { .sType = VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO,
                                  .function = VK_LAYER_LINK_INFO };
    VkDeviceCreateInfo di = { .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .pNext = &dc };
    VkDevice device[2];
    for (int n = 0; n < 2; ++n) {
        dc.u.pLayerInfo = &dl;
        assert(create_device((VkPhysicalDevice)instance, &di, NULL, &device[n]) == VK_SUCCESS);
        assert(!dc.u.pLayerInfo);
        assert(vkGetDeviceProcAddr(device[n], "vkQueuePresentKHR") == (PFN_vkVoidFunction)present);
        assert(vkGetDeviceProcAddr(device[n], "vkKnownUnmodified") == (PFN_vkVoidFunction)sentinel);
        assert(!vkGetDeviceProcAddr(device[n], "vkUnknown"));
    }
    VkSwapchainKHR swapchains[2];
    for (int n = 0; n < 2; ++n)
        assert(create_swapchain(device[0], NULL, NULL, &swapchains[n]) == VK_SUCCESS);
    VkPresentInfoKHR pi = { .sType = VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,
                           .swapchainCount = 2, .pSwapchains = swapchains };
    struct device *d = device_for(device[0]);
    uint64_t before = monotonic_ns();
    d->swapchains->next = before + 20000000;
    d->swapchains->link->next = before + 20000000;
    present_result = VK_SUBOPTIMAL_KHR;
    assert(present((VkQueue)device[0], &pi) == VK_SUBOPTIMAL_KHR);
    assert(monotonic_ns() >= before + 20000000);
    assert(d->swapchains->next == before + 21000000);
    assert(d->swapchains->link->next == before + 21000000);
    uint64_t saved = d->swapchains->next;
    present_result = VK_ERROR_OUT_OF_DATE_KHR;
    assert(present((VkQueue)device[0], &pi) == VK_ERROR_OUT_OF_DATE_KHR);
    assert(d->swapchains->next == saved);
    present_result = VK_SUCCESS;
    VkResult results[] = { VK_ERROR_OUT_OF_DATE_KHR, VK_SUCCESS };
    pi.pResults = results;
    d->swapchains->link->next = 42;
    assert(present((VkQueue)device[0], &pi) == VK_SUCCESS);
    assert(d->swapchains->link->next == 42);
    pi.pResults = NULL;
    for (int n = 0; n < 2; ++n) destroy_swapchain(device[0], swapchains[n], NULL);
    /* Device pacers are independent, including concurrent present callers. */
    pthread_t threads[2];
    for (int n = 0; n < 2; ++n) assert(!pthread_create(&threads[n], NULL, thread_present, device[n]));
    for (int n = 0; n < 2; ++n) assert(!pthread_join(threads[n], NULL));
    assert(presents == 11);
    for (int n = 0; n < 2; ++n) destroy_device(device[n], NULL);
    destroy_instance(instance, NULL);
    assert(!devices && !instances && destroyed == 3);
    /* A translator instance still forwards every present but has no pacer. */
    created = 0;
    app.pEngineName = "DXVK";
    ic.u.pLayerInfo = &il;
    assert(create_instance(&ci, NULL, &instance) == VK_SUCCESS);
    dc.u.pLayerInfo = &dl;
    assert(create_device((VkPhysicalDevice)instance, &di, NULL, &device[0]) == VK_SUCCESS);
    assert(create_swapchain(device[0], NULL, NULL, &swapchains[0]) == VK_SUCCESS);
    d = device_for(device[0]);
    assert(!d->period && !d->swapchains);
    pi.swapchainCount = 1;
    assert(present((VkQueue)device[0], &pi) == VK_SUCCESS && presents == 12);
    assert(!d->period && !d->swapchains);
    destroy_swapchain(device[0], swapchains[0], NULL);
    destroy_device(device[0], NULL);
    destroy_instance(instance, NULL);
    assert(!devices && !instances && destroyed == 5);
    puts("layer: dispatch, overrides, engine bypass, batch, errors and 2 concurrent devices passed");
}
