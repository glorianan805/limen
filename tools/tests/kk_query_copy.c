/*
 * GPU cost of query-result copies recorded the way Venus's query feedback records them.
 *
 * Each frame is one vkQueueSubmit of PASSES passes. A pass is a command buffer that resets
 * a query, draws DRAWS small triangles inside it and ends it. With --copy separate, each
 * pass is followed by a command buffer of its own holding only Venus's feedback sequence:
 * a transfer barrier, vkCmdCopyQueryPoolResults (64-bit, with availability, wait) into a
 * host-visible buffer, and a transfer-to-host barrier. --copy inline records the same
 * sequence at the end of the pass's command buffer; --copy none records no copy. A
 * -nobarrier suffix drops the two barriers, a -nocopy suffix drops the copy itself.
 * Two frames are in flight. The GPU time comes from the process's own AGX accounting
 * (ioreg accumulatedGPUTime), so time spent in any command buffer counts.
 *
 * Usage: kk_query_copy SPIRV_DIR [--type stats|occlusion|none] [--copy separate|inline|none[-nobarrier][-nocopy]]
 *                      [--passes N] [--draws N] [--frames N] [--check]
 * SPIRV_DIR holds query.vert.spv and query.frag.spv (kk_query_order.vert/.frag).
 * --host-dst makes the copies' destination host memory imported with
 * VK_EXT_external_memory_host from an mmap of a shared-memory file, the way Limen's Venus
 * renderer backs mappable guest memory, instead of driver-allocated memory.
 * --sparse enables sparseBinding and --bda bufferDeviceAddress on the device, as DXVK does.
 * --check verifies every copied result after the run (availability set, counts exact).
 * --consume indirect|event|wrong|none checks that a copy's destination is visible to a later vertex-side
 * reader: a feedback-style command buffer copies the IA-vertex count of a 40-triangle pass
 * into the vertexCount of an indirect draw, and the next command buffer, after a transfer to
 * draw-indirect barrier, draws indirectly inside a precise occlusion query. A stale
 * vertexCount (zeroed before every frame) shows as zero samples. "wrong" uses a transfer to
 * fragment barrier, which Vulkan does not require to order the indirect read, to show
 * whether the race is observable at all. "event" orders the read with vkCmdSetEvent after
 * the copy and vkCmdWaitEvents (transfer to draw-indirect) instead of a barrier; "none" has
 * no barrier at all (also invalid, for sensitivity only). Needs pipelineStatisticsQuery.
 * Prints one JSON line.
 */
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <unistd.h>
#include <vulkan/vulkan.h>

#define CHECK(x)                                                                                             \
    do {                                                                                                     \
        VkResult check_result = (x);                                                                         \
        if (check_result != VK_SUCCESS) {                                                                    \
            fprintf(stderr, "%s failed at line %d: %d\n", #x, __LINE__, check_result);                       \
            exit(2);                                                                                         \
        }                                                                                                    \
    } while (0)
#define W 64
#define H 64
#define MAX_PASSES 64
#define SLOTS 2
#define STAT_BITS 0x7ffu
#define STAT_COUNT 11

static VkPhysicalDevice phys;
static VkDevice dev;

static uint32_t memory_type(uint32_t bits, VkMemoryPropertyFlags want) {
    VkPhysicalDeviceMemoryProperties props;
    vkGetPhysicalDeviceMemoryProperties(phys, &props);
    for (uint32_t i = 0; i < props.memoryTypeCount; i++)
        if ((bits & (1u << i)) && (props.memoryTypes[i].propertyFlags & want) == want)
            return i;
    fprintf(stderr, "no memory type\n");
    exit(2);
}

static VkShaderModule load(const char *dir, const char *name) {
    char path[1024];
    snprintf(path, sizeof(path), "%s/%s", dir, name);
    FILE *f = fopen(path, "rb");
    if (!f) {
        fprintf(stderr, "cannot open %s\n", path);
        exit(2);
    }
    fseek(f, 0, SEEK_END);
    long size = ftell(f);
    fseek(f, 0, SEEK_SET);
    uint32_t *code = malloc(size);
    if (fread(code, 1, size, f) != (size_t)size)
        exit(2);
    fclose(f);
    VkShaderModule module;
    CHECK(vkCreateShaderModule(
        dev, &(VkShaderModuleCreateInfo){.sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO, .codeSize = size, .pCode = code},
        NULL, &module));
    free(code);
    return module;
}

/* Nanoseconds of GPU time the AGX driver has accounted to this process. */
static uint64_t gpu_time_ns(void) {
    char cmd[128];
    snprintf(cmd, sizeof(cmd), "ioreg -r -c AGXDeviceUserClient -l");
    FILE *p = popen(cmd, "r");
    if (!p)
        return 0;
    char line[4096], want[64];
    snprintf(want, sizeof(want), "\"pid %d,", (int)getpid());
    bool mine = false;
    uint64_t total = 0, entry = 0;
    while (fgets(line, sizeof(line), p)) {
        if (strstr(line, "+-o ")) {
            total += mine ? entry : 0;
            mine = false;
            entry = 0;
        }
        if (strstr(line, "\"IOUserClientCreator\""))
            mine = strstr(line, want) != NULL;
        const char *at = line;
        while ((at = strstr(at, "\"accumulatedGPUTime\"="))) {
            at += strlen("\"accumulatedGPUTime\"=");
            entry += strtoull(at, NULL, 10);
        }
    }
    total += mine ? entry : 0;
    pclose(p);
    return total;
}

static VkBuffer host_buffer(VkDeviceSize size, VkBufferUsageFlags usage, VkDeviceMemory *mem, void **map) {
    VkBuffer buffer;
    VkMemoryRequirements req;
    CHECK(vkCreateBuffer(dev, &(VkBufferCreateInfo){.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .size = size, .usage = usage},
                         NULL, &buffer));
    vkGetBufferMemoryRequirements(dev, buffer, &req);
    CHECK(vkAllocateMemory(
        dev,
        &(VkMemoryAllocateInfo){.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                                .allocationSize = req.size,
                                .memoryTypeIndex = memory_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT |
                                                                                       VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)},
        NULL, mem));
    CHECK(vkBindBufferMemory(dev, buffer, *mem, 0));
    CHECK(vkMapMemory(dev, *mem, 0, VK_WHOLE_SIZE, 0, map));
    return buffer;
}

static void begin_pass(VkCommandBuffer cmd, VkRenderPass pass, VkFramebuffer fb, VkPipeline pipeline) {
    VkClearValue clear = {0};
    vkCmdBeginRenderPass(cmd,
                         &(VkRenderPassBeginInfo){.sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
                                                  .renderPass = pass,
                                                  .framebuffer = fb,
                                                  .renderArea = {{0, 0}, {W, H}},
                                                  .clearValueCount = 1,
                                                  .pClearValues = &clear},
                         VK_SUBPASS_CONTENTS_INLINE);
    vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline);
    vkCmdSetViewport(cmd, 0, 1, &(VkViewport){0, 0, W, H, 0, 1});
    vkCmdSetScissor(cmd, 0, 1, &(VkRect2D){{0, 0}, {8, 8}});
}

static int consume_test(VkQueue queue, VkCommandPool pool, VkRenderPass pass, VkFramebuffer fb, VkPipeline pipeline,
                        const char *driver, const char *mode, uint32_t draws, uint32_t frames) {
    const bool wrong = !strcmp(mode, "wrong"), use_event = !strcmp(mode, "event"), no_barrier = !strcmp(mode, "none");
    VkEvent event;
    CHECK(vkCreateEvent(dev, &(VkEventCreateInfo){.sType = VK_STRUCTURE_TYPE_EVENT_CREATE_INFO}, NULL, &event));
    VkQueryPool stats, occlusion;
    CHECK(vkCreateQueryPool(dev,
                            &(VkQueryPoolCreateInfo){.sType = VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO,
                                                     .queryType = VK_QUERY_TYPE_PIPELINE_STATISTICS,
                                                     .queryCount = 1,
                                                     .pipelineStatistics =
                                                         VK_QUERY_PIPELINE_STATISTIC_INPUT_ASSEMBLY_VERTICES_BIT},
                            NULL, &stats));
    CHECK(vkCreateQueryPool(dev,
                            &(VkQueryPoolCreateInfo){.sType = VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO,
                                                     .queryType = VK_QUERY_TYPE_OCCLUSION,
                                                     .queryCount = 1},
                            NULL, &occlusion));
    VkDeviceMemory indirect_mem, result_mem;
    uint32_t *indirect_map;
    uint64_t *result_map;
    VkBuffer indirect = host_buffer(16, VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT, &indirect_mem,
                                    (void **)&indirect_map);
    VkBuffer result = host_buffer(16, VK_BUFFER_USAGE_TRANSFER_DST_BIT, &result_mem, (void **)&result_map);
    VkCommandBuffer cmds[3];
    CHECK(vkAllocateCommandBuffers(dev,
                                   &(VkCommandBufferAllocateInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
                                                                  .commandPool = pool,
                                                                  .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
                                                                  .commandBufferCount = 3},
                                   cmds));
    const VkCommandBufferBeginInfo begin = {.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    CHECK(vkBeginCommandBuffer(cmds[0], &begin));
    vkCmdFillBuffer(cmds[0], indirect, 0, 4, 0);
    vkCmdResetQueryPool(cmds[0], stats, 0, 1);
    vkCmdResetQueryPool(cmds[0], occlusion, 0, 1);
    begin_pass(cmds[0], pass, fb, pipeline);
    vkCmdBeginQuery(cmds[0], stats, 0, 0);
    for (uint32_t d = 0; d < draws; d++)
        vkCmdDraw(cmds[0], 3, 1, 0, 0);
    vkCmdEndQuery(cmds[0], stats, 0);
    vkCmdEndRenderPass(cmds[0]);
    CHECK(vkEndCommandBuffer(cmds[0]));
    CHECK(vkBeginCommandBuffer(cmds[1], &begin));
    vkCmdPipelineBarrier(cmds[1], VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 1,
                         &(VkMemoryBarrier){.sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
                                            .srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
                                            .dstAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT},
                         0, NULL, 0, NULL);
    vkCmdCopyQueryPoolResults(cmds[1], stats, 0, 1, indirect, 0, 4, VK_QUERY_RESULT_WAIT_BIT);
    if (use_event)
        vkCmdSetEvent(cmds[1], event, VK_PIPELINE_STAGE_TRANSFER_BIT);
    CHECK(vkEndCommandBuffer(cmds[1]));
    CHECK(vkBeginCommandBuffer(cmds[2], &begin));
    if (use_event)
        vkCmdWaitEvents(cmds[2], 1, &event, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_DRAW_INDIRECT_BIT, 1,
                        &(VkMemoryBarrier){.sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
                                           .srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
                                           .dstAccessMask = VK_ACCESS_INDIRECT_COMMAND_READ_BIT},
                        0, NULL, 0, NULL);
    else if (!no_barrier)
        vkCmdPipelineBarrier(cmds[2], VK_PIPELINE_STAGE_TRANSFER_BIT,
                         wrong ? VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT : VK_PIPELINE_STAGE_DRAW_INDIRECT_BIT, 0, 1,
                         &(VkMemoryBarrier){.sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
                                            .srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
                                            .dstAccessMask = wrong ? VK_ACCESS_SHADER_READ_BIT
                                                                   : VK_ACCESS_INDIRECT_COMMAND_READ_BIT},
                         0, NULL, 0, NULL);
    begin_pass(cmds[2], pass, fb, pipeline);
    vkCmdBeginQuery(cmds[2], occlusion, 0, VK_QUERY_CONTROL_PRECISE_BIT);
    vkCmdDrawIndirect(cmds[2], indirect, 0, 1, 16);
    vkCmdEndQuery(cmds[2], occlusion, 0);
    vkCmdEndRenderPass(cmds[2]);
    if (use_event)
        vkCmdResetEvent(cmds[2], event, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT);
    vkCmdCopyQueryPoolResults(cmds[2], occlusion, 0, 1, result, 0, 16,
                              VK_QUERY_RESULT_64_BIT | VK_QUERY_RESULT_WITH_AVAILABILITY_BIT | VK_QUERY_RESULT_WAIT_BIT);
    vkCmdPipelineBarrier(cmds[2], VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 1,
                         &(VkMemoryBarrier){.sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
                                            .srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
                                            .dstAccessMask = VK_ACCESS_HOST_READ_BIT},
                         0, NULL, 0, NULL);
    CHECK(vkEndCommandBuffer(cmds[2]));
    VkFence fence;
    CHECK(vkCreateFence(dev, &(VkFenceCreateInfo){.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO}, NULL, &fence));
    indirect_map[1] = 1;
    indirect_map[2] = indirect_map[3] = 0;
    uint32_t stale = 0, other = 0;
    uint64_t expected = 0;
    for (uint32_t f = 0; f < frames; f++) {
        result_map[0] = result_map[1] = 0;
        CHECK(vkQueueSubmit(
            queue, 1, &(VkSubmitInfo){.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 3, .pCommandBuffers = cmds},
            fence));
        CHECK(vkWaitForFences(dev, 1, &fence, VK_TRUE, 10000000000ull));
        CHECK(vkResetFences(dev, 1, &fence));
        if (!result_map[1] || indirect_map[0] != 3 * draws)
            other++;
        else if (!result_map[0])
            stale++;
        else if (!expected)
            expected = result_map[0];
        else if (result_map[0] != expected)
            other++;
    }
    printf("{\"driver\":\"%s\",\"consume\":\"%s\",\"frames\":%u,\"stale_reads\":%u,\"other_failures\":%u,"
           "\"samples\":%llu}\n",
           driver, mode, frames, stale, other, (unsigned long long)expected);
    return wrong || no_barrier ? 0 : (stale || other);
}

static double now_s(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec * 1e-9;
}

int main(int argc, char **argv) {
    if (argc < 2) {
        fprintf(stderr, "usage: %s SPIRV_DIR [options]\n", argv[0]);
        return 2;
    }
    const char *type = "stats", *copy = "separate";
    uint32_t passes = 3, draws = 40, frames = 3000;
    bool check = false, host_dst = false, sparse = false, bda = false;
    const char *consume = NULL;
    for (int i = 2; i < argc; i++) {
        if (!strcmp(argv[i], "--type") && i + 1 < argc)
            type = argv[++i];
        else if (!strcmp(argv[i], "--copy") && i + 1 < argc)
            copy = argv[++i];
        else if (!strcmp(argv[i], "--passes") && i + 1 < argc)
            passes = atoi(argv[++i]);
        else if (!strcmp(argv[i], "--draws") && i + 1 < argc)
            draws = atoi(argv[++i]);
        else if (!strcmp(argv[i], "--frames") && i + 1 < argc)
            frames = atoi(argv[++i]);
        else if (!strcmp(argv[i], "--check"))
            check = true;
        else if (!strcmp(argv[i], "--host-dst"))
            host_dst = true;
        else if (!strcmp(argv[i], "--sparse"))
            sparse = true;
        else if (!strcmp(argv[i], "--bda"))
            bda = true;
        else if (!strcmp(argv[i], "--consume") && i + 1 < argc)
            consume = argv[++i];
        else {
            fprintf(stderr, "unknown option %s\n", argv[i]);
            return 2;
        }
    }
    if (!passes || passes > MAX_PASSES)
        return 2;
    if (consume)
        type = "stats";
    const bool stats = !strcmp(type, "stats"), occlusion = !strcmp(type, "occlusion"), queried = stats || occlusion;
    const bool separate = queried && !strncmp(copy, "separate", 8), inline_copy = queried && !strncmp(copy, "inline", 6);
    const bool barriers = !strstr(copy, "-nobarrier"), do_copy = !strstr(copy, "-nocopy");

    VkInstance instance;
    const char *iext[] = {"VK_KHR_portability_enumeration"};
    CHECK(vkCreateInstance(&(VkInstanceCreateInfo){.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
                                                   .flags = VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,
                                                   .pApplicationInfo =
                                                       &(VkApplicationInfo){.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
                                                                            .apiVersion = VK_API_VERSION_1_2},
                                                   .enabledExtensionCount = 1,
                                                   .ppEnabledExtensionNames = iext},
                           NULL, &instance));
    uint32_t n = 1;
    vkEnumeratePhysicalDevices(instance, &n, &phys);
    VkPhysicalDeviceDriverProperties drv = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
    VkPhysicalDeviceProperties2 props = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext = &drv};
    vkGetPhysicalDeviceProperties2(phys, &props);
    VkPhysicalDeviceFeatures have;
    vkGetPhysicalDeviceFeatures(phys, &have);
    if (stats && !have.pipelineStatisticsQuery) {
        printf("{\"driver\":\"%s\",\"type\":\"stats\",\"skipped\":\"no pipelineStatisticsQuery\"}\n", drv.driverName);
        return 0;
    }
    uint32_t ext_count = 0;
    vkEnumerateDeviceExtensionProperties(phys, NULL, &ext_count, NULL);
    VkExtensionProperties *exts = calloc(ext_count, sizeof(*exts));
    vkEnumerateDeviceExtensionProperties(phys, NULL, &ext_count, exts);
    const char *dext[3];
    uint32_t dext_count = 0;
    bool have_host_memory = false;
    for (uint32_t i = 0; i < ext_count; i++) {
        if (!strcmp(exts[i].extensionName, "VK_KHR_portability_subset"))
            dext[dext_count++] = "VK_KHR_portability_subset";
        if (!strcmp(exts[i].extensionName, "VK_EXT_external_memory_host"))
            have_host_memory = true;
    }
    if (host_dst && !have_host_memory) {
        printf("{\"driver\":\"%s\",\"skipped\":\"no VK_EXT_external_memory_host\"}\n", drv.driverName);
        return 0;
    }
    if (host_dst) {
        dext[dext_count++] = "VK_KHR_external_memory";
        dext[dext_count++] = "VK_EXT_external_memory_host";
    }
    if (sparse && !have.sparseBinding) {
        printf("{\"driver\":\"%s\",\"skipped\":\"no sparseBinding\"}\n", drv.driverName);
        return 0;
    }
    float priority = 1;
    CHECK(vkCreateDevice(phys,
                         &(VkDeviceCreateInfo){.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
                                               .pNext = &(VkPhysicalDeviceVulkan12Features){
                                                   .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,
                                                   .bufferDeviceAddress = bda},
                                               .queueCreateInfoCount = 1,
                                               .pQueueCreateInfos =
                                                   &(VkDeviceQueueCreateInfo){.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
                                                                              .queueCount = 1,
                                                                              .pQueuePriorities = &priority},
                                               .enabledExtensionCount = dext_count,
                                               .ppEnabledExtensionNames = dext,
                                               .pEnabledFeatures =
                                                   &(VkPhysicalDeviceFeatures){.sparseBinding = sparse,
                                                                               .pipelineStatisticsQuery = stats,
                                                                               .occlusionQueryPrecise = have.occlusionQueryPrecise}},
                         NULL, &dev));
    VkQueue queue;
    vkGetDeviceQueue(dev, 0, 0, &queue);
    VkCommandPool pool;
    CHECK(vkCreateCommandPool(dev, &(VkCommandPoolCreateInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO}, NULL, &pool));

    VkImage image;
    VkImageView view;
    VkMemoryRequirements req;
    VkDeviceMemory mem;
    CHECK(vkCreateImage(dev,
                        &(VkImageCreateInfo){.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                                             .imageType = VK_IMAGE_TYPE_2D,
                                             .format = VK_FORMAT_R8G8B8A8_UNORM,
                                             .extent = {W, H, 1},
                                             .mipLevels = 1,
                                             .arrayLayers = 1,
                                             .samples = 1,
                                             .usage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT},
                        NULL, &image));
    vkGetImageMemoryRequirements(dev, image, &req);
    CHECK(vkAllocateMemory(dev,
                           &(VkMemoryAllocateInfo){.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                                                   .allocationSize = req.size,
                                                   .memoryTypeIndex = memory_type(req.memoryTypeBits, 0)},
                           NULL, &mem));
    CHECK(vkBindImageMemory(dev, image, mem, 0));
    CHECK(vkCreateImageView(dev,
                            &(VkImageViewCreateInfo){.sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
                                                     .image = image,
                                                     .viewType = VK_IMAGE_VIEW_TYPE_2D,
                                                     .format = VK_FORMAT_R8G8B8A8_UNORM,
                                                     .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}},
                            NULL, &view));
    VkRenderPass pass;
    CHECK(vkCreateRenderPass(
        dev,
        &(VkRenderPassCreateInfo){
            .sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
            .attachmentCount = 1,
            .pAttachments = &(VkAttachmentDescription){.format = VK_FORMAT_R8G8B8A8_UNORM,
                                                       .samples = 1,
                                                       .loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR,
                                                       .storeOp = VK_ATTACHMENT_STORE_OP_STORE,
                                                       .initialLayout = VK_IMAGE_LAYOUT_UNDEFINED,
                                                       .finalLayout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL},
            .subpassCount = 1,
            .pSubpasses = &(VkSubpassDescription){.pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS,
                                                  .colorAttachmentCount = 1,
                                                  .pColorAttachments =
                                                      &(VkAttachmentReference){0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL}}},
        NULL, &pass));
    VkFramebuffer fb;
    CHECK(vkCreateFramebuffer(dev,
                              &(VkFramebufferCreateInfo){.sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
                                                         .renderPass = pass,
                                                         .attachmentCount = 1,
                                                         .pAttachments = &view,
                                                         .width = W,
                                                         .height = H,
                                                         .layers = 1},
                              NULL, &fb));
    VkPipelineLayout layout;
    CHECK(vkCreatePipelineLayout(dev, &(VkPipelineLayoutCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO}, NULL,
                                 &layout));
    VkPipelineShaderStageCreateInfo stages[2] = {
        {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
         .stage = VK_SHADER_STAGE_VERTEX_BIT,
         .module = load(argv[1], "query.vert.spv"),
         .pName = "main"},
        {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
         .stage = VK_SHADER_STAGE_FRAGMENT_BIT,
         .module = load(argv[1], "query.frag.spv"),
         .pName = "main"}};
    VkDynamicState dynamic[] = {VK_DYNAMIC_STATE_VIEWPORT, VK_DYNAMIC_STATE_SCISSOR};
    VkPipeline pipeline;
    CHECK(vkCreateGraphicsPipelines(
        dev, VK_NULL_HANDLE, 1,
        &(VkGraphicsPipelineCreateInfo){
            .sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
            .stageCount = 2,
            .pStages = stages,
            .pVertexInputState =
                &(VkPipelineVertexInputStateCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO},
            .pInputAssemblyState =
                &(VkPipelineInputAssemblyStateCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
                                                          .topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST},
            .pViewportState = &(VkPipelineViewportStateCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
                                                                   .viewportCount = 1,
                                                                   .scissorCount = 1},
            .pRasterizationState =
                &(VkPipelineRasterizationStateCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
                                                          .polygonMode = VK_POLYGON_MODE_FILL,
                                                          .cullMode = VK_CULL_MODE_NONE,
                                                          .lineWidth = 1},
            .pMultisampleState =
                &(VkPipelineMultisampleStateCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
                                                        .rasterizationSamples = VK_SAMPLE_COUNT_1_BIT},
            .pColorBlendState =
                &(VkPipelineColorBlendStateCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
                                                       .attachmentCount = 1,
                                                       .pAttachments =
                                                           &(VkPipelineColorBlendAttachmentState){.colorWriteMask = 0xf}},
            .pDynamicState = &(VkPipelineDynamicStateCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO,
                                                                 .dynamicStateCount = 2,
                                                                 .pDynamicStates = dynamic},
            .layout = layout,
            .renderPass = pass},
        NULL, &pipeline));
    if (consume)
        return consume_test(queue, pool, pass, fb, pipeline, drv.driverName, consume, draws, frames);

    const uint32_t results = stats ? STAT_COUNT : 1;
    const VkDeviceSize slot_size = (results + 1) * 8;
    VkQueryPool queries = VK_NULL_HANDLE;
    if (queried)
        CHECK(vkCreateQueryPool(dev,
                                &(VkQueryPoolCreateInfo){.sType = VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO,
                                                         .queryType = stats ? VK_QUERY_TYPE_PIPELINE_STATISTICS
                                                                            : VK_QUERY_TYPE_OCCLUSION,
                                                         .queryCount = SLOTS * passes,
                                                         .pipelineStatistics = stats ? STAT_BITS : 0},
                                NULL, &queries));
    VkBuffer feedback;
    VkDeviceMemory feedback_mem;
    uint64_t *map;
    if (host_dst) {
        VkPhysicalDeviceExternalMemoryHostPropertiesEXT host_props = {
            .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_MEMORY_HOST_PROPERTIES_EXT};
        vkGetPhysicalDeviceProperties2(phys, &(VkPhysicalDeviceProperties2){.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
                                                                            .pNext = &host_props});
        const VkDeviceSize align = host_props.minImportedHostPointerAlignment;
        const VkDeviceSize size = (slot_size * SLOTS * passes + align - 1) / align * align;
        char name[64];
        snprintf(name, sizeof(name), "/kkqc-%d", (int)getpid());
        int fd = shm_open(name, O_RDWR | O_CREAT | O_EXCL, 0600);
        shm_unlink(name);
        if (fd < 0 || ftruncate(fd, size))
            return 2;
        map = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        if (map == MAP_FAILED)
            return 2;
        const VkExternalMemoryHandleTypeFlagBits handle = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;
        CHECK(vkCreateBuffer(dev,
                             &(VkBufferCreateInfo){.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
                                                   .pNext = &(VkExternalMemoryBufferCreateInfo){
                                                       .sType = VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_BUFFER_CREATE_INFO,
                                                       .handleTypes = handle},
                                                   .size = size,
                                                   .usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT},
                             NULL, &feedback));
        vkGetBufferMemoryRequirements(dev, feedback, &req);
        PFN_vkGetMemoryHostPointerPropertiesEXT get_props =
            (PFN_vkGetMemoryHostPointerPropertiesEXT)vkGetDeviceProcAddr(dev, "vkGetMemoryHostPointerPropertiesEXT");
        VkMemoryHostPointerPropertiesEXT pointer_props = {.sType = VK_STRUCTURE_TYPE_MEMORY_HOST_POINTER_PROPERTIES_EXT};
        CHECK(get_props(dev, handle, map, &pointer_props));
        CHECK(vkAllocateMemory(
            dev,
            &(VkMemoryAllocateInfo){.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                                    .pNext = &(VkImportMemoryHostPointerInfoEXT){
                                        .sType = VK_STRUCTURE_TYPE_IMPORT_MEMORY_HOST_POINTER_INFO_EXT,
                                        .handleType = handle,
                                        .pHostPointer = map},
                                    .allocationSize = size,
                                    .memoryTypeIndex = memory_type(req.memoryTypeBits & pointer_props.memoryTypeBits,
                                                                   VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT)},
            NULL, &feedback_mem));
        CHECK(vkBindBufferMemory(dev, feedback, feedback_mem, 0));
    } else {
        CHECK(vkCreateBuffer(dev,
                             &(VkBufferCreateInfo){.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
                                                   .size = slot_size * SLOTS * passes,
                                                   .usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT},
                             NULL, &feedback));
        vkGetBufferMemoryRequirements(dev, feedback, &req);
        CHECK(vkAllocateMemory(
            dev,
            &(VkMemoryAllocateInfo){.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                                    .allocationSize = req.size,
                                    .memoryTypeIndex = memory_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT |
                                                                                           VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)},
            NULL, &feedback_mem));
        CHECK(vkBindBufferMemory(dev, feedback, feedback_mem, 0));
        CHECK(vkMapMemory(dev, feedback_mem, 0, VK_WHOLE_SIZE, 0, (void **)&map));
    }

    uint32_t per_slot = passes * (separate ? 2 : 1);
    VkCommandBuffer cmds[SLOTS][2 * MAX_PASSES];
    VkFence fences[SLOTS];
    for (uint32_t s = 0; s < SLOTS; s++) {
        CHECK(vkAllocateCommandBuffers(dev,
                                       &(VkCommandBufferAllocateInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
                                                                      .commandPool = pool,
                                                                      .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
                                                                      .commandBufferCount = per_slot},
                                       cmds[s]));
        CHECK(vkCreateFence(dev, &(VkFenceCreateInfo){.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO, .flags = VK_FENCE_CREATE_SIGNALED_BIT},
                            NULL, &fences[s]));
        uint32_t c = 0;
        for (uint32_t p = 0; p < passes; p++) {
            const uint32_t q = s * passes + p;
            VkCommandBuffer cmd = cmds[s][c++];
            CHECK(vkBeginCommandBuffer(cmd, &(VkCommandBufferBeginInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO}));
            if (queried)
                vkCmdResetQueryPool(cmd, queries, q, 1);
            VkClearValue clear = {0};
            vkCmdBeginRenderPass(cmd,
                                 &(VkRenderPassBeginInfo){.sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
                                                          .renderPass = pass,
                                                          .framebuffer = fb,
                                                          .renderArea = {{0, 0}, {W, H}},
                                                          .clearValueCount = 1,
                                                          .pClearValues = &clear},
                                 VK_SUBPASS_CONTENTS_INLINE);
            vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline);
            vkCmdSetViewport(cmd, 0, 1, &(VkViewport){0, 0, W, H, 0, 1});
            vkCmdSetScissor(cmd, 0, 1, &(VkRect2D){{0, 0}, {8, 8}});
            if (queried)
                vkCmdBeginQuery(cmd, queries, q, 0);
            for (uint32_t d = 0; d < draws; d++)
                vkCmdDraw(cmd, 3, 1, 0, 0);
            if (queried)
                vkCmdEndQuery(cmd, queries, q);
            vkCmdEndRenderPass(cmd);
            if (separate) {
                CHECK(vkEndCommandBuffer(cmd));
                cmd = cmds[s][c++];
                CHECK(vkBeginCommandBuffer(cmd, &(VkCommandBufferBeginInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO}));
            }
            if (separate || inline_copy) {
                VkBufferMemoryBarrier before = {.sType = VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER,
                                                .srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
                                                .dstAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
                                                .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                                                .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                                                .buffer = feedback,
                                                .offset = slot_size * q,
                                                .size = slot_size};
                if (barriers)
                    vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, NULL, 1,
                                         &before, 0, NULL);
                if (do_copy)
                    vkCmdCopyQueryPoolResults(cmd, queries, q, 1, feedback, slot_size * q, slot_size,
                                          VK_QUERY_RESULT_WITH_AVAILABILITY_BIT | VK_QUERY_RESULT_64_BIT |
                                              VK_QUERY_RESULT_WAIT_BIT);
                VkBufferMemoryBarrier after = before;
                after.dstAccessMask = VK_ACCESS_HOST_READ_BIT | VK_ACCESS_HOST_WRITE_BIT;
                if (barriers)
                    vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 0, NULL, 1, &after,
                                         0, NULL);
            }
            CHECK(vkEndCommandBuffer(cmd));
        }
    }

    uint32_t bad = 0;
    double t0 = 0;
    uint64_t g0 = 0;
    const uint32_t warm = frames / 10;
    for (uint32_t f = 0; f < warm + frames; f++) {
        if (f == warm) {
            CHECK(vkQueueWaitIdle(queue));
            t0 = now_s();
            g0 = gpu_time_ns();
        }
        const uint32_t s = f % SLOTS;
        CHECK(vkWaitForFences(dev, 1, &fences[s], VK_TRUE, 10000000000ull));
        if (check && f >= SLOTS && (separate || inline_copy) && do_copy) {
            for (uint32_t p = 0; p < passes; p++) {
                const uint64_t *r = map + (s * passes + p) * (results + 1);
                bool ok = r[results] != 0;
                if (stats) {
                    ok &= r[0] == 3ull * draws && r[1] == draws;
                } else {
                    ok &= r[0] != 0;
                }
                bad += !ok;
            }
            memset(map + s * passes * (results + 1), 0, slot_size * passes);
        }
        CHECK(vkResetFences(dev, 1, &fences[s]));
        CHECK(vkQueueSubmit(
            queue, 1, &(VkSubmitInfo){.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = per_slot, .pCommandBuffers = cmds[s]},
            fences[s]));
    }
    CHECK(vkQueueWaitIdle(queue));
    const double wall = now_s() - t0;
    const uint64_t gpu = gpu_time_ns() - g0;
    printf("{\"driver\":\"%s\",\"type\":\"%s\",\"copy\":\"%s\",\"passes\":%u,\"draws\":%u,\"frames\":%u,"
           "\"gpu_us_per_frame\":%.2f,\"wall_us_per_frame\":%.2f,\"command_buffers_per_frame\":%u,\"bad_results\":%d,"
           "\"host_dst\":%s,\"sparse\":%s,\"bda\":%s}\n",
           drv.driverName, type, queried ? copy : "none", passes, draws, frames, gpu / 1e3 / frames, wall * 1e6 / frames, per_slot,
           check ? (int)bad : -1, host_dst ? "true" : "false", sparse ? "true" : "false", bda ? "true" : "false");
    if (check && bad)
        fprintf(stderr, "%u bad results\n", bad);
    return check && bad ? 1 : 0;
}
