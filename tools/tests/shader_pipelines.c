/* Native/guest Vulkan creation correctness; tiny shaders aren't a timing baseline. */
#define _POSIX_C_SOURCE 200809L
#include <vulkan/vulkan.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define CHECK(call) do { VkResult r = (call); if (r != VK_SUCCESS) { fprintf(stderr, "%s: %d\n", #call, r); exit(1); } } while (0)

static VkShaderModule module(VkDevice device, const char *path) {
    FILE *file = fopen(path, "rb"); if (!file) { perror(path); exit(1); }
    fseek(file, 0, SEEK_END); long length = ftell(file); rewind(file);
    if (length <= 0 || length % 4) exit(1);
    uint32_t *code = malloc((size_t)length); if (!code) exit(1);
    if (fread(code, 1, (size_t)length, file) != (size_t)length) exit(1);
    fclose(file);
    VkShaderModuleCreateInfo info = { .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO, .codeSize = (size_t)length, .pCode = code };
    VkShaderModule shader; CHECK(vkCreateShaderModule(device, &info, NULL, &shader)); free(code); return shader;
}

static VkResult create_graphics(VkDevice device, VkPipelineLayout layout, VkRenderPass pass, VkShaderModule shader, VkPipelineCache cache, VkPipeline *pipeline) {
    VkPipelineShaderStageCreateInfo stage = { .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_VERTEX_BIT, .module = shader, .pName = "main" };
    VkPipelineVertexInputStateCreateInfo vi = { .sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO };
    VkPipelineInputAssemblyStateCreateInfo ia = { .sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, .topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST };
    VkPipelineRasterizationStateCreateInfo rs = { .sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO, .rasterizerDiscardEnable = VK_TRUE, .lineWidth = 1.0f };
    VkGraphicsPipelineCreateInfo info = { .sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO, .stageCount = 1, .pStages = &stage, .pVertexInputState = &vi, .pInputAssemblyState = &ia, .pRasterizationState = &rs, .layout = layout, .renderPass = pass };
    *pipeline = VK_NULL_HANDLE;
    VkResult result = vkCreateGraphicsPipelines(device, cache, 1, &info, NULL, pipeline);
    if (result != VK_SUCCESS && *pipeline != VK_NULL_HANDLE) { fprintf(stderr, "failed single create returned a handle\n"); exit(1); }
    return result;
}
static VkResult graphics(VkDevice device, VkPipelineLayout layout, VkRenderPass pass, VkShaderModule shader) {
    VkPipeline pipeline;
    VkResult result = create_graphics(device, layout, pass, shader, VK_NULL_HANDLE, &pipeline);
    vkDestroyPipeline(device, pipeline, NULL);
    return result;
}

/* Real GPU writes distinguish index 0/1 and reset-to-zero after indirect draws.
 * No display, timing, or renderer readback path is involved.
 */
static void draw_index_control(VkPhysicalDevice physical, VkDevice device, uint32_t family, const char *path) {
    VkBufferCreateInfo bci = { .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .size = 1024,
        .usage = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT | VK_BUFFER_USAGE_INDEX_BUFFER_BIT };
    VkBuffer buffer; CHECK(vkCreateBuffer(device, &bci, NULL, &buffer));
    VkMemoryRequirements req; vkGetBufferMemoryRequirements(device, buffer, &req);
    VkPhysicalDeviceMemoryProperties mem; vkGetPhysicalDeviceMemoryProperties(physical, &mem);
    uint32_t type = 0;
    const VkMemoryPropertyFlags wanted = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    while (type < mem.memoryTypeCount && (!(req.memoryTypeBits & (1u << type)) || (mem.memoryTypes[type].propertyFlags & wanted) != wanted)) type++;
    if (type == mem.memoryTypeCount) exit(1);
    VkMemoryAllocateInfo ai = { .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, .allocationSize = req.size, .memoryTypeIndex = type };
    VkDeviceMemory allocation; CHECK(vkAllocateMemory(device, &ai, NULL, &allocation));
    CHECK(vkBindBufferMemory(device, buffer, allocation, 0));
    unsigned char *bytes; CHECK(vkMapMemory(device, allocation, 0, VK_WHOLE_SIZE, 0, (void**)&bytes));
    memset(bytes, 0xff, 1024);
    VkDrawIndirectCommand draws[2] = { {3, 1, 3, 0}, {3, 1, 6, 0} };
    VkDrawIndexedIndirectCommand indexed[2] = { {3, 1, 0, 12, 0}, {3, 1, 0, 15, 0} };
    uint32_t indices[3] = {0, 1, 2};
    memcpy(bytes + 256, draws, sizeof(draws)); memcpy(bytes + 512, indexed, sizeof(indexed)); memcpy(bytes + 768, indices, sizeof(indices));
    VkDescriptorSetLayoutBinding binding = { .binding = 0, .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .descriptorCount = 1, .stageFlags = VK_SHADER_STAGE_VERTEX_BIT };
    VkDescriptorSetLayoutCreateInfo slci = { .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, .bindingCount = 1, .pBindings = &binding };
    VkDescriptorSetLayout set_layout; CHECK(vkCreateDescriptorSetLayout(device, &slci, NULL, &set_layout));
    VkPipelineLayoutCreateInfo lci = { .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO, .setLayoutCount = 1, .pSetLayouts = &set_layout };
    VkPipelineLayout layout; CHECK(vkCreatePipelineLayout(device, &lci, NULL, &layout));
    VkDescriptorPoolSize size = { VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1 };
    VkDescriptorPoolCreateInfo dpci = { .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, .maxSets = 1, .poolSizeCount = 1, .pPoolSizes = &size };
    VkDescriptorPool descriptors; CHECK(vkCreateDescriptorPool(device, &dpci, NULL, &descriptors));
    VkDescriptorSetAllocateInfo dai = { .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, .descriptorPool = descriptors, .descriptorSetCount = 1, .pSetLayouts = &set_layout };
    VkDescriptorSet set; CHECK(vkAllocateDescriptorSets(device, &dai, &set));
    VkDescriptorBufferInfo dbi = { buffer, 0, 256 };
    VkWriteDescriptorSet write = { .sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, .dstSet = set, .descriptorCount = 1, .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .pBufferInfo = &dbi };
    vkUpdateDescriptorSets(device, 1, &write, 0, NULL);
    VkSubpassDescription sub = { .pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS };
    VkRenderPassCreateInfo rpci = { .sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO, .subpassCount = 1, .pSubpasses = &sub };
    VkRenderPass pass; CHECK(vkCreateRenderPass(device, &rpci, NULL, &pass));
    VkFramebufferCreateInfo fci = { .sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO, .renderPass = pass, .width = 1, .height = 1, .layers = 1 };
    VkFramebuffer framebuffer; CHECK(vkCreateFramebuffer(device, &fci, NULL, &framebuffer));
    VkShaderModule shader = module(device, path); VkPipeline pipeline;
    VkPipelineCacheCreateInfo cci = { .sType = VK_STRUCTURE_TYPE_PIPELINE_CACHE_CREATE_INFO };
    VkPipelineCache cache; CHECK(vkCreatePipelineCache(device, &cci, NULL, &cache));
    size_t empty_cache_size; CHECK(vkGetPipelineCacheData(device, cache, &empty_cache_size, NULL));
    CHECK(create_graphics(device, layout, pass, shader, cache, &pipeline));
    void *unsized_data = NULL;
    size_t unsized_size = 1024 * 1024;
    VkResult unsized_result = VK_SUCCESS;
    if (getenv("LIMEN_SHADER_CACHE_UNSIZED")) {
        unsized_data = malloc(unsized_size); if (!unsized_data) exit(1);
        unsized_result = vkGetPipelineCacheData(device, cache, &unsized_size, unsized_data);
    }
    size_t cache_size; CHECK(vkGetPipelineCacheData(device, cache, &cache_size, NULL));
    void *cache_data = malloc(cache_size); if (!cache_data) exit(1);
    CHECK(vkGetPipelineCacheData(device, cache, &cache_size, cache_data));
    if (unsized_data) {
        printf("SHADER_PROBE_CACHE_UNSIZED:result=%d bytes=%zu normal=%zu\n", unsized_result, unsized_size, cache_size); fflush(stdout);
        if (unsized_result != VK_SUCCESS || unsized_size != cache_size || memcmp(unsized_data, cache_data, cache_size)) exit(1);
        free(unsized_data);
    }
    vkDestroyPipeline(device, pipeline, NULL); vkDestroyPipelineCache(device, cache, NULL);
    cci.initialDataSize = cache_size; cci.pInitialData = cache_data;
    if (cache_size >= 32 && !memcmp((unsigned char*)cache_data + 28, "\x4c\x4d\x00\x02", 4)) {
        ((unsigned char*)cache_data)[31] = 1; /* Previous Limen archive UUID. */
        CHECK(vkCreatePipelineCache(device, &cci, NULL, &cache));
        size_t ignored_size; CHECK(vkGetPipelineCacheData(device, cache, &ignored_size, NULL));
        if (ignored_size != empty_cache_size) { fprintf(stderr, "old cache schema was accepted\n"); exit(1); }
        vkDestroyPipelineCache(device, cache, NULL);
        ((unsigned char*)cache_data)[31] = 2;
        puts("SHADER_PROBE_CACHE_OLD_SCHEMA_IGNORED");
    }
    CHECK(vkCreatePipelineCache(device, &cci, NULL, &cache)); free(cache_data);
    CHECK(create_graphics(device, layout, pass, shader, cache, &pipeline));
    printf("SHADER_PROBE_CACHE_ROUNDTRIP:bytes=%zu\n", cache_size);
    VkCommandPoolCreateInfo pci = { .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, .queueFamilyIndex = family };
    VkCommandPool pool; CHECK(vkCreateCommandPool(device, &pci, NULL, &pool));
    VkCommandBufferAllocateInfo cai = { .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, .commandPool = pool, .commandBufferCount = 1 };
    VkCommandBuffer command; CHECK(vkAllocateCommandBuffers(device, &cai, &command));
    VkCommandBufferBeginInfo bi = { .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO }; CHECK(vkBeginCommandBuffer(command, &bi));
    VkRenderPassBeginInfo begin = { .sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, .renderPass = pass, .framebuffer = framebuffer, .renderArea = {{0,0},{1,1}} };
    vkCmdBeginRenderPass(command, &begin, VK_SUBPASS_CONTENTS_INLINE);
    vkCmdBindPipeline(command, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline);
    vkCmdBindDescriptorSets(command, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &set, 0, NULL);
    vkCmdDraw(command, 3, 1, 0, 0);
    vkCmdDrawIndirect(command, buffer, 256, 2, sizeof(VkDrawIndirectCommand));
    vkCmdDraw(command, 3, 1, 9, 0);
    vkCmdBindIndexBuffer(command, buffer, 768, VK_INDEX_TYPE_UINT32);
    vkCmdDrawIndexedIndirect(command, buffer, 512, 2, sizeof(VkDrawIndexedIndirectCommand));
    vkCmdDrawIndexed(command, 3, 1, 0, 18, 0);
    vkCmdEndRenderPass(command);
    VkMemoryBarrier barrier = { .sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER, .srcAccessMask = VK_ACCESS_SHADER_WRITE_BIT, .dstAccessMask = VK_ACCESS_HOST_READ_BIT };
    vkCmdPipelineBarrier(command, VK_PIPELINE_STAGE_VERTEX_SHADER_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &barrier, 0, NULL, 0, NULL);
    CHECK(vkEndCommandBuffer(command));
    VkQueue queue; vkGetDeviceQueue(device, family, 0, &queue);
    VkSubmitInfo submit = { .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &command };
    CHECK(vkQueueSubmit(queue, 1, &submit, VK_NULL_HANDLE)); CHECK(vkQueueWaitIdle(queue));
    uint32_t *values = (uint32_t*)bytes;
    uint32_t expected[] = {0,0,1,0,0,1,0};
    for (unsigned i = 0; i < 21; i++) if (values[i] != expected[i / 3]) {
        fprintf(stderr, "DrawIndex vertex %u: got %u expected %u\n", i, values[i], expected[i / 3]); exit(1);
    }
    puts("SHADER_PROBE_DRAW_INDEX_OK:direct indirect indexed-indirect direct-reset 21-values"); fflush(stdout);
    vkDestroyCommandPool(device, pool, NULL); vkDestroyPipeline(device, pipeline, NULL); vkDestroyPipelineCache(device, cache, NULL);
    vkDestroyShaderModule(device, shader, NULL); vkDestroyFramebuffer(device, framebuffer, NULL); vkDestroyRenderPass(device, pass, NULL);
    vkDestroyDescriptorPool(device, descriptors, NULL); vkDestroyPipelineLayout(device, layout, NULL); vkDestroyDescriptorSetLayout(device, set_layout, NULL);
    vkUnmapMemory(device, allocation); vkDestroyBuffer(device, buffer, NULL); vkFreeMemory(device, allocation, NULL);
}

struct work_barrier { pthread_mutex_t mutex; pthread_cond_t cond; unsigned ready, total; };

/* Deliberate invalid-lifetime diagnostic: destroy a captured attachment before
 * submit. The host must reject the command, then accept a valid clear-only pass.
 * Venus's asynchronous submit may return success before the host sees the error;
 * the guest runner must also require the host's rejection log in that mode.
 */
static void image_control(VkPhysicalDevice physical, VkDevice device, uint32_t family) {
    VkImageCreateInfo ici = { .sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO, .imageType = VK_IMAGE_TYPE_2D,
        .format = VK_FORMAT_R8G8B8A8_UNORM, .extent = { 4, 4, 1 }, .mipLevels = 1, .arrayLayers = 1,
        .samples = VK_SAMPLE_COUNT_1_BIT, .tiling = VK_IMAGE_TILING_OPTIMAL,
        .usage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT, .sharingMode = VK_SHARING_MODE_EXCLUSIVE };
    VkImage image; CHECK(vkCreateImage(device, &ici, NULL, &image));
    VkImageViewCreateInfo vi = { .sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, .image = image,
        .viewType = VK_IMAGE_VIEW_TYPE_2D, .format = ici.format,
        .subresourceRange = { VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1 } };
    VkImageView view = VK_NULL_HANDLE;
    VkMemoryRequirements req; vkGetImageMemoryRequirements(device, image, &req);
    VkPhysicalDeviceMemoryProperties memory; vkGetPhysicalDeviceMemoryProperties(physical, &memory);
    uint32_t index = 0; while (index < memory.memoryTypeCount && !(req.memoryTypeBits & (1u << index))) index++;
    if (index == memory.memoryTypeCount) exit(1);
    VkMemoryAllocateInfo ai = { .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, .allocationSize = req.size, .memoryTypeIndex = index };
    VkDeviceMemory allocation; CHECK(vkAllocateMemory(device, &ai, NULL, &allocation));
    CHECK(vkBindImageMemory(device, image, allocation, 0));
    CHECK(vkCreateImageView(device, &vi, NULL, &view));
    VkAttachmentDescription attachment = { .format = ici.format, .samples = VK_SAMPLE_COUNT_1_BIT,
        .loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR, .storeOp = VK_ATTACHMENT_STORE_OP_STORE,
        .initialLayout = VK_IMAGE_LAYOUT_UNDEFINED, .finalLayout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
    VkAttachmentReference reference = { 0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL };
    VkSubpassDescription sub = { .pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS, .colorAttachmentCount = 1, .pColorAttachments = &reference };
    VkRenderPassCreateInfo rp = { .sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO, .attachmentCount = 1, .pAttachments = &attachment, .subpassCount = 1, .pSubpasses = &sub };
    VkRenderPass pass; CHECK(vkCreateRenderPass(device, &rp, NULL, &pass));
    VkFramebufferCreateInfo fi = { .sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO, .renderPass = pass, .attachmentCount = 1, .pAttachments = &view, .width = 4, .height = 4, .layers = 1 };
    VkFramebuffer framebuffer; CHECK(vkCreateFramebuffer(device, &fi, NULL, &framebuffer));
    VkCommandPoolCreateInfo pci = { .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, .queueFamilyIndex = family,
        .flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT };
    VkCommandPool pool; CHECK(vkCreateCommandPool(device, &pci, NULL, &pool));
    VkCommandBufferAllocateInfo cai = { .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, .commandPool = pool, .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY, .commandBufferCount = 1 };
    VkCommandBuffer command; CHECK(vkAllocateCommandBuffers(device, &cai, &command));
    VkCommandBufferBeginInfo bi = { .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO }; CHECK(vkBeginCommandBuffer(command, &bi));
    VkClearValue clear = { .color = { .float32 = { 1, 0, 0, 1 } } };
    VkRenderPassBeginInfo begin = { .sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, .renderPass = pass, .framebuffer = framebuffer, .renderArea = { { 0, 0 }, { 4, 4 } }, .clearValueCount = 1, .pClearValues = &clear };
    vkCmdBeginRenderPass(command, &begin, VK_SUBPASS_CONTENTS_INLINE); vkCmdEndRenderPass(command);
    CHECK(vkEndCommandBuffer(command));
    VkQueue queue; vkGetDeviceQueue(device, family, 0, &queue);
    VkSubmitInfo submit = { .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &command };
    if (getenv("LIMEN_SHADER_IMAGE_CONTROL")) {
        vkDestroyImageView(device, view, NULL);
        VkResult result = vkQueueSubmit(queue, 1, &submit, VK_NULL_HANDLE);
        printf("SHADER_PROBE_STALE_VIEW:submit=%d async=%u\n", result, getenv("LIMEN_SHADER_ASYNC_SUBMIT") != NULL); fflush(stdout);
        if (result != VK_ERROR_INITIALIZATION_FAILED && !(getenv("LIMEN_SHADER_ASYNC_SUBMIT") && result == VK_SUCCESS)) exit(1);
        CHECK(vkQueueWaitIdle(queue));
        CHECK(vkResetCommandBuffer(command, 0));
        vkDestroyFramebuffer(device, framebuffer, NULL);
        CHECK(vkCreateImageView(device, &vi, NULL, &view));
        CHECK(vkCreateFramebuffer(device, &fi, NULL, &framebuffer));
        begin.framebuffer = framebuffer;
        CHECK(vkBeginCommandBuffer(command, &bi));
        vkCmdBeginRenderPass(command, &begin, VK_SUBPASS_CONTENTS_INLINE); vkCmdEndRenderPass(command);
        CHECK(vkEndCommandBuffer(command));
    }
    CHECK(vkQueueSubmit(queue, 1, &submit, VK_NULL_HANDLE)); CHECK(vkQueueWaitIdle(queue));
    vkDestroyCommandPool(device, pool, NULL); vkDestroyFramebuffer(device, framebuffer, NULL);
    vkDestroyRenderPass(device, pass, NULL); vkDestroyImageView(device, view, NULL);
    vkDestroyImage(device, image, NULL); vkFreeMemory(device, allocation, NULL);
    if (getenv("LIMEN_SHADER_IMAGE_CONTROL")) puts("SHADER_PROBE_IMAGE_CONTROL_OK:rejected-stale then cleared-live-image");
    puts("SHADER_PROBE_CLEAR_SUBMIT_OK"); fflush(stdout);
}
struct thread_work { VkDevice device; VkPipelineLayout layout; VkShaderModule shader; uint32_t index, pipelines, family; struct work_barrier *barrier; };
static void *compile(void *data) {
    struct thread_work *work = data;
    /* This is the game-thread history that selects Venus's old async heuristic. */
    VkCommandPoolCreateInfo pci = { .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, .queueFamilyIndex = work->family };
    VkCommandPool pool; CHECK(vkCreateCommandPool(work->device, &pci, NULL, &pool));
    VkCommandBufferAllocateInfo ai = { .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, .commandPool = pool, .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY, .commandBufferCount = 1 };
    VkCommandBuffer command; CHECK(vkAllocateCommandBuffers(work->device, &ai, &command));
    VkCommandBufferBeginInfo begin = { .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO };
    CHECK(vkBeginCommandBuffer(command, &begin)); CHECK(vkEndCommandBuffer(command));
    printf("SHADER_PROBE_THREAD_READY:index=%u\n", work->index); fflush(stdout);
    pthread_mutex_lock(&work->barrier->mutex);
    if (++work->barrier->ready == work->barrier->total) pthread_cond_broadcast(&work->barrier->cond);
    while (work->barrier->ready != work->barrier->total) pthread_cond_wait(&work->barrier->cond, &work->barrier->mutex);
    pthread_mutex_unlock(&work->barrier->mutex);
    /* Cacheless calls on a shared device are legal without external locking. */
    for (uint32_t i = 0; i < work->pipelines; i++) {
        uint32_t value = work->index * work->pipelines + i;
        VkSpecializationMapEntry entry = { .constantID = 0, .offset = 0, .size = sizeof(value) };
        VkSpecializationInfo spec = { .mapEntryCount = 1, .pMapEntries = &entry, .dataSize = sizeof(value), .pData = &value };
        VkComputePipelineCreateInfo info = { .sType = VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, .stage = { .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_COMPUTE_BIT, .module = work->shader, .pName = "main", .pSpecializationInfo = &spec }, .layout = work->layout };
        VkPipeline pipeline; CHECK(vkCreateComputePipelines(work->device, VK_NULL_HANDLE, 1, &info, NULL, &pipeline));
        vkDestroyPipeline(work->device, pipeline, NULL);
    }
    vkDestroyCommandPool(work->device, pool, NULL);
    return NULL;
}

#include "pipeline_color_control.h"

int main(int argc, char **argv) {
    if (argc != 7) { fprintf(stderr, "usage: %s control.vert.spv subgroup.vert.spv work.comp.spv threads pipelines expect-rejection\n", argv[0]); return 2; }
    unsigned threads = (unsigned)strtoul(argv[4], NULL, 10), pipelines = (unsigned)strtoul(argv[5], NULL, 10);
    if (!threads || threads > 64 || !pipelines || pipelines > 10000) return 2;
    uint32_t ext_count = 0; CHECK(vkEnumerateInstanceExtensionProperties(NULL, &ext_count, NULL));
    VkExtensionProperties *extensions = calloc(ext_count, sizeof(*extensions));
    CHECK(vkEnumerateInstanceExtensionProperties(NULL, &ext_count, extensions));
    const char *portability = VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
    int portable = 0; for (uint32_t i = 0; i < ext_count; i++) portable |= !strcmp(extensions[i].extensionName, portability); free(extensions);
    VkApplicationInfo app = { .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO, .pApplicationName = "Limen shader pipelines", .apiVersion = VK_API_VERSION_1_3 };
    VkInstanceCreateInfo ici = { .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo = &app, .enabledExtensionCount = portable ? 1u : 0u, .ppEnabledExtensionNames = &portability, .flags = portable ? VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR : 0 };
    VkInstance instance; CHECK(vkCreateInstance(&ici, NULL, &instance));
    uint32_t count = 0; CHECK(vkEnumeratePhysicalDevices(instance, &count, NULL)); if (count != 1) { fprintf(stderr, "expected exactly one selected device, got %u\n", count); return 1; }
    VkPhysicalDevice physical; CHECK(vkEnumeratePhysicalDevices(instance, &count, &physical));
    VkPhysicalDeviceSubgroupProperties subgroup = { .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SUBGROUP_PROPERTIES };
    VkPhysicalDeviceDriverProperties driver = { .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES, .pNext = &subgroup };
    VkPhysicalDeviceProperties2 properties = { .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext = &driver };
    vkGetPhysicalDeviceProperties2(physical, &properties);
    printf("SHADER_PROBE_CACHE_UUID:");
    for (unsigned i = 0; i < VK_UUID_SIZE; i++) printf("%02x", properties.properties.pipelineCacheUUID[i]);
    putchar('\n');
    printf("SHADER_PROBE_DRIVER:id=%u name=%s subgroups=%#x size=%u operations=%#x\n", driver.driverID, driver.driverName, subgroup.supportedStages, subgroup.subgroupSize, subgroup.supportedOperations);
    uint32_t family_count = 0; vkGetPhysicalDeviceQueueFamilyProperties(physical, &family_count, NULL);
    VkQueueFamilyProperties *families = calloc(family_count, sizeof(*families)); vkGetPhysicalDeviceQueueFamilyProperties(physical, &family_count, families);
    uint32_t family = 0; while (family < family_count && (families[family].queueFlags & 3) != 3) family++; free(families); if (family == family_count) return 1;
    float priority = 1;
    VkDeviceQueueCreateInfo queue = { .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, .queueFamilyIndex = family, .queueCount = 1, .pQueuePriorities = &priority };
    CHECK(vkEnumerateDeviceExtensionProperties(physical, NULL, &ext_count, NULL)); extensions = calloc(ext_count, sizeof(*extensions)); CHECK(vkEnumerateDeviceExtensionProperties(physical, NULL, &ext_count, extensions));
    const char *subset = "VK_KHR_portability_subset"; portable = 0;
    for (uint32_t i = 0; i < ext_count; i++) portable |= !strcmp(extensions[i].extensionName, subset);
    free(extensions);
    VkDeviceCreateInfo dci = { .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .queueCreateInfoCount = 1, .pQueueCreateInfos = &queue, .enabledExtensionCount = portable ? 1u : 0u, .ppEnabledExtensionNames = &subset };
    VkPhysicalDeviceVulkan11Features features11 = { .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES };
    VkPhysicalDeviceFeatures2 features = { .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, .pNext = &features11 };
    vkGetPhysicalDeviceFeatures2(physical, &features);
    printf("SHADER_PROBE_DRAW_PARAMETERS:supported=%u\n", features11.shaderDrawParameters);
    VkPhysicalDeviceVulkan11Features enabled11 = { .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES, .shaderDrawParameters = features11.shaderDrawParameters };
    dci.pNext = &enabled11;
    VkPhysicalDeviceFeatures enabled = {0};
    const char *draw_test = getenv("LIMEN_SHADER_DRAW_INDEX_CONTROL");
    if (draw_test) {
        if (!features.features.vertexPipelineStoresAndAtomics || !features.features.multiDrawIndirect || !features11.shaderDrawParameters) return 1;
        enabled.vertexPipelineStoresAndAtomics = VK_TRUE; enabled.multiDrawIndirect = VK_TRUE;
        dci.pEnabledFeatures = &enabled;
    }
    VkDevice device; CHECK(vkCreateDevice(physical, &dci, NULL, &device));
    const char *color_vertex = getenv("LIMEN_SHADER_COLOR_VERTEX");
    const char *color_fragment = getenv("LIMEN_SHADER_COLOR_FRAGMENT");
    if (color_vertex && color_fragment) color_control(physical, device, family, color_vertex, color_fragment);
    VkPipelineLayoutCreateInfo lci = { .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO };
    VkPipelineLayout layout; CHECK(vkCreatePipelineLayout(device, &lci, NULL, &layout));
    VkSubpassDescription subpass = { .pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS };
    VkRenderPassCreateInfo rpci = { .sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO, .subpassCount = 1, .pSubpasses = &subpass };
    VkRenderPass pass; CHECK(vkCreateRenderPass(device, &rpci, NULL, &pass));
    VkShaderModule control = module(device, argv[1]), bad = module(device, argv[2]), compute = module(device, argv[3]);
    CHECK(graphics(device, layout, pass, control));
    const char *gate = getenv("LIMEN_SHADER_PROBE_GATE");
    if (gate) {
        puts("SHADER_PROBE_GATE_READY"); fflush(stdout);
        FILE *ready;
        while (!(ready = fopen(gate, "r"))) {
            struct timespec pause = { .tv_nsec = 10000000 }; nanosleep(&pause, NULL);
        }
        fclose(ready);
    }
    VkResult result = graphics(device, layout, pass, bad);
    printf("SHADER_PROBE_VERTEX_SUBGROUP:result=%d\n", result);
    int expected_error = atoi(argv[6]);
    if (expected_error == 1) expected_error = VK_ERROR_FEATURE_NOT_PRESENT;
    if (result != expected_error) return 1;
    CHECK(graphics(device, layout, pass, control));
    image_control(physical, device, family);
    if (draw_test) draw_index_control(physical, device, family, draw_test);
    pthread_t workers[64]; struct thread_work work[64];
    struct work_barrier barrier = { PTHREAD_MUTEX_INITIALIZER, PTHREAD_COND_INITIALIZER, 0, threads };
    for (unsigned i = 0; i < threads; i++) { work[i] = (struct thread_work){ device, layout, compute, i, pipelines, family, &barrier }; if (pthread_create(&workers[i], NULL, compile, &work[i])) return 1; }
    for (unsigned i = 0; i < threads; i++) if (pthread_join(workers[i], NULL)) return 1;
    pthread_mutex_destroy(&barrier.mutex); pthread_cond_destroy(&barrier.cond);
    CHECK(vkDeviceWaitIdle(device));
    vkDestroyShaderModule(device, control, NULL); vkDestroyShaderModule(device, bad, NULL); vkDestroyShaderModule(device, compute, NULL);
    vkDestroyRenderPass(device, pass, NULL); vkDestroyPipelineLayout(device, layout, NULL); vkDestroyDevice(device, NULL); vkDestroyInstance(instance, NULL);
    printf("SHADER_PROBE_OK:threads=%u pipelines=%u\n", threads, threads * pipelines); return 0;
}
