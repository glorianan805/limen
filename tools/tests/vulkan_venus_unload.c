/* Guest regression: a Vulkan worker exits after its Venus ICD was unloaded. */
#include <vulkan/vulkan.h>
#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static pthread_barrier_t unloaded, finish;
static int failed;
#define CHECK(call) do { VkResult result = (call); if (result != VK_SUCCESS) { \
    fprintf(stderr, "%s: %d\n", #call, result); failed = 1; goto done; } } while (0)

static void *worker(void *unused)
{
    (void)unused;
    void *loader = dlopen("libvulkan.so.1", RTLD_NOW | RTLD_LOCAL);
    VkInstance instance = VK_NULL_HANDLE;
    VkDevice device = VK_NULL_HANDLE;
    if (!loader) { fprintf(stderr, "%s\n", dlerror()); failed = 1; goto done; }
    PFN_vkGetInstanceProcAddr gipa = dlsym(loader, "vkGetInstanceProcAddr");
    if (!gipa) { failed = 1; goto done; }
    PFN_vkCreateInstance create = (PFN_vkCreateInstance)gipa(NULL, "vkCreateInstance");
    VkApplicationInfo app = { .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
                             .apiVersion = VK_API_VERSION_1_1 };
    VkInstanceCreateInfo ci = { .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
                                .pApplicationInfo = &app };
    CHECK(create(&ci, NULL, &instance));
    PFN_vkEnumeratePhysicalDevices enumerate = (PFN_vkEnumeratePhysicalDevices)gipa(instance, "vkEnumeratePhysicalDevices");
    uint32_t count = 1;
    VkPhysicalDevice physical;
    CHECK(enumerate(instance, &count, &physical));
    if (!count) { failed = 1; goto done; }
    PFN_vkGetPhysicalDeviceQueueFamilyProperties queues = (PFN_vkGetPhysicalDeviceQueueFamilyProperties)gipa(instance, "vkGetPhysicalDeviceQueueFamilyProperties");
    count = 0; queues(physical, &count, NULL);
    VkQueueFamilyProperties *props = calloc(count, sizeof(*props));
    if (!props) { failed = 1; goto done; }
    queues(physical, &count, props);
    uint32_t family = 0;
    while (family < count && !props[family].queueCount) ++family;
    free(props);
    if (family == count) { failed = 1; goto done; }
    float priority = 1;
    VkDeviceQueueCreateInfo queue = { .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex = family, .queueCount = 1, .pQueuePriorities = &priority };
    VkDeviceCreateInfo dc = { .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
                             .queueCreateInfoCount = 1, .pQueueCreateInfos = &queue };
    PFN_vkCreateDevice create_device = (PFN_vkCreateDevice)gipa(instance, "vkCreateDevice");
    CHECK(create_device(physical, &dc, NULL, &device));
    FILE *loaded_maps = fopen("/proc/self/maps", "r");
    char loaded_line[2048];
    int venus_loaded = 0;
    if (!loaded_maps) { failed = 1; goto done; }
    while (fgets(loaded_line, sizeof(loaded_line), loaded_maps))
        if (strstr(loaded_line, "libvulkan_virtio.so")) venus_loaded = 1;
    fclose(loaded_maps);
    if (!venus_loaded) {
        fprintf(stderr, "The test did not load Venus\n"); failed = 1; goto done;
    }
    ((PFN_vkDestroyDevice)gipa(instance, "vkDestroyDevice"))(device, NULL);
    device = VK_NULL_HANDLE;
    ((PFN_vkDestroyInstance)gipa(instance, "vkDestroyInstance"))(instance, NULL);
    instance = VK_NULL_HANDLE;
done:
    /* Error paths are a failed run; the process exits after joining the thread. */
    if (loader) dlclose(loader);
    pthread_barrier_wait(&unloaded);
    pthread_barrier_wait(&finish);
    return NULL;
}

int main(void)
{
    pthread_barrier_init(&unloaded, NULL, 2);
    pthread_barrier_init(&finish, NULL, 2);
    for (unsigned cycle = 0; cycle < 32; ++cycle) {
        pthread_t thread;
        if (pthread_create(&thread, NULL, worker, NULL)) return 1;
        pthread_barrier_wait(&unloaded);
        FILE *maps = fopen("/proc/self/maps", "r");
        if (!maps) return 1;
        char line[2048];
        int resident = 0;
        while (fgets(line, sizeof(line), maps))
            if (strstr(line, "libvulkan_virtio.so")) resident = 1;
        fclose(maps);
        if (resident) { fprintf(stderr, "ICD still resident: cycle %u\n", cycle); failed = 1; }
        pthread_barrier_wait(&finish);
        pthread_join(thread, NULL);
        if (failed) return 1;
    }
    puts("PASS: 32 device/instance/unload/thread-exit cycles; ICD unmapped before thread exit");
    return 0;
}
