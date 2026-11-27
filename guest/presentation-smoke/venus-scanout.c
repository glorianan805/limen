#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#include <drm_fourcc.h>
#include <virtgpu_drm.h>
#include <vulkan/vulkan.h>
#include <xf86drm.h>
#include <xf86drmMode.h>

enum { WIDTH = 1280, HEIGHT = 720, PIXEL_BYTES = 4 };

#define CHECK_VK(call)                                                        \
    do {                                                                      \
        VkResult check_result = (call);                                       \
        if (check_result != VK_SUCCESS) {                                     \
            fprintf(stderr, "%s failed: %d\n", #call, check_result);         \
            return EXIT_FAILURE;                                              \
        }                                                                     \
    } while (0)

static void die(const char *operation) {
    fprintf(stderr, "%s: %s\n", operation, strerror(errno));
    exit(EXIT_FAILURE);
}

static uint64_t fnv64(const uint8_t *bytes, size_t length) {
    uint64_t hash = UINT64_C(0xcbf29ce484222325);
    for (size_t index = 0; index < length; ++index) {
        hash ^= bytes[index];
        hash *= UINT64_C(0x100000001b3);
    }
    return hash;
}

static uint32_t memory_type(VkPhysicalDevice physical, uint32_t bits,
                            VkMemoryPropertyFlags required) {
    VkPhysicalDeviceMemoryProperties properties;
    vkGetPhysicalDeviceMemoryProperties(physical, &properties);
    for (uint32_t index = 0; index < properties.memoryTypeCount; ++index) {
        if ((bits & (1u << index)) != 0 &&
            (properties.memoryTypes[index].propertyFlags & required) ==
                required) {
            return index;
        }
    }
    return UINT32_MAX;
}

static drmModeConnector *connected_connector(int fd, drmModeRes *resources) {
    for (int index = 0; index < resources->count_connectors; ++index) {
        drmModeConnector *connector =
            drmModeGetConnector(fd, resources->connectors[index]);
        if (connector != NULL && connector->connection == DRM_MODE_CONNECTED &&
            connector->count_modes > 0) {
            return connector;
        }
        drmModeFreeConnector(connector);
    }
    return NULL;
}

static uint32_t choose_crtc(int fd, drmModeRes *resources,
                            drmModeConnector *connector) {
    if (connector->encoder_id != 0) {
        drmModeEncoder *encoder = drmModeGetEncoder(fd, connector->encoder_id);
        if (encoder != NULL) {
            const uint32_t crtc_id = encoder->crtc_id;
            drmModeFreeEncoder(encoder);
            if (crtc_id != 0) return crtc_id;
        }
    }
    return resources->count_crtcs > 0 ? resources->crtcs[0] : 0;
}

int main(void) {
    VkApplicationInfo application = {
        .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .pApplicationName = "limen-venus-scanout",
        .apiVersion = VK_API_VERSION_1_1,
    };
    VkInstanceCreateInfo instance_info = {
        .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        .pApplicationInfo = &application,
    };
    VkInstance instance = VK_NULL_HANDLE;
    CHECK_VK(vkCreateInstance(&instance_info, NULL, &instance));

    uint32_t physical_count = 1;
    VkPhysicalDevice physical = VK_NULL_HANDLE;
    CHECK_VK(vkEnumeratePhysicalDevices(instance, &physical_count, &physical));
    if (physical_count == 0) {
        fprintf(stderr, "no Vulkan physical device\n");
        return EXIT_FAILURE;
    }

    uint32_t family_count = 0;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &family_count, NULL);
    VkQueueFamilyProperties *families = calloc(family_count, sizeof(*families));
    if (families == NULL) die("calloc queue families");
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &family_count, families);
    uint32_t family = UINT32_MAX;
    for (uint32_t index = 0; index < family_count; ++index) {
        if ((families[index].queueFlags & VK_QUEUE_TRANSFER_BIT) != 0) {
            family = index;
            break;
        }
    }
    free(families);
    if (family == UINT32_MAX) {
        fprintf(stderr, "no Vulkan transfer queue\n");
        return EXIT_FAILURE;
    }

    const float priority = 1.0f;
    VkDeviceQueueCreateInfo queue_info = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex = family,
        .queueCount = 1,
        .pQueuePriorities = &priority,
    };
    const char *extensions[] = {VK_KHR_EXTERNAL_MEMORY_FD_EXTENSION_NAME,
                                VK_EXT_EXTERNAL_MEMORY_DMA_BUF_EXTENSION_NAME};
    VkDeviceCreateInfo device_info = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .queueCreateInfoCount = 1,
        .pQueueCreateInfos = &queue_info,
        .enabledExtensionCount = 2,
        .ppEnabledExtensionNames = extensions,
    };
    VkDevice device = VK_NULL_HANDLE;
    CHECK_VK(vkCreateDevice(physical, &device_info, NULL, &device));
    VkQueue queue = VK_NULL_HANDLE;
    vkGetDeviceQueue(device, family, 0, &queue);

    VkExternalMemoryImageCreateInfo external_image = {
        .sType = VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
        .handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
    };
    VkImageCreateInfo image_info = {
        .sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
        .pNext = &external_image,
        .imageType = VK_IMAGE_TYPE_2D,
        .format = VK_FORMAT_B8G8R8A8_UNORM,
        .extent = {WIDTH, HEIGHT, 1},
        .mipLevels = 1,
        .arrayLayers = 1,
        .samples = VK_SAMPLE_COUNT_1_BIT,
        .tiling = VK_IMAGE_TILING_LINEAR,
        .usage = VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
        .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
        .initialLayout = VK_IMAGE_LAYOUT_UNDEFINED,
    };
    VkImage image = VK_NULL_HANDLE;
    CHECK_VK(vkCreateImage(device, &image_info, NULL, &image));
    VkMemoryRequirements image_requirements;
    vkGetImageMemoryRequirements(device, image, &image_requirements);
    uint32_t image_memory_type =
        memory_type(physical, image_requirements.memoryTypeBits, 0);
    if (image_memory_type == UINT32_MAX) {
        fprintf(stderr, "no memory type for scanout image\n");
        return EXIT_FAILURE;
    }
    VkExportMemoryAllocateInfo export_info = {
        .sType = VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO,
        .handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
    };
    VkMemoryAllocateInfo image_allocate = {
        .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .pNext = &export_info,
        .allocationSize = image_requirements.size,
        .memoryTypeIndex = image_memory_type,
    };
    VkDeviceMemory image_memory = VK_NULL_HANDLE;
    CHECK_VK(vkAllocateMemory(device, &image_allocate, NULL, &image_memory));
    CHECK_VK(vkBindImageMemory(device, image, image_memory, 0));

    const VkDeviceSize readback_size = (VkDeviceSize)WIDTH * HEIGHT * PIXEL_BYTES;
    VkBufferCreateInfo buffer_info = {
        .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
        .size = readback_size,
        .usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT,
        .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
    };
    VkBuffer readback = VK_NULL_HANDLE;
    CHECK_VK(vkCreateBuffer(device, &buffer_info, NULL, &readback));
    VkMemoryRequirements buffer_requirements;
    vkGetBufferMemoryRequirements(device, readback, &buffer_requirements);
    uint32_t readback_type = memory_type(
        physical, buffer_requirements.memoryTypeBits,
        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
    if (readback_type == UINT32_MAX) {
        readback_type = memory_type(physical, buffer_requirements.memoryTypeBits,
                                    VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT);
    }
    if (readback_type == UINT32_MAX) {
        fprintf(stderr, "no host-visible readback memory\n");
        return EXIT_FAILURE;
    }
    VkMemoryAllocateInfo readback_allocate = {
        .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize = buffer_requirements.size,
        .memoryTypeIndex = readback_type,
    };
    VkDeviceMemory readback_memory = VK_NULL_HANDLE;
    CHECK_VK(vkAllocateMemory(device, &readback_allocate, NULL, &readback_memory));
    CHECK_VK(vkBindBufferMemory(device, readback, readback_memory, 0));

    VkCommandPoolCreateInfo pool_info = {
        .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
        .queueFamilyIndex = family,
    };
    VkCommandPool pool = VK_NULL_HANDLE;
    CHECK_VK(vkCreateCommandPool(device, &pool_info, NULL, &pool));
    VkCommandBufferAllocateInfo command_info = {
        .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        .commandPool = pool,
        .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
        .commandBufferCount = 1,
    };
    VkCommandBuffer command = VK_NULL_HANDLE;
    CHECK_VK(vkAllocateCommandBuffers(device, &command_info, &command));
    VkCommandBufferBeginInfo begin = {
        .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
        .flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
    };
    CHECK_VK(vkBeginCommandBuffer(command, &begin));
    VkImageMemoryBarrier to_transfer = {
        .sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
        .srcAccessMask = 0,
        .dstAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
        .oldLayout = VK_IMAGE_LAYOUT_UNDEFINED,
        .newLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
        .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
        .image = image,
        .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1},
    };
    vkCmdPipelineBarrier(command, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,
                         VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, NULL, 0, NULL, 1,
                         &to_transfer);
    const VkClearColorValue color = {.float32 = {0.125f, 0.75f, 0.875f, 1.0f}};
    VkImageSubresourceRange range = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
    vkCmdClearColorImage(command, image, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                         &color, 1, &range);
    VkImageMemoryBarrier to_source = to_transfer;
    to_source.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT;
    to_source.dstAccessMask = VK_ACCESS_TRANSFER_READ_BIT;
    to_source.oldLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;
    to_source.newLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL;
    vkCmdPipelineBarrier(command, VK_PIPELINE_STAGE_TRANSFER_BIT,
                         VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, NULL, 0, NULL, 1,
                         &to_source);
    VkBufferImageCopy copy = {
        .bufferOffset = 0,
        .bufferRowLength = 0,
        .bufferImageHeight = 0,
        .imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1},
        .imageOffset = {0, 0, 0},
        .imageExtent = {WIDTH, HEIGHT, 1},
    };
    vkCmdCopyImageToBuffer(command, image, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                           readback, 1, &copy);
    VkImageMemoryBarrier to_general = to_source;
    to_general.srcAccessMask = VK_ACCESS_TRANSFER_READ_BIT;
    to_general.dstAccessMask = VK_ACCESS_MEMORY_READ_BIT;
    to_general.oldLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL;
    to_general.newLayout = VK_IMAGE_LAYOUT_GENERAL;
    vkCmdPipelineBarrier(command, VK_PIPELINE_STAGE_TRANSFER_BIT,
                         VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, 0, 0, NULL, 0,
                         NULL, 1, &to_general);
    CHECK_VK(vkEndCommandBuffer(command));
    VkSubmitInfo submit = {
        .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
        .commandBufferCount = 1,
        .pCommandBuffers = &command,
    };
    CHECK_VK(vkQueueSubmit(queue, 1, &submit, VK_NULL_HANDLE));
    CHECK_VK(vkQueueWaitIdle(queue));

    void *readback_pixels = NULL;
    CHECK_VK(vkMapMemory(device, readback_memory, 0, readback_size, 0,
                         &readback_pixels));
    VkMappedMemoryRange mapped = {
        .sType = VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE,
        .memory = readback_memory,
        .offset = 0,
        .size = VK_WHOLE_SIZE,
    };
    CHECK_VK(vkInvalidateMappedMemoryRanges(device, 1, &mapped));
    const uint64_t rendered_hash = fnv64(readback_pixels, (size_t)readback_size);

    PFN_vkGetMemoryFdKHR get_memory_fd =
        (PFN_vkGetMemoryFdKHR)vkGetDeviceProcAddr(device, "vkGetMemoryFdKHR");
    if (get_memory_fd == NULL) {
        fprintf(stderr, "vkGetMemoryFdKHR is unavailable\n");
        return EXIT_FAILURE;
    }
    VkMemoryGetFdInfoKHR fd_info = {
        .sType = VK_STRUCTURE_TYPE_MEMORY_GET_FD_INFO_KHR,
        .memory = image_memory,
        .handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
    };
    int dma_buf = -1;
    CHECK_VK(get_memory_fd(device, &fd_info, &dma_buf));

    const int card = open("/dev/dri/card0", O_RDWR | O_CLOEXEC);
    if (card < 0) die("open card0");
    struct drm_virtgpu_context_set_param context_parameter = {
        .param = VIRTGPU_CONTEXT_PARAM_CAPSET_ID,
        .value = VIRTGPU_DRM_CAPSET_VENUS,
    };
    struct drm_virtgpu_context_init context = {
        .num_params = 1,
        .ctx_set_params = (uintptr_t)&context_parameter,
    };
    if (drmIoctl(card, DRM_IOCTL_VIRTGPU_CONTEXT_INIT, &context) != 0)
        die("DRM_IOCTL_VIRTGPU_CONTEXT_INIT");

    uint32_t gem_handle = 0;
    if (drmPrimeFDToHandle(card, dma_buf, &gem_handle) != 0)
        die("drmPrimeFDToHandle");
    close(dma_buf);

    VkImageSubresource subresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0};
    VkSubresourceLayout layout;
    vkGetImageSubresourceLayout(device, image, &subresource, &layout);
    if (layout.rowPitch > UINT32_MAX || layout.offset > UINT32_MAX) {
        fprintf(stderr, "scanout layout exceeds DRM limits\n");
        return EXIT_FAILURE;
    }
    const uint32_t handles[4] = {gem_handle, 0, 0, 0};
    const uint32_t pitches[4] = {(uint32_t)layout.rowPitch, 0, 0, 0};
    const uint32_t offsets[4] = {(uint32_t)layout.offset, 0, 0, 0};
    uint32_t framebuffer = 0;
    if (drmModeAddFB2(card, WIDTH, HEIGHT, DRM_FORMAT_XRGB8888, handles,
                      pitches, offsets, &framebuffer, 0) != 0)
        die("drmModeAddFB2");

    drmModeRes *resources = drmModeGetResources(card);
    if (resources == NULL) die("drmModeGetResources");
    drmModeConnector *connector = connected_connector(card, resources);
    if (connector == NULL) {
        fprintf(stderr, "no connected DRM connector\n");
        return EXIT_FAILURE;
    }
    const uint32_t crtc_id = choose_crtc(card, resources, connector);
    drmModeModeInfo mode = connector->modes[0];
    if (crtc_id == 0 || mode.hdisplay != WIDTH || mode.vdisplay != HEIGHT) {
        fprintf(stderr, "unexpected DRM display configuration\n");
        return EXIT_FAILURE;
    }
    uint32_t connector_id = connector->connector_id;
    if (drmModeSetCrtc(card, crtc_id, framebuffer, 0, 0, &connector_id, 1,
                       &mode) != 0)
        die("drmModeSetCrtc");

    sleep(2);
    printf("LIMEN_VENUS_SCANOUT_PIXELS_OK:fnv64=%016" PRIx64 "\n",
           rendered_hash);
    fflush(stdout);

    if (drmModeSetCrtc(card, crtc_id, 0, 0, 0, NULL, 0, NULL) != 0)
        die("disable DRM CRTC");
    if (drmModeRmFB(card, framebuffer) != 0) die("drmModeRmFB");
    struct drm_gem_close close_gem = {.handle = gem_handle};
    if (drmIoctl(card, DRM_IOCTL_GEM_CLOSE, &close_gem) != 0)
        die("DRM_IOCTL_GEM_CLOSE");
    close(card);
    vkUnmapMemory(device, readback_memory);
    vkDestroyCommandPool(device, pool, NULL);
    vkDestroyBuffer(device, readback, NULL);
    vkFreeMemory(device, readback_memory, NULL);
    vkDestroyImage(device, image, NULL);
    vkFreeMemory(device, image_memory, NULL);
    vkDestroyDevice(device, NULL);
    vkDestroyInstance(instance, NULL);
    sleep(1);
    printf("LIMEN_VENUS_SCANOUT_TEARDOWN_OK\n");
    printf("LIMEN_VENUS_SCANOUT_OK\n");
    fflush(stdout);
    return EXIT_SUCCESS;
}
