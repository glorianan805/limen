/* SPDX-License-Identifier: MIT
 * Reproduce PoE's NIS image requirements without game/FEX code. Run with one
 * VK_DRIVER_FILES and retain loader diagnostics. Never binds an incompatible
 * memory type: an external-host query is a capability check, not permission
 * to import an optimal image after the driver rejects that query.
 */
#include <vulkan/vulkan.h>
#include <dlfcn.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#define CHECK(x) do { VkResult result = (x); if (result != VK_SUCCESS) { \
    fprintf(stderr, "%s returned %d\n", #x, result); return 1; } } while (0)
int main(int argc, char **argv) {
    if (argc != 2 && argc != 3) return 2;
    if (argc == 3 && strcmp(argv[2], "--exercise")) return 2;
    void *loader = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    if (!loader) { fprintf(stderr, "%s\n", dlerror()); return 2; }
    PFN_vkGetInstanceProcAddr gipa = (void *)dlsym(loader, "vkGetInstanceProcAddr");
    if (!gipa) return 2;
    PFN_vkCreateInstance create = (void *)gipa(NULL, "vkCreateInstance");
    VkApplicationInfo app = {.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .pApplicationName = "limen-poe-image-memory", .apiVersion = VK_API_VERSION_1_3};
    VkInstanceCreateInfo ici = {.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo = &app};
    VkInstance instance;
    CHECK(create(&ici, NULL, &instance));
#define IFN(n) PFN_vk##n n = (void *)gipa(instance, "vk" #n)
    IFN(EnumeratePhysicalDevices); IFN(GetPhysicalDeviceProperties2);
    IFN(GetPhysicalDeviceMemoryProperties); IFN(GetPhysicalDeviceImageFormatProperties2);
    IFN(GetPhysicalDeviceQueueFamilyProperties); IFN(CreateDevice); IFN(DestroyInstance);
    uint32_t count = 1;
    VkPhysicalDevice physical;
    CHECK(EnumeratePhysicalDevices(instance, &count, &physical));
    VkPhysicalDeviceDriverProperties driver = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
    VkPhysicalDeviceProperties2 props = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext = &driver};
    GetPhysicalDeviceProperties2(physical, &props);
    printf("driver=%s id=%u device=%s\n", driver.driverName, driver.driverID, props.properties.deviceName);
    VkPhysicalDeviceMemoryProperties memory;
    GetPhysicalDeviceMemoryProperties(physical, &memory);
    for (uint32_t i = 0; i < memory.memoryTypeCount; i++)
        printf("type=%u flags=0x%x heap=%u\n", i, memory.memoryTypes[i].propertyFlags, memory.memoryTypes[i].heapIndex);
    count = 0;
    GetPhysicalDeviceQueueFamilyProperties(physical, &count, NULL);
    VkQueueFamilyProperties *families = calloc(count, sizeof(*families));
    if (!families) return 1;
    GetPhysicalDeviceQueueFamilyProperties(physical, &count, families);
    uint32_t family = 0;
    while (family < count && !(families[family].queueFlags & VK_QUEUE_GRAPHICS_BIT)) family++;
    free(families);
    if (family == count) return 1;
    float priority = 1;
    VkDeviceQueueCreateInfo queue = {.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex = family, .queueCount = 1, .pQueuePriorities = &priority};
    VkDeviceCreateInfo dci = {.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .queueCreateInfoCount = 1, .pQueueCreateInfos = &queue};
    VkDevice device;
    CHECK(CreateDevice(physical, &dci, NULL, &device));
    PFN_vkGetDeviceProcAddr gdpa = (void *)gipa(instance, "vkGetDeviceProcAddr");
#define DFN(n) PFN_vk##n n = (void *)gdpa(device, "vk" #n)
    DFN(CreateImage); DFN(GetImageMemoryRequirements); DFN(DestroyImage); DFN(DestroyDevice);
    VkImageCreateInfo image_info = {.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
        .imageType = VK_IMAGE_TYPE_2D, .format = VK_FORMAT_R32G32B32A32_SFLOAT,
        .extent = {2, 64, 1}, .mipLevels = 1, .arrayLayers = 1,
        .samples = VK_SAMPLE_COUNT_1_BIT, .tiling = VK_IMAGE_TILING_OPTIMAL,
        .usage = VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_SAMPLED_BIT};
    VkImage image;
    CHECK(CreateImage(device, &image_info, NULL, &image));
    VkMemoryRequirements req;
    GetImageMemoryRequirements(device, image, &req);
    printf("image=%" PRIx64 " format=%d extent=2x64x1 tiling=%d usage=0x%x bits=0x%x size=%" PRIu64 " alignment=%" PRIu64 "\n",
        (uint64_t)image, image_info.format, image_info.tiling, image_info.usage, req.memoryTypeBits, req.size, req.alignment);
    VkPhysicalDeviceExternalImageFormatInfo external = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO,
        .handleType = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT};
    VkPhysicalDeviceImageFormatInfo2 query = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2,
        .pNext = &external, .format = image_info.format, .type = image_info.imageType,
        .tiling = image_info.tiling, .usage = image_info.usage};
    VkExternalImageFormatProperties ext_props = {.sType = VK_STRUCTURE_TYPE_EXTERNAL_IMAGE_FORMAT_PROPERTIES};
    VkImageFormatProperties2 format_props = {.sType = VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2, .pNext = &ext_props};
    VkResult external_result = GetPhysicalDeviceImageFormatProperties2(physical, &query, &format_props);
    printf("optimal_host_pointer_query=%d external_features=0x%x max_levels=%u max_layers=%u samples=0x%x\n",
        external_result, ext_props.externalMemoryProperties.externalMemoryFeatures,
        format_props.imageFormatProperties.maxMipLevels,
        format_props.imageFormatProperties.maxArrayLayers,
        format_props.imageFormatProperties.sampleCounts);
    DestroyImage(device, image, NULL);
    if (argc == 3) {
        /* These shapes still need tiled backing. Keep their requirements in
         * the evidence so a wider HOST_VISIBLE claim cannot hide here. */
        for (unsigned variant = 0; variant < 3; variant++) {
            VkImageCreateInfo guarded = image_info;
            if (variant == 0) guarded.mipLevels = 2;
            if (variant == 1) guarded.arrayLayers = 2;
            if (variant == 2) guarded.usage |= VK_IMAGE_USAGE_STORAGE_BIT;
            CHECK(CreateImage(device, &guarded, NULL, &image));
            GetImageMemoryRequirements(device, image, &req);
            printf("guard_case=%u levels=%u layers=%u usage=0x%x bits=0x%x\n",
                variant, guarded.mipLevels, guarded.arrayLayers, guarded.usage, req.memoryTypeBits);
            DestroyImage(device, image, NULL);
        }
        /* Explicit diagnostic sibling adds TRANSFER_SRC for a GPU readback.
         * This is an allocation/data test, not presentation qualification. */
        DFN(AllocateMemory); DFN(FreeMemory); DFN(BindImageMemory);
        DFN(CreateBuffer); DFN(DestroyBuffer); DFN(GetBufferMemoryRequirements);
        DFN(BindBufferMemory); DFN(MapMemory); DFN(UnmapMemory);
        DFN(InvalidateMappedMemoryRanges); DFN(CreateCommandPool); DFN(DestroyCommandPool);
        DFN(AllocateCommandBuffers); DFN(BeginCommandBuffer); DFN(EndCommandBuffer);
        DFN(CmdPipelineBarrier); DFN(CmdClearColorImage); DFN(CmdCopyImageToBuffer);
        DFN(GetDeviceQueue); DFN(QueueSubmit); DFN(QueueWaitIdle);
        image_info.usage |= VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
        CHECK(CreateImage(device, &image_info, NULL, &image));
        GetImageMemoryRequirements(device, image, &req);
        uint32_t type = 0;
        while (type < memory.memoryTypeCount &&
               (!(req.memoryTypeBits & (1u << type)) ||
                !(memory.memoryTypes[type].propertyFlags & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT))) type++;
        if (type == memory.memoryTypeCount) {
            fprintf(stderr, "diagnostic sibling has no host-visible type\n");
            return 1;
        }
        VkMemoryAllocateInfo alloc = {.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            .allocationSize = req.size, .memoryTypeIndex = type};
        VkDeviceMemory image_memory;
        CHECK(AllocateMemory(device, &alloc, NULL, &image_memory));
        CHECK(BindImageMemory(device, image, image_memory, 0));
        void *mapped;
        CHECK(MapMemory(device, image_memory, 0, VK_WHOLE_SIZE, 0, &mapped));
        printf("diagnostic_image_type=%u flags=0x%x bind=0 map=0\n", type, memory.memoryTypes[type].propertyFlags);
        UnmapMemory(device, image_memory);
        VkBufferCreateInfo bci = {.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
            .size = 2048, .usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT};
        VkBuffer buffer;
        CHECK(CreateBuffer(device, &bci, NULL, &buffer));
        GetBufferMemoryRequirements(device, buffer, &req);
        type = 0;
        while (type < memory.memoryTypeCount &&
               (!(req.memoryTypeBits & (1u << type)) ||
                !(memory.memoryTypes[type].propertyFlags & VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT))) type++;
        if (type == memory.memoryTypeCount) return 1;
        alloc.allocationSize = req.size; alloc.memoryTypeIndex = type;
        VkDeviceMemory buffer_memory;
        CHECK(AllocateMemory(device, &alloc, NULL, &buffer_memory));
        CHECK(BindBufferMemory(device, buffer, buffer_memory, 0));
        VkCommandPoolCreateInfo pci = {.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, .queueFamilyIndex = family};
        VkCommandPool pool;
        CHECK(CreateCommandPool(device, &pci, NULL, &pool));
        VkCommandBufferAllocateInfo cai = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            .commandPool = pool, .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY, .commandBufferCount = 1};
        VkCommandBuffer command;
        CHECK(AllocateCommandBuffers(device, &cai, &command));
        VkCommandBufferBeginInfo begin = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
        CHECK(BeginCommandBuffer(command, &begin));
        VkImageMemoryBarrier barrier = {.sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
            .dstAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
            .oldLayout = VK_IMAGE_LAYOUT_UNDEFINED, .newLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
            .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED, .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
            .image = image, .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
        CmdPipelineBarrier(command, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT,
            0, 0, NULL, 0, NULL, 1, &barrier);
        VkClearColorValue color = {.float32 = {.25f, .5f, .75f, 1.f}};
        CmdClearColorImage(command, image, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, &color, 1, &barrier.subresourceRange);
        barrier.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT; barrier.dstAccessMask = VK_ACCESS_TRANSFER_READ_BIT;
        barrier.oldLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL; barrier.newLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL;
        CmdPipelineBarrier(command, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT,
            0, 0, NULL, 0, NULL, 1, &barrier);
        VkBufferImageCopy copy = {.imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1}, .imageExtent = {2, 64, 1}};
        CmdCopyImageToBuffer(command, image, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, buffer, 1, &copy);
        VkBufferMemoryBarrier host = {.sType = VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER,
            .srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT, .dstAccessMask = VK_ACCESS_HOST_READ_BIT,
            .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED, .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
            .buffer = buffer, .size = VK_WHOLE_SIZE};
        CmdPipelineBarrier(command, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_HOST_BIT,
            0, 0, NULL, 1, &host, 0, NULL);
        CHECK(EndCommandBuffer(command));
        VkQueue device_queue;
        GetDeviceQueue(device, family, 0, &device_queue);
        VkSubmitInfo submit = {.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &command};
        CHECK(QueueSubmit(device_queue, 1, &submit, VK_NULL_HANDLE));
        CHECK(QueueWaitIdle(device_queue));
        CHECK(MapMemory(device, buffer_memory, 0, VK_WHOLE_SIZE, 0, &mapped));
        VkMappedMemoryRange range = {.sType = VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE, .memory = buffer_memory, .size = VK_WHOLE_SIZE};
        CHECK(InvalidateMappedMemoryRanges(device, 1, &range));
        unsigned mismatches = 0;
        for (unsigned i = 0; i < 512; i++) mismatches += ((float *)mapped)[i] != color.float32[i % 4];
        printf("diagnostic_gpu_clear_readback_components=512 mismatches=%u\n", mismatches);
        UnmapMemory(device, buffer_memory);
        DestroyCommandPool(device, pool, NULL);
        DestroyBuffer(device, buffer, NULL); FreeMemory(device, buffer_memory, NULL);
        DestroyImage(device, image, NULL); FreeMemory(device, image_memory, NULL);
        if (mismatches) return 1;
    }
    DestroyDevice(device, NULL);
    DestroyInstance(instance, NULL);
    dlclose(loader);
    return 0;
}
