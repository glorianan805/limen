/* Native decoder probe, compiled only into a separately named diagnostic host.
 * The accompanying process-proxy test sends these commands to real workers.
 * This file is deliberately absent from the production renderer build.
 */
#include "vk_decoder_global_state.h"
#include "render_thread_info_vk.h"
#include "gfxstream/BumpPool.h"
#include "gfxstream/virtio-gpu-gfxstream-renderer-unstable.h"
#include "gfxstream/host/external_object_manager.h"
#include <cstdio>
#include <map>
#include <unistd.h>

using namespace gfxstream::host::vk;
namespace {
struct Probe {
    VkInstance instance{};
    VkDevice device{};
    VkImage image{};
    VkDeviceMemory memory{};
    VkQueue queue{};
    VkQueue boxedQueue{};
    uint32_t family{};
    bool initializedLayout = false;
    VkSemaphore pendingSemaphore{};
    VkFence pendingFence{};
    VkCommandPool pendingPool{};
    stream_renderer_image_layout layout{};
};
std::map<uint32_t, Probe> probes;
}

extern "C" __attribute__((visibility("default")))
int limen_native_image_probe(uint32_t ctx, const uint32_t* words) {
    auto* decoder = VkDecoderGlobalState::get();
    gfxstream::base::BumpPool pool;
    auto& p = probes[ctx];
    const uint32_t operation = words[1];
    const uint32_t resource = words[2];
    auto fail = [&](const char* stage, VkResult result) {
        fprintf(stderr, "native-image ctx=%u stage=%s result=%d\n", ctx, stage, result);
        return int(result ? result : VK_ERROR_UNKNOWN);
    };
    if (operation == 0 || operation == 4 || operation == 5) {
        if (stream_renderer_resource_get_image_layout(resource, &p.layout))
            return fail("layout", VK_ERROR_INITIALIZATION_FAILED);
        if (operation == 0 && ctx == 9) {
            const char *directory = getenv("LIMEN_NATIVE_PROBE_DIRECTORY");
            if (!directory) return fail("metadata-directory", VK_ERROR_UNKNOWN);
            FILE *metadata = fopen((std::string(directory) + "/metal-layout").c_str(), "wb");
            if (!metadata) return fail("metadata-open", VK_ERROR_UNKNOWN);
            const size_t written = fwrite(&p.layout, 1, sizeof(p.layout), metadata);
            fclose(metadata);
            if (written != sizeof(p.layout)) return fail("metadata-write", VK_ERROR_UNKNOWN);
        }
        static thread_local std::unique_ptr<RenderThreadInfoVk> threadInfo;
        if (!RenderThreadInfoVk::get()) threadInfo = std::make_unique<RenderThreadInfoVk>();
        RenderThreadInfoVk::get()->ctx_id = ctx;
        VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO};
        app.apiVersion = VK_API_VERSION_1_2;
        VkInstanceCreateInfo ici{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};
        ici.pApplicationInfo = &app;
        VkResult result = decoder->on_vkCreateInstance(&pool, 0, &ici, nullptr, &p.instance);
        if (result) return fail("instance", result);
        uint32_t count = 1;
        VkPhysicalDevice physical{};
        result = decoder->on_vkEnumeratePhysicalDevices(&pool, 0, p.instance, &count, &physical);
        if (result && result != VK_INCOMPLETE) return fail("physical", result);
        auto* ivk = dispatch_VkInstance(p.instance);
        uint32_t families = 0;
        ivk->vkGetPhysicalDeviceQueueFamilyProperties(unbox_VkPhysicalDevice(physical), &families, nullptr);
        std::vector<VkQueueFamilyProperties> properties(families);
        ivk->vkGetPhysicalDeviceQueueFamilyProperties(unbox_VkPhysicalDevice(physical), &families, properties.data());
        while (p.family < families && !(properties[p.family].queueFlags & VK_QUEUE_GRAPHICS_BIT)) ++p.family;
        if (p.family == families) return fail("queue-family", VK_ERROR_INITIALIZATION_FAILED);
        float priority = 1;
        VkDeviceQueueCreateInfo qci{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO};
        qci.queueFamilyIndex = p.family;
        qci.queueCount = 1;
        qci.pQueuePriorities = &priority;
        VkDeviceCreateInfo dci{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};
        VkPhysicalDeviceTimelineSemaphoreFeatures timeline{VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES};
        timeline.timelineSemaphore = VK_TRUE;
        dci.pNext = &timeline;
        dci.queueCreateInfoCount = 1;
        dci.pQueueCreateInfos = &qci;
        result = decoder->on_vkCreateDevice(&pool, 0, physical, &dci, nullptr, &p.device);
        if (result) return fail("device", result);
        auto* vk = dispatch_VkDevice(p.device);
        vk->vkGetDeviceQueue(unbox_VkDevice(p.device), p.family, 0, &p.queue);
        decoder->on_vkGetDeviceQueue(&pool, 0, p.device, p.family, 0, &p.boxedQueue);
        VkExternalMemoryImageCreateInfo external{VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO};
        external.handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;
        VkImageCreateInfo ci{VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO};
        ci.pNext = &external;
        ci.flags = p.layout.flags;
        ci.imageType = VK_IMAGE_TYPE_2D;
        ci.format = VkFormat(p.layout.format);
        ci.extent = {p.layout.width, p.layout.height, p.layout.depth};
        ci.mipLevels = p.layout.mip_levels;
        ci.arrayLayers = p.layout.array_layers;
        ci.samples = VkSampleCountFlagBits(p.layout.samples);
        ci.tiling = VkImageTiling(p.layout.tiling);
        ci.usage = p.layout.usage;
        ci.initialLayout = VK_IMAGE_LAYOUT_PREINITIALIZED;
        result = decoder->on_vkCreateImage(&pool, 0, p.device, &ci, nullptr, &p.image);
        if (result) return fail("image", result);
        VkMemoryRequirements requirements{};
        decoder->on_vkGetImageMemoryRequirements(&pool, 0, p.device, unbox_VkImage(p.image), &requirements);
        VkImportColorBufferGOOGLE import{VK_STRUCTURE_TYPE_IMPORT_COLOR_BUFFER_GOOGLE};
        import.colorBuffer = resource;
        VkMemoryDedicatedAllocateInfo dedicated{VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO};
        dedicated.image = unbox_VkImage(p.image);
        dedicated.pNext = &import;
        VkMemoryAllocateInfo ai{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};
        ai.pNext = &dedicated;
        ai.allocationSize = p.layout.allocation_size;
        ai.memoryTypeIndex = __builtin_ctz(requirements.memoryTypeBits);
        auto blob = gfxstream::host::ExternalObjectManager::get()->getImportedBlob(ctx, resource);
        if (!blob || !blob->imageLayout) return fail("registry", VK_ERROR_INVALID_EXTERNAL_HANDLE);
        const auto original = blob->imageLayout;
        if (operation == 4) {
            switch (words[3]) {
                case 0: ++blob->imageLayout->row_pitch; break;
                case 1: ++blob->imageLayout->offset; break;
                case 2: blob->imageLayout->format = VK_FORMAT_R32_UINT; break;
                case 3: blob->imageLayout->tiling = VK_IMAGE_TILING_OPTIMAL; break;
                case 4: ++blob->imageLayout->allocation_size; break;
                case 5: ++blob->imageLayout->bind_offset; break;
                case 6: ++blob->imageLayout->device_uuid[0]; break;
                case 7: ++blob->imageLayout->driver_uuid[0]; break;
                case 8: ++blob->imageLayout->alignment; break;
                case 9: ++blob->imageLayout->subresource_size; break;
                default: return fail("bad-test-case", VK_ERROR_UNKNOWN);
            }
        }
        if (operation == 5) {
            const char* directory = getenv("LIMEN_NATIVE_PROBE_DIRECTORY");
            if (!directory) return fail("test-directory", VK_ERROR_UNKNOWN);
            const std::string path = std::string(directory) + "/pending-" + std::to_string(ctx);
            FILE* marker = fopen(path.c_str(), "w");
            if (!marker) return fail("marker", VK_ERROR_UNKNOWN);
            fprintf(marker, "%d\n", getpid());
            fclose(marker);
            // Deliberately hold an imported descriptor and a VkImage before allocation.
            // The parent test kills only this disposable native worker here.
            sleep(30);
        }
        result = decoder->on_vkAllocateMemory(&pool, 0, p.device, &ai, nullptr, &p.memory);
        if (operation == 4) {
            blob->imageLayout = original;
            decoder->on_vkDestroyImage(&pool, 0, p.device, unbox_VkImage(p.image), nullptr);
            decoder->on_vkDestroyDevice(&pool, 0, p.device, nullptr);
            decoder->on_vkDestroyInstance(&pool, 0, p.instance, nullptr);
            probes.erase(ctx);
            if (result != VK_ERROR_INVALID_EXTERNAL_HANDLE)
                return fail("accepted-mismatch", result ? result : VK_ERROR_UNKNOWN);
            fprintf(stderr, "native-image ctx=%u rejected-layout case=%u\n", ctx, words[3]);
            return 0;
        }
        if (result) return fail("allocate", result);
        result = decoder->on_vkBindImageMemory(&pool, 0, p.device, unbox_VkImage(p.image), unbox_VkDeviceMemory(p.memory), 0);
        if (result) return fail("bind", result);
        fprintf(stderr, "native-image ctx=%u imported pitch=%llu offset=%llu size=%llu\n", ctx,
                (unsigned long long)p.layout.row_pitch, (unsigned long long)p.layout.offset,
                (unsigned long long)p.layout.allocation_size);
        return 0;
    }
    if (!p.device || !p.memory) return fail("not-initialized", VK_ERROR_INITIALIZATION_FAILED);
    auto* vk = dispatch_VkDevice(p.device);
    const VkDevice device = unbox_VkDevice(p.device);
    const VkImage image = unbox_VkImage(p.image);
    if (operation == 9) {
        uint64_t value = UINT64_MAX;
        const VkResult semaphore = vk->vkGetSemaphoreCounterValue(device, unbox_VkSemaphore(p.pendingSemaphore), &value);
        const VkResult fence = vk->vkGetFenceStatus(device, unbox_VkFence(p.pendingFence));
        fprintf(stderr, "native-image ctx=%u release-audit fence-status=%d semaphore-status=%d value=%llu\n",
            ctx, fence, semaphore, (unsigned long long)value);
        return 0;
    }
    if (operation == 7) {
        if (!p.pendingFence || vk->vkGetFenceStatus(device, unbox_VkFence(p.pendingFence)) != VK_NOT_READY)
            return fail("not-pending", VK_ERROR_UNKNOWN);
        VkSemaphoreSignalInfo signal{VK_STRUCTURE_TYPE_SEMAPHORE_SIGNAL_INFO};
        signal.semaphore = unbox_VkSemaphore(p.pendingSemaphore);
        signal.value = 1;
        VkResult result = decoder->on_vkSignalSemaphore(&pool, 0, p.device, &signal);
        if (result) return fail("signal-semaphore", result);
        fprintf(stderr, "native-image ctx=%u GPU-signal-without-wait\n", ctx);
        return 0;
    }
    if (operation == 8) {
        if (!p.pendingFence || vk->vkGetFenceStatus(device, unbox_VkFence(p.pendingFence)) != VK_SUCCESS)
            return fail("release-not-complete", VK_ERROR_UNKNOWN);
        decoder->on_vkDestroyFence(&pool, 0, p.device, unbox_VkFence(p.pendingFence), nullptr);
        decoder->on_vkDestroySemaphore(&pool, 0, p.device, unbox_VkSemaphore(p.pendingSemaphore), nullptr);
        vk->vkDestroyCommandPool(device, p.pendingPool, nullptr);
        p.pendingFence = VK_NULL_HANDLE;
        p.initializedLayout = true;
        fprintf(stderr, "native-image ctx=%u delayed-GPU-complete\n", ctx);
        return 0;
    }
    if (operation == 3) {
        decoder->on_vkDestroyImage(&pool, 0, p.device, unbox_VkImage(p.image), nullptr);
        decoder->on_vkFreeMemory(&pool, 0, p.device, unbox_VkDeviceMemory(p.memory), nullptr);
        decoder->on_vkDestroyDevice(&pool, 0, p.device, nullptr);
        decoder->on_vkDestroyInstance(&pool, 0, p.instance, nullptr);
        probes.erase(ctx);
        fprintf(stderr, "native-image ctx=%u released\n", ctx);
        return 0;
    }
    VkCommandPool commandPool{};
    VkCommandPoolCreateInfo cpci{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
    cpci.queueFamilyIndex = p.family;
    VkResult result = vk->vkCreateCommandPool(device, &cpci, nullptr, &commandPool);
    if (result) return fail("command-pool", result);
    VkCommandBuffer command{};
    VkCommandBufferAllocateInfo cai{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO};
    cai.commandPool = commandPool;
    cai.level = VK_COMMAND_BUFFER_LEVEL_PRIMARY;
    cai.commandBufferCount = 1;
    result = vk->vkAllocateCommandBuffers(device, &cai, &command);
    if (result) return fail("command", result);
    VkCommandBufferBeginInfo begin{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    result = vk->vkBeginCommandBuffer(command, &begin);
    if (result) return fail("begin", result);
    VkImageMemoryBarrier barrier{VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER};
    barrier.oldLayout = p.initializedLayout ? VK_IMAGE_LAYOUT_GENERAL : VK_IMAGE_LAYOUT_PREINITIALIZED;
    barrier.newLayout = VK_IMAGE_LAYOUT_GENERAL;
    barrier.srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
    barrier.dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
    barrier.image = image;
    barrier.subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
    barrier.srcAccessMask = VK_ACCESS_HOST_WRITE_BIT;
    barrier.dstAccessMask = operation == 1 || operation == 6 ? VK_ACCESS_TRANSFER_WRITE_BIT : VK_ACCESS_TRANSFER_READ_BIT;
    vk->vkCmdPipelineBarrier(command, VK_PIPELINE_STAGE_HOST_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT,
                             0, 0, nullptr, 0, nullptr, 1, &barrier);
    if (operation == 1 || operation == 6) {
        VkClearColorValue color{{1, 0, 0, 1}};
        vk->vkCmdClearColorImage(command, image, VK_IMAGE_LAYOUT_GENERAL, &color, 1, &barrier.subresourceRange);
    }
    VkBuffer readback{};
    VkDeviceMemory readbackMemory{};
    if (operation == 2) {
        VkBufferCreateInfo bci{VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO};
        bci.size = p.layout.width * p.layout.height * 4;
        bci.usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT;
        result = vk->vkCreateBuffer(device, &bci, nullptr, &readback);
        if (result) return fail("readback-buffer", result);
        VkMemoryRequirements req{};
        vk->vkGetBufferMemoryRequirements(device, readback, &req);
        VkPhysicalDeviceMemoryProperties props{};
        // The raw device's physical memory properties are queried via its instance.
        uint32_t count = 1;
        VkPhysicalDevice physical{};
        decoder->on_vkEnumeratePhysicalDevices(&pool, 0, p.instance, &count, &physical);
        dispatch_VkInstance(p.instance)->vkGetPhysicalDeviceMemoryProperties(unbox_VkPhysicalDevice(physical), &props);
        uint32_t index = 0;
        for (; index < props.memoryTypeCount; ++index) {
            if ((req.memoryTypeBits & (1u << index)) &&
                (props.memoryTypes[index].propertyFlags & (VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)) ==
                 (VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)) break;
        }
        if (index == props.memoryTypeCount) return fail("readback-type", VK_ERROR_FEATURE_NOT_PRESENT);
        VkMemoryAllocateInfo ai{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO};
        ai.allocationSize = req.size;
        ai.memoryTypeIndex = index;
        result = vk->vkAllocateMemory(device, &ai, nullptr, &readbackMemory);
        if (result) return fail("readback-memory", result);
        result = vk->vkBindBufferMemory(device, readback, readbackMemory, 0);
        if (result) return fail("readback-bind", result);
        VkBufferImageCopy region{};
        region.imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1};
        region.imageExtent = {p.layout.width, p.layout.height, 1};
        vk->vkCmdCopyImageToBuffer(command, image, VK_IMAGE_LAYOUT_GENERAL, readback, 1, &region);
    }
    VkMemoryBarrier release{VK_STRUCTURE_TYPE_MEMORY_BARRIER};
    release.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT;
    release.dstAccessMask = VK_ACCESS_HOST_READ_BIT;
    vk->vkCmdPipelineBarrier(command, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_HOST_BIT,
                             0, 1, &release, 0, nullptr, 0, nullptr);
    result = vk->vkEndCommandBuffer(command);
    if (result) return fail("end", result);
    VkFence fence{};
    VkFenceCreateInfo fci{VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    result = operation == 6 ? decoder->on_vkCreateFence(&pool, 0, p.device, &fci, nullptr, &fence) :
        vk->vkCreateFence(device, &fci, nullptr, &fence);
    if (result) return fail("fence", result);
    VkSubmitInfo submit{VK_STRUCTURE_TYPE_SUBMIT_INFO};
    submit.commandBufferCount = 1;
    submit.pCommandBuffers = &command;
    VkTimelineSemaphoreSubmitInfo timeline{VK_STRUCTURE_TYPE_TIMELINE_SEMAPHORE_SUBMIT_INFO};
    const uint64_t waitValue = 1;
    const VkPipelineStageFlags waitStage = VK_PIPELINE_STAGE_ALL_COMMANDS_BIT;
    VkSemaphore nativeWait{};
    if (operation == 6) {
        VkSemaphoreTypeCreateInfo type{VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO};
        type.semaphoreType = VK_SEMAPHORE_TYPE_TIMELINE;
        VkSemaphoreCreateInfo sci{VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO};
        sci.pNext = &type;
        result = decoder->on_vkCreateSemaphore(&pool, 0, p.device, &sci, nullptr, &p.pendingSemaphore);
        if (result) return fail("timeline", result);
        timeline.waitSemaphoreValueCount = 1;
        timeline.pWaitSemaphoreValues = &waitValue;
        submit.pNext = &timeline;
        submit.waitSemaphoreCount = 1;
        nativeWait = unbox_VkSemaphore(p.pendingSemaphore);
        submit.pWaitSemaphores = &nativeWait;
        submit.pWaitDstStageMask = &waitStage;
    }
    result = operation == 6 ? decoder->on_vkQueueSubmit(&pool, 0, p.boxedQueue, 1, &submit, unbox_VkFence(fence)) :
        vk->vkQueueSubmit(p.queue, 1, &submit, fence);
    if (result) return fail("submit", result);
    if (operation == 6) {
        if (vk->vkGetFenceStatus(device, unbox_VkFence(fence)) != VK_NOT_READY)
            return fail("pending-fence", VK_ERROR_UNKNOWN);
        p.pendingFence = fence;
        p.pendingPool = commandPool;
        const uint64_t deviceId = reinterpret_cast<uintptr_t>(p.device);
        const uint64_t fenceId = reinterpret_cast<uintptr_t>(fence);
        uint32_t release[] = {0xa000, uint32_t(deviceId), uint32_t(deviceId >> 32),
                              uint32_t(fenceId), uint32_t(fenceId >> 32)};
        stream_renderer_command command{};
        command.ctx_id = ctx;
        command.cmd = reinterpret_cast<uint8_t*>(release);
        command.cmd_size = sizeof(release);
        result = VkResult(stream_renderer_submit_cmd(&command));
        if (result) return fail("normal-export-sync", VkResult(result));
        fprintf(stderr, "native-image ctx=%u GPU-pending before IPC acknowledgement\n", ctx);
        return 0;
    }
    result = vk->vkWaitForFences(device, 1, &fence, VK_TRUE, 10000000000ull);
    if (result) return fail("GPU-completion", result);
    p.initializedLayout = true;
    if (operation == 2) {
        void* bytes{};
        result = vk->vkMapMemory(device, readbackMemory, 0, VK_WHOLE_SIZE, 0, &bytes);
        if (result) return fail("readback-map", result);
        auto* pixels = static_cast<unsigned char*>(bytes);
        const unsigned red = p.layout.format == VK_FORMAT_B8G8R8A8_UNORM ? 2 : 0;
        for (uint32_t i = 0; i < p.layout.width * p.layout.height; ++i) {
            for (unsigned c = 0; c < 4; ++c) {
                const unsigned expected = c == red || c == 3 ? 255 : 0;
                if (pixels[i * 4 + c] != expected) {
                    fprintf(stderr, "native-image mismatch pixel=%u channel=%u actual=%u expected=%u\n", i, c, pixels[i * 4 + c], expected);
                    return fail("pixels", VK_ERROR_UNKNOWN);
                }
            }
        }
        vk->vkUnmapMemory(device, readbackMemory);
        vk->vkDestroyBuffer(device, readback, nullptr);
        vk->vkFreeMemory(device, readbackMemory, nullptr);
        fprintf(stderr, "native-image ctx=%u pixels=%u exact\n", ctx, p.layout.width * p.layout.height);
    }
    vk->vkDestroyFence(device, fence, nullptr);
    vk->vkDestroyCommandPool(device, commandPool, nullptr);
    fprintf(stderr, "native-image ctx=%u GPU-complete operation=%u\n", ctx, operation);
    return 0;
}
