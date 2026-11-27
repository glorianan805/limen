/*
 * Occlusion query ordering fixture for a Vulkan driver.
 *
 * A driver may write a query's result and its availability flag after the render pass
 * that contains the query. This checks that those writes still land where Vulkan says
 * they must: before a later vkCmdCopyQueryPoolResults or vkCmdResetQueryPool in the same
 * command buffer, before the command buffer completes, and across command buffers.
 *
 * Usage: kk_query_order SPIRV_DIR
 * SPIRV_DIR holds query.vert.spv and query.frag.spv (kk_query_order.vert/.frag).
 * Every case draws scissored rectangles, so the expected sample counts are exact when
 * the device has occlusionQueryPrecise and merely non-zero otherwise.
 * Prints one JSON line per case; exit status 1 on any failure.
 */
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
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
#define QUERIES 8

static VkPhysicalDevice phys;
static VkDevice dev;
static VkQueue queue;
static VkCommandPool pool;
static VkRenderPass pass;
static VkFramebuffer fb;
static VkPipeline pipeline;
static VkQueryPool queries;
static VkBuffer copy_buffer;
static uint64_t *copy_map;
static bool precise;
static int failures;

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

static VkCommandBuffer begin(void) {
    VkCommandBuffer cmd;
    CHECK(vkAllocateCommandBuffers(dev,
                                   &(VkCommandBufferAllocateInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
                                                                  .commandPool = pool,
                                                                  .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
                                                                  .commandBufferCount = 1},
                                   &cmd));
    CHECK(vkBeginCommandBuffer(cmd, &(VkCommandBufferBeginInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO}));
    return cmd;
}

static void submit(VkCommandBuffer cmd) {
    VkFence fence;
    CHECK(vkEndCommandBuffer(cmd));
    CHECK(vkCreateFence(dev, &(VkFenceCreateInfo){.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO}, NULL, &fence));
    CHECK(vkQueueSubmit(queue, 1,
                        &(VkSubmitInfo){.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &cmd},
                        fence));
    CHECK(vkWaitForFences(dev, 1, &fence, VK_TRUE, 10000000000ull));
    vkDestroyFence(dev, fence, NULL);
    vkFreeCommandBuffers(dev, pool, 1, &cmd);
}

/* One render pass that draws a w x h rectangle inside each listed query. */
static void query_pass(VkCommandBuffer cmd, uint32_t count, const uint32_t *query, const uint32_t *w, const uint32_t *h) {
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
    for (uint32_t i = 0; i < count; i++) {
        vkCmdSetScissor(cmd, 0, 1, &(VkRect2D){{0, 0}, {w[i], h[i]}});
        vkCmdBeginQuery(cmd, queries, query[i], precise ? VK_QUERY_CONTROL_PRECISE_BIT : 0);
        vkCmdDraw(cmd, 3, 1, 0, 0);
        vkCmdEndQuery(cmd, queries, query[i]);
    }
    vkCmdEndRenderPass(cmd);
}

static bool samples_match(uint64_t seen, uint64_t expected) {
    return precise ? seen == expected : (seen != 0) == (expected != 0);
}

static void report(const char *name, bool ok, const char *detail) {
    printf("{\"case\":\"%s\",\"pass\":%s,\"detail\":\"%s\"}\n", name, ok ? "true" : "false", detail);
    fflush(stdout);
    failures += !ok;
}

/* Reads results with the availability word and without waiting. */
static bool host_results(uint32_t first, uint32_t count, const uint64_t *expected, const bool *available, char *detail,
                         size_t detail_size) {
    uint64_t data[2 * QUERIES];
    VkResult r = vkGetQueryPoolResults(dev, queries, first, count, sizeof(uint64_t) * 2 * count, data, 2 * sizeof(uint64_t),
                                       VK_QUERY_RESULT_64_BIT | VK_QUERY_RESULT_WITH_AVAILABILITY_BIT);
    bool ok = r == VK_SUCCESS || r == VK_NOT_READY;
    size_t used = 0;
    for (uint32_t i = 0; i < count; i++) {
        const bool got = data[2 * i + 1] != 0;
        ok &= got == available[i];
        if (got && available[i])
            ok &= samples_match(data[2 * i], expected[i]);
        used += snprintf(detail + used, used < detail_size ? detail_size - used : 0, "%sq%u=%llu/%s", i ? " " : "", first + i,
                         (unsigned long long)data[2 * i], got ? "ready" : "not-ready");
    }
    return ok;
}

int main(int argc, char **argv) {
    if (argc < 2) {
        fprintf(stderr, "usage: %s SPIRV_DIR\n", argv[0]);
        return 2;
    }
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
    precise = have.occlusionQueryPrecise;
    uint32_t ext_count = 0;
    vkEnumerateDeviceExtensionProperties(phys, NULL, &ext_count, NULL);
    VkExtensionProperties *exts = calloc(ext_count, sizeof(*exts));
    vkEnumerateDeviceExtensionProperties(phys, NULL, &ext_count, exts);
    const char *dext[1];
    uint32_t dext_count = 0;
    for (uint32_t i = 0; i < ext_count; i++)
        if (!strcmp(exts[i].extensionName, "VK_KHR_portability_subset"))
            dext[dext_count++] = "VK_KHR_portability_subset";
    float priority = 1;
    CHECK(vkCreateDevice(phys,
                         &(VkDeviceCreateInfo){.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
                                               .queueCreateInfoCount = 1,
                                               .pQueueCreateInfos =
                                                   &(VkDeviceQueueCreateInfo){.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
                                                                              .queueCount = 1,
                                                                              .pQueuePriorities = &priority},
                                               .enabledExtensionCount = dext_count,
                                               .ppEnabledExtensionNames = dext,
                                               .pEnabledFeatures = &(VkPhysicalDeviceFeatures){.occlusionQueryPrecise = precise}},
                         NULL, &dev));
    vkGetDeviceQueue(dev, 0, 0, &queue);
    CHECK(vkCreateCommandPool(dev,
                              &(VkCommandPoolCreateInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
                                                         .flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT},
                              NULL, &pool));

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
                                                        .rasterizationSamples = 1},
            .pColorBlendState =
                &(VkPipelineColorBlendStateCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
                                                       .attachmentCount = 1,
                                                       .pAttachments = &(VkPipelineColorBlendAttachmentState){.colorWriteMask = 0xf}},
            .pDynamicState = &(VkPipelineDynamicStateCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO,
                                                                 .dynamicStateCount = 2,
                                                                 .pDynamicStates = dynamic},
            .layout = layout,
            .renderPass = pass},
        NULL, &pipeline));
    CHECK(vkCreateQueryPool(dev,
                            &(VkQueryPoolCreateInfo){.sType = VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO,
                                                     .queryType = VK_QUERY_TYPE_OCCLUSION,
                                                     .queryCount = QUERIES},
                            NULL, &queries));
    CHECK(vkCreateBuffer(dev,
                         &(VkBufferCreateInfo){.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
                                               .size = 2 * QUERIES * sizeof(uint64_t),
                                               .usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT},
                         NULL, &copy_buffer));
    vkGetBufferMemoryRequirements(dev, copy_buffer, &req);
    CHECK(vkAllocateMemory(dev,
                           &(VkMemoryAllocateInfo){.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                                                   .allocationSize = req.size,
                                                   .memoryTypeIndex = memory_type(req.memoryTypeBits,
                                                                                  VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT |
                                                                                      VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)},
                           NULL, &mem));
    CHECK(vkBindBufferMemory(dev, copy_buffer, mem, 0));
    CHECK(vkMapMemory(dev, mem, 0, VK_WHOLE_SIZE, 0, (void **)&copy_map));

    char detail[512];
    VkCommandBuffer cmd;
    const VkQueryResultFlags copy_flags = VK_QUERY_RESULT_64_BIT | VK_QUERY_RESULT_WITH_AVAILABILITY_BIT;
    fprintf(stderr, "driver %s, occlusionQueryPrecise %d\n", drv.driverName, precise);

    /* 1: several queries in one pass, read on the host after the command buffer completes. */
    cmd = begin();
    vkCmdResetQueryPool(cmd, queries, 0, QUERIES);
    query_pass(cmd, 3, (uint32_t[]){0, 1, 2}, (uint32_t[]){4, 8, 16}, (uint32_t[]){4, 2, 16});
    submit(cmd);
    report("one-pass-host-read",
           host_results(0, 4, (uint64_t[]){16, 16, 256, 0}, (bool[]){true, true, true, false}, detail, sizeof(detail)), detail);

    /* 2: queries in consecutive passes with nothing in between. */
    cmd = begin();
    vkCmdResetQueryPool(cmd, queries, 0, QUERIES);
    for (uint32_t i = 0; i < 6; i++)
        query_pass(cmd, 1, &i, (uint32_t[]){i + 1}, (uint32_t[]){2});
    submit(cmd);
    report("six-passes-host-read",
           host_results(0, 7, (uint64_t[]){2, 4, 6, 8, 10, 12, 0}, (bool[]){true, true, true, true, true, true, false}, detail,
                        sizeof(detail)),
           detail);

    /* 3: a copy of the results recorded right after the passes, in the same command buffer. */
    memset(copy_map, 0xff, 2 * QUERIES * sizeof(uint64_t));
    cmd = begin();
    vkCmdResetQueryPool(cmd, queries, 0, QUERIES);
    query_pass(cmd, 1, (uint32_t[]){0}, (uint32_t[]){8}, (uint32_t[]){8});
    query_pass(cmd, 1, (uint32_t[]){1}, (uint32_t[]){3}, (uint32_t[]){3});
    vkCmdCopyQueryPoolResults(cmd, queries, 0, 3, copy_buffer, 0, 2 * sizeof(uint64_t), copy_flags);
    submit(cmd);
    snprintf(detail, sizeof(detail), "q0=%llu/%llu q1=%llu/%llu q2 availability=%llu", (unsigned long long)copy_map[0],
             (unsigned long long)copy_map[1], (unsigned long long)copy_map[2], (unsigned long long)copy_map[3],
             (unsigned long long)copy_map[5]);
    report("copy-after-passes-same-buffer",
           copy_map[1] == 1 && copy_map[3] == 1 && copy_map[5] == 0 && samples_match(copy_map[0], 64) &&
               samples_match(copy_map[2], 9),
           detail);

    /* 4: a reset recorded after the pass must win over the pass's own availability write. */
    cmd = begin();
    vkCmdResetQueryPool(cmd, queries, 0, QUERIES);
    query_pass(cmd, 2, (uint32_t[]){0, 1}, (uint32_t[]){8, 8}, (uint32_t[]){8, 8});
    vkCmdResetQueryPool(cmd, queries, 0, 1);
    submit(cmd);
    report("reset-after-pass-same-buffer", host_results(0, 2, (uint64_t[]){0, 64}, (bool[]){false, true}, detail, sizeof(detail)),
           detail);

    /* 5: reset, query again in a later pass of the same command buffer: the new result counts. */
    cmd = begin();
    vkCmdResetQueryPool(cmd, queries, 0, QUERIES);
    query_pass(cmd, 1, (uint32_t[]){0}, (uint32_t[]){8}, (uint32_t[]){8});
    vkCmdResetQueryPool(cmd, queries, 0, 1);
    query_pass(cmd, 1, (uint32_t[]){0}, (uint32_t[]){2}, (uint32_t[]){2});
    submit(cmd);
    report("reset-then-requery-same-buffer", host_results(0, 1, (uint64_t[]){4}, (bool[]){true}, detail, sizeof(detail)), detail);

    /* 6: the pass in one command buffer, the copy in the next. */
    memset(copy_map, 0xff, 2 * QUERIES * sizeof(uint64_t));
    cmd = begin();
    vkCmdResetQueryPool(cmd, queries, 0, QUERIES);
    query_pass(cmd, 1, (uint32_t[]){0}, (uint32_t[]){5}, (uint32_t[]){5});
    submit(cmd);
    cmd = begin();
    vkCmdCopyQueryPoolResults(cmd, queries, 0, 1, copy_buffer, 0, 2 * sizeof(uint64_t), copy_flags);
    submit(cmd);
    snprintf(detail, sizeof(detail), "q0=%llu/%llu", (unsigned long long)copy_map[0], (unsigned long long)copy_map[1]);
    report("copy-in-next-buffer", copy_map[1] == 1 && samples_match(copy_map[0], 25), detail);

    /* 7: a pass that ends the command buffer, then a wait on the host. */
    cmd = begin();
    vkCmdResetQueryPool(cmd, queries, 0, QUERIES);
    query_pass(cmd, 1, (uint32_t[]){3}, (uint32_t[]){7}, (uint32_t[]){1});
    submit(cmd);
    uint64_t waited[2] = {0, 0};
    VkResult r = vkGetQueryPoolResults(dev, queries, 3, 1, sizeof(waited), waited, sizeof(waited),
                                       VK_QUERY_RESULT_64_BIT | VK_QUERY_RESULT_WAIT_BIT | VK_QUERY_RESULT_WITH_AVAILABILITY_BIT);
    snprintf(detail, sizeof(detail), "result %d q3=%llu/%llu", r, (unsigned long long)waited[0], (unsigned long long)waited[1]);
    report("pass-ends-buffer-host-wait", r == VK_SUCCESS && waited[1] == 1 && samples_match(waited[0], 7), detail);

    /* 8: many command buffers in a row, each one pass with one query and a copy of the previous
     * command buffer's result: what a game that polls queries a frame late does. */
    bool chain_ok = true;
    uint64_t last = 0;
    for (uint32_t frame = 0; frame < 64; frame++) {
        const uint32_t q = frame & 1, previous = q ^ 1;
        memset(copy_map, 0xff, 2 * sizeof(uint64_t));
        cmd = begin();
        vkCmdResetQueryPool(cmd, queries, q, 1);
        query_pass(cmd, 1, &q, (uint32_t[]){1 + (frame % 9)}, (uint32_t[]){3});
        if (frame)
            vkCmdCopyQueryPoolResults(cmd, queries, previous, 1, copy_buffer, 0, 2 * sizeof(uint64_t), copy_flags);
        submit(cmd);
        if (frame) {
            last = copy_map[0];
            chain_ok &= copy_map[1] == 1 && samples_match(copy_map[0], 3ull * (1 + ((frame - 1) % 9)));
        }
    }
    snprintf(detail, sizeof(detail), "last copied result %llu", (unsigned long long)last);
    report("frame-late-polling", chain_ok, detail);

    /* 9: the pass and the copy in two command buffers of one submission with no wait between,
     * the pass's buffer made long by empty passes after it: what Venus's query feedback does.
     * The copy asks to wait, so it must see the result and its availability. */
    bool split_ok = true;
    for (uint32_t round = 0; round < 32; round++) {
        const uint32_t q = round & 7;
        memset(copy_map, 0xff, 2 * sizeof(uint64_t));
        VkCommandBuffer first = begin();
        vkCmdResetQueryPool(first, queries, q, 1);
        query_pass(first, 1, &q, (uint32_t[]){1 + (round % 9)}, (uint32_t[]){5});
        for (uint32_t i = 0; i < 300; i++)
            query_pass(first, 0, NULL, NULL, NULL);
        CHECK(vkEndCommandBuffer(first));
        VkCommandBuffer second = begin();
        vkCmdCopyQueryPoolResults(second, queries, q, 1, copy_buffer, 0, 2 * sizeof(uint64_t),
                                  copy_flags | VK_QUERY_RESULT_WAIT_BIT);
        CHECK(vkEndCommandBuffer(second));
        VkFence fence;
        CHECK(vkCreateFence(dev, &(VkFenceCreateInfo){.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO}, NULL, &fence));
        VkCommandBuffer both[2] = {first, second};
        CHECK(vkQueueSubmit(queue, 1,
                            &(VkSubmitInfo){.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 2, .pCommandBuffers = both},
                            fence));
        CHECK(vkWaitForFences(dev, 1, &fence, VK_TRUE, 10000000000ull));
        vkDestroyFence(dev, fence, NULL);
        vkFreeCommandBuffers(dev, pool, 2, both);
        last = copy_map[0];
        split_ok &= copy_map[1] == 1 && samples_match(copy_map[0], 5ull * (1 + (round % 9)));
        if (!split_ok)
            break;
    }
    snprintf(detail, sizeof(detail), "last copied result %llu available %llu", (unsigned long long)last,
             (unsigned long long)copy_map[1]);
    report("copy-in-next-buffer-same-submit", split_ok, detail);

    return failures != 0;
}
