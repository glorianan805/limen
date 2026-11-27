#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <vulkan/vulkan.h>

static int has_instance_extension(const char *name) {
    uint32_t count = 0;
    VkResult result = vkEnumerateInstanceExtensionProperties(NULL, &count, NULL);
    if (result != VK_SUCCESS) return 0;
    VkExtensionProperties *extensions = calloc(count, sizeof(*extensions));
    if (count != 0 && extensions == NULL) return 0;
    result = vkEnumerateInstanceExtensionProperties(NULL, &count, extensions);
    int found = 0;
    if (result == VK_SUCCESS) {
        for (uint32_t i = 0; i < count; ++i) {
            if (strcmp(extensions[i].extensionName, name) == 0) {
                found = 1;
                break;
            }
        }
    }
    free(extensions);
    return found;
}

static int create_device(VkPhysicalDevice physical_device) {
    uint32_t family_count = 0;
    vkGetPhysicalDeviceQueueFamilyProperties(physical_device, &family_count, NULL);
    if (family_count == 0) {
        fprintf(stderr, "KosmicKrisp exposes no queue families\n");
        return 0;
    }
    VkQueueFamilyProperties *families = calloc(family_count, sizeof(*families));
    if (families == NULL) return 0;
    vkGetPhysicalDeviceQueueFamilyProperties(physical_device, &family_count, families);
    uint32_t family = UINT32_MAX;
    for (uint32_t i = 0; i < family_count; ++i) {
        if (families[i].queueCount != 0 &&
            (families[i].queueFlags & (VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT)) != 0) {
            family = i;
            break;
        }
    }
    free(families);
    if (family == UINT32_MAX) {
        fprintf(stderr, "KosmicKrisp exposes no graphics or compute queue\n");
        return 0;
    }

    const float priority = 1.0f;
    VkDeviceQueueCreateInfo queue = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex = family,
        .queueCount = 1,
        .pQueuePriorities = &priority,
    };
    VkDeviceCreateInfo create = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .queueCreateInfoCount = 1,
        .pQueueCreateInfos = &queue,
    };
    VkDevice device = VK_NULL_HANDLE;
    VkResult result = vkCreateDevice(physical_device, &create, NULL, &device);
    if (result != VK_SUCCESS) {
        fprintf(stderr, "vkCreateDevice failed: %d\n", result);
        return 0;
    }
    VkQueue selected_queue = VK_NULL_HANDLE;
    vkGetDeviceQueue(device, family, 0, &selected_queue);
    if (selected_queue == VK_NULL_HANDLE) {
        fprintf(stderr, "vkGetDeviceQueue returned a null queue\n");
        vkDestroyDevice(device, NULL);
        return 0;
    }
    result = vkDeviceWaitIdle(device);
    vkDestroyDevice(device, NULL);
    if (result != VK_SUCCESS) {
        fprintf(stderr, "vkDeviceWaitIdle failed: %d\n", result);
        return 0;
    }
    printf("KOSMICKRISP_DEVICE_CREATE_OK:queue_family=%u\n", family);
    return 1;
}

int main(void) {
    uint32_t api_version = VK_API_VERSION_1_0;
    VkResult result = vkEnumerateInstanceVersion(&api_version);
    if (result != VK_SUCCESS) {
        fprintf(stderr, "vkEnumerateInstanceVersion failed: %d\n", result);
        return 1;
    }
    const uint32_t requested_api =
        api_version < VK_API_VERSION_1_3 ? api_version : VK_API_VERSION_1_3;
    const char *enabled_extensions[1];
    uint32_t enabled_extension_count = 0;
    VkInstanceCreateFlags flags = 0;
    if (has_instance_extension(VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME)) {
        enabled_extensions[enabled_extension_count++] =
            VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
        flags |= VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR;
    }
    VkApplicationInfo app = {
        .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .pApplicationName = "Limen KosmicKrisp host smoke",
        .applicationVersion = 1,
        .pEngineName = "Limen",
        .engineVersion = 1,
        .apiVersion = requested_api,
    };
    VkInstanceCreateInfo create = {
        .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        .flags = flags,
        .pApplicationInfo = &app,
        .enabledExtensionCount = enabled_extension_count,
        .ppEnabledExtensionNames = enabled_extensions,
    };
    VkInstance instance = VK_NULL_HANDLE;
    result = vkCreateInstance(&create, NULL, &instance);
    if (result != VK_SUCCESS) {
        fprintf(stderr, "vkCreateInstance failed: %d\n", result);
        return 1;
    }
    uint32_t device_count = 0;
    result = vkEnumeratePhysicalDevices(instance, &device_count, NULL);
    if (result != VK_SUCCESS || device_count == 0) {
        fprintf(stderr, "KosmicKrisp selected no physical device (result=%d count=%u)\n", result, device_count);
        vkDestroyInstance(instance, NULL);
        return 1;
    }
    VkPhysicalDevice devices[16];
    if (device_count > 16) device_count = 16;
    result = vkEnumeratePhysicalDevices(instance, &device_count, devices);
    if (result != VK_SUCCESS) {
        fprintf(stderr, "vkEnumeratePhysicalDevices failed: %d\n", result);
        vkDestroyInstance(instance, NULL);
        return 1;
    }
    PFN_vkGetPhysicalDeviceProperties2 get_properties2 =
        (PFN_vkGetPhysicalDeviceProperties2)vkGetInstanceProcAddr(instance, "vkGetPhysicalDeviceProperties2");
    int found_kosmickrisp = 0;
    int created_kosmickrisp_device = 0;
    for (uint32_t i = 0; i < device_count; ++i) {
        VkPhysicalDeviceProperties properties;
        vkGetPhysicalDeviceProperties(devices[i], &properties);
        VkPhysicalDeviceDriverProperties driver = {
            .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES,
        };
        VkPhysicalDeviceProperties2 properties2 = {
            .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
            .pNext = &driver,
        };
        if (get_properties2 != NULL) get_properties2(devices[i], &properties2);
        printf("device=%s driver=%s api=%u.%u.%u\n", properties.deviceName,
               driver.driverName, VK_VERSION_MAJOR(properties.apiVersion),
               VK_VERSION_MINOR(properties.apiVersion), VK_VERSION_PATCH(properties.apiVersion));
        if (strstr(driver.driverName, "MoltenVK") != NULL || strstr(properties.deviceName, "MoltenVK") != NULL) {
            fprintf(stderr, "selected ICD exposed MoltenVK; refusing fallback\n");
            vkDestroyInstance(instance, NULL);
            return 1;
        }
        if (strstr(driver.driverName, "KosmicKrisp") != NULL) {
            found_kosmickrisp = 1;
            if (create_device(devices[i])) created_kosmickrisp_device = 1;
        }
    }
    vkDestroyInstance(instance, NULL);
    if (!found_kosmickrisp) {
        fprintf(stderr, "selected ICD did not report a KosmicKrisp driver\n");
        return 1;
    }
    if (!created_kosmickrisp_device) {
        fprintf(stderr, "selected KosmicKrisp ICD could not create a logical device\n");
        return 1;
    }
    printf("KOSMICKRISP_HOST_SMOKE_OK\n");
    return 0;
}
