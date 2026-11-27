/*
 * Vertex fetch cost and correctness under the device state DXVK uses.
 *
 * DXVK enables robustBufferAccess, robustBufferAccess2 and nullDescriptor and binds
 * vertex buffers with dynamic strides. A driver that pulls vertices in the shader pays
 * for those choices on every attribute. This program draws with four attributes in two
 * bindings (RGB32F; RGBA16F, RG32F and RGBA8 unorm interleaved) and:
 *   check: writes each attribute of 4,096 vertices to a float target and compares it with
 *          the CPU's values. The second binding's range ends inside vertex 4,000, so later
 *          attributes are out of bounds; with robustBufferAccess2 they must read zero.
 *   perf:  draws 8 x 1,048,576 points (or, with --triangles, 8 x 1,048,575 vertices as a
 *          triangle list) per frame whose positions fall outside the clip volume, and reports
 *          the median GPU time per frame from timestamps. Each submission holds 16 frames so
 *          the GPU stays busy and its clock settles; 24 submissions warm it up first.
 * Both run with static and with dynamic strides.
 *
 * Usage: kk_vertex_fetch SPIRV_DIR [--no-robust] [--frames N] [--only static|dynamic]
 *                        [--vs fetch|ubo|shadow] [--triangles] [--probe] [--split N]
 * --split N times the same vertices drawn as N times as many draws, with new push constants
 * before each draw, to show a fixed per-draw GPU cost.
 * --push alternate|same|none: push constants alternating, repeated, or not pushed between split draws.
 * --sets K binds the next of K descriptor sets before each split draw; with --fresh each set is
 * rewritten while the frame is recorded, as DXVK allocates and writes a set for each draw.
 * --indexed draws the perf vertices through a 32-bit index buffer holding 0..N-1.
 * --probe adds two cases: dynamic stride 0 on the second binding (every vertex must read
 * vertex 0), and 8,388,608 vertices fetched from a 4 KiB buffer (reads far past the
 * allocation; reports whether the submission completed).
 * SPIRV_DIR holds fetch.vert.spv, ubo.vert.spv, shadow.vert.spv (kk_vertex_fetch.vert,
 * kk_vertex_fetch_ubo.vert, kk_vertex_fetch_shadow.vert), fetch.frag.spv and fetch4.frag.spv
 * (kk_vertex_fetch.frag, kk_vertex_fetch4.frag). The ubo and shadow variants read a world matrix
 * per vertex and a view-projection matrix from a uniform buffer.
 * One JSON line per result; exit status 1 on any check failure. Assisted-by: LLM.
 */
#include <math.h>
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

#define TARGET 64
#define CHECK_VERTICES (TARGET * TARGET)
#define CHECK_IN_RANGE 4000
#define PERF_VERTICES (1u << 20)
#define PERF_DRAWS 8
#define PERF_REPEAT 16
#define STRIDE0 16
#define STRIDE1 24
#define OFFSET1 8

static VkPhysicalDevice phys;
static VkDevice dev;
static VkQueue queue;
static VkCommandPool pool;
static VkRenderPass pass;
static VkFramebuffer fb;
static VkPipelineLayout layout;
static VkImage target;
static VkDescriptorSet set;
static const char *variant = "fetch";
static bool triangles;
static bool probe;
static uint32_t split = 1;
static const char *push_mode = "alternate";
static uint32_t set_count;
static bool fresh_sets;
static bool indexed;
static VkBuffer index_buffer;
static VkDescriptorSet *sets;
static VkBuffer uniform_buffer;
static PFN_vkCmdBindVertexBuffers2EXT bind2;
static bool robust2;
static int failures;

struct buffer {
    VkBuffer buffer;
    VkDeviceMemory memory;
    void *map;
};

static uint32_t memory_type(uint32_t bits, VkMemoryPropertyFlags want) {
    VkPhysicalDeviceMemoryProperties props;
    vkGetPhysicalDeviceMemoryProperties(phys, &props);
    for (uint32_t i = 0; i < props.memoryTypeCount; i++)
        if ((bits & (1u << i)) && (props.memoryTypes[i].propertyFlags & want) == want)
            return i;
    fprintf(stderr, "no memory type\n");
    exit(2);
}

static struct buffer make_buffer(VkDeviceSize size, VkBufferUsageFlags usage) {
    struct buffer b;
    VkMemoryRequirements req;
    CHECK(vkCreateBuffer(dev, &(VkBufferCreateInfo){.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .size = size, .usage = usage},
                         NULL, &b.buffer));
    vkGetBufferMemoryRequirements(dev, b.buffer, &req);
    CHECK(vkAllocateMemory(
        dev,
        &(VkMemoryAllocateInfo){.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                                .allocationSize = req.size,
                                .memoryTypeIndex = memory_type(req.memoryTypeBits, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT |
                                                                                       VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)},
        NULL, &b.memory));
    CHECK(vkBindBufferMemory(dev, b.buffer, b.memory, 0));
    CHECK(vkMapMemory(dev, b.memory, 0, VK_WHOLE_SIZE, 0, &b.map));
    return b;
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

static uint16_t half_of(float f) {
    if (f == 0.0f)
        return signbit(f) ? 0x8000 : 0;
    uint32_t u;
    memcpy(&u, &f, 4);
    uint32_t sign = (u >> 16) & 0x8000;
    int exponent = (int)((u >> 23) & 0xff) - 127 + 15;
    uint32_t mantissa = (u >> 13) & 0x3ff;
    return (uint16_t)(sign | ((uint32_t)exponent << 10) | mantissa);
}

static void vertex_values(uint32_t i, float pos[3], float nrm[4], float uv[2], uint8_t col[4]) {
    pos[0] = (float)(i % 97) / 8.0f;
    pos[1] = (float)(i % 89) / 16.0f - 2.0f;
    pos[2] = (float)(i % 7) * 0.5f;
    nrm[0] = ((float)(i % 31) - 15.0f) / 8.0f;
    nrm[1] = (float)(i % 13) / 4.0f;
    nrm[2] = -(float)(i % 5) / 2.0f;
    nrm[3] = 1.0f;
    uv[0] = (float)(i % 101) / 32.0f;
    uv[1] = (float)(i % 103) / 64.0f;
    col[0] = (uint8_t)(i * 3);
    col[1] = (uint8_t)(i * 7);
    col[2] = (uint8_t)(i * 11);
    col[3] = (uint8_t)(i * 13);
}

static void fill(struct buffer *b0, struct buffer *b1, uint32_t count) {
    for (uint32_t i = 0; i < count; i++) {
        float pos[3], nrm[4], uv[2];
        uint8_t col[4];
        vertex_values(i, pos, nrm, uv, col);
        uint8_t *p0 = (uint8_t *)b0->map + (size_t)i * STRIDE0;
        memcpy(p0, pos, sizeof(pos));
        uint8_t *p1 = (uint8_t *)b1->map + OFFSET1 + (size_t)i * STRIDE1;
        for (int c = 0; c < 4; c++) {
            uint16_t h = half_of(nrm[c]);
            memcpy(p1 + 2 * c, &h, 2);
        }
        memcpy(p1 + 8, uv, sizeof(uv));
        memcpy(p1 + 16, col, sizeof(col));
    }
}

static VkPipeline make_pipeline(VkShaderModule vs, VkShaderModule fs, bool dynamic, VkPrimitiveTopology topology) {
    VkVertexInputBindingDescription bindings[2] = {{0, STRIDE0, VK_VERTEX_INPUT_RATE_VERTEX},
                                                   {1, STRIDE1, VK_VERTEX_INPUT_RATE_VERTEX}};
    VkVertexInputAttributeDescription attrs[4] = {{0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0},
                                                  {1, 1, VK_FORMAT_R16G16B16A16_SFLOAT, 0},
                                                  {2, 1, VK_FORMAT_R32G32_SFLOAT, 8},
                                                  {3, 1, VK_FORMAT_R8G8B8A8_UNORM, 16}};
    VkPipelineShaderStageCreateInfo stages[2] = {
        {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_VERTEX_BIT, .module = vs, .pName = "main"},
        {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_FRAGMENT_BIT, .module = fs, .pName = "main"}};
    VkDynamicState states[] = {VK_DYNAMIC_STATE_VIEWPORT, VK_DYNAMIC_STATE_SCISSOR, VK_DYNAMIC_STATE_VERTEX_INPUT_BINDING_STRIDE_EXT};
    VkPipeline pipeline;
    CHECK(vkCreateGraphicsPipelines(
        dev, VK_NULL_HANDLE, 1,
        &(VkGraphicsPipelineCreateInfo){
            .sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
            .stageCount = 2,
            .pStages = stages,
            .pVertexInputState = &(VkPipelineVertexInputStateCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,
                                                                         .vertexBindingDescriptionCount = 2,
                                                                         .pVertexBindingDescriptions = bindings,
                                                                         .vertexAttributeDescriptionCount = 4,
                                                                         .pVertexAttributeDescriptions = attrs},
            .pInputAssemblyState = &(VkPipelineInputAssemblyStateCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
                                                                             .topology = topology},
            .pViewportState = &(VkPipelineViewportStateCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
                                                                   .viewportCount = 1,
                                                                   .scissorCount = 1},
            .pRasterizationState = &(VkPipelineRasterizationStateCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
                                                                             .polygonMode = VK_POLYGON_MODE_FILL,
                                                                             .cullMode = VK_CULL_MODE_NONE,
                                                                             .lineWidth = 1},
            .pMultisampleState = &(VkPipelineMultisampleStateCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
                                                                         .rasterizationSamples = 1},
            .pColorBlendState = &(VkPipelineColorBlendStateCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
                                                                       .attachmentCount = 1,
                                                                       .pAttachments = &(VkPipelineColorBlendAttachmentState){.colorWriteMask = 0xf}},
            .pDynamicState = &(VkPipelineDynamicStateCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO,
                                                                 .dynamicStateCount = dynamic ? 3 : 2,
                                                                 .pDynamicStates = states},
            .layout = layout,
            .renderPass = pass},
        NULL, &pipeline));
    return pipeline;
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
    CHECK(vkQueueSubmit(queue, 1, &(VkSubmitInfo){.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &cmd},
                        fence));
    CHECK(vkWaitForFences(dev, 1, &fence, VK_TRUE, 10000000000ull));
    vkDestroyFence(dev, fence, NULL);
    vkFreeCommandBuffers(dev, pool, 1, &cmd);
}

static void bind(VkCommandBuffer cmd, bool dynamic, struct buffer *b0, struct buffer *b1, VkDeviceSize range1) {
    VkBuffer buffers[2] = {b0->buffer, b1->buffer};
    VkDeviceSize offsets[2] = {0, OFFSET1};
    VkDeviceSize sizes[2] = {VK_WHOLE_SIZE, range1};
    VkDeviceSize strides[2] = {STRIDE0, STRIDE1};
    bind2(cmd, 0, 2, buffers, offsets, sizes, dynamic ? strides : NULL);
}

static void begin_pass(VkCommandBuffer cmd, VkPipeline pipeline, uint32_t mode) {
    VkClearValue clear = {.color = {.float32 = {-1, -1, -1, -1}}};
    vkCmdBeginRenderPass(cmd,
                         &(VkRenderPassBeginInfo){.sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
                                                  .renderPass = pass,
                                                  .framebuffer = fb,
                                                  .renderArea = {{0, 0}, {TARGET, TARGET}},
                                                  .clearValueCount = 1,
                                                  .pClearValues = &clear},
                         VK_SUBPASS_CONTENTS_INLINE);
    vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline);
    vkCmdSetViewport(cmd, 0, 1, &(VkViewport){0, 0, TARGET, TARGET, 0, 1});
    vkCmdSetScissor(cmd, 0, 1, &(VkRect2D){{0, 0}, {TARGET, TARGET}});
    vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &set, 0, NULL);
    uint32_t push[2] = {mode, TARGET};
    vkCmdPushConstants(cmd, layout, VK_SHADER_STAGE_VERTEX_BIT, 0, sizeof(push), push);
}

static void check(VkPipeline pipeline, bool dynamic, struct buffer *b0, struct buffer *b1, struct buffer *readback) {
    static const char *names[5] = {"", "pos", "nrm", "uv", "col"};
    const VkDeviceSize range1 = (VkDeviceSize)CHECK_IN_RANGE * STRIDE1 + 10;
    for (uint32_t mode = 1; mode <= 4; mode++) {
        VkCommandBuffer cmd = begin();
        begin_pass(cmd, pipeline, mode);
        bind(cmd, dynamic, b0, b1, range1);
        vkCmdDraw(cmd, CHECK_VERTICES, 1, 0, 0);
        vkCmdEndRenderPass(cmd);
        vkCmdCopyImageToBuffer(cmd, target, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, readback->buffer, 1,
                               &(VkBufferImageCopy){.imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1},
                                                    .imageExtent = {TARGET, TARGET, 1}});
        submit(cmd);
        const float *got = readback->map;
        uint32_t bad = 0, checked = 0;
        char first[256] = "";
        for (uint32_t i = 0; i < CHECK_VERTICES; i++) {
            float pos[3], nrm[4], uv[2];
            uint8_t col[4];
            vertex_values(i, pos, nrm, uv, col);
            float want[4] = {7, 7, 7, 7};
            const VkDeviceSize end = (VkDeviceSize)i * STRIDE1;
            bool oob = false;
            if (mode == 1) {
                memcpy(want, pos, sizeof(pos));
            } else if (mode == 2) {
                memcpy(want, nrm, sizeof(nrm));
                oob = end + 8 > range1;
            } else if (mode == 3) {
                memcpy(want, uv, sizeof(uv));
                oob = end + 16 > range1;
            } else {
                for (int c = 0; c < 4; c++)
                    want[c] = col[c] / 255.0f;
                oob = end + 20 > range1;
            }
            if (oob && !robust2)
                continue;
            if (oob)
                for (int c = 0; c < (mode == 3 ? 2 : mode == 1 ? 3 : 4); c++)
                    want[c] = 0;
            checked++;
            for (int c = 0; c < 4; c++) {
                if (fabsf(got[4 * i + c] - want[c]) > 1e-6f) {
                    if (!bad++)
                        snprintf(first, sizeof(first), "vertex %u component %d got %g want %g%s", i, c, got[4 * i + c], want[c],
                                 oob ? " (out of bounds)" : "");
                    break;
                }
            }
        }
        printf("{\"mode\":\"check\",\"vs\":\"%s\",\"strides\":\"%s\",\"attribute\":\"%s\",\"pass\":%s,\"checked\":%u,\"mismatches\":%u,"
               "\"first\":\"%s\"}\n",
               variant, dynamic ? "dynamic" : "static", names[mode], bad ? "false" : "true", checked, bad, first);
        fflush(stdout);
        failures += bad != 0;
    }
}

static int compare_double(const void *a, const void *b) {
    double x = *(const double *)a, y = *(const double *)b;
    return x < y ? -1 : x > y;
}

static void perf(VkPipeline pipeline, bool dynamic, struct buffer *b0, struct buffer *b1, VkQueryPool queries, double period,
                 int frames) {
    double *us = calloc(frames, sizeof(double));
    for (int f = -24; f < frames; f++) {
        VkCommandBuffer cmd = begin();
        vkCmdResetQueryPool(cmd, queries, 0, 2);
        vkCmdWriteTimestamp(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, queries, 0);
        begin_pass(cmd, pipeline, 0);
        bind(cmd, dynamic, b0, b1, VK_WHOLE_SIZE);
        if (indexed)
            vkCmdBindIndexBuffer(cmd, index_buffer, 0, VK_INDEX_TYPE_UINT32);
        const uint32_t per = (triangles ? PERF_VERTICES / 3 * 3 : PERF_VERTICES) / split / 3 * 3;
        for (int d = 0; d < PERF_DRAWS * PERF_REPEAT; d++)
            for (uint32_t s = 0; s < split; s++) {
                if (split > 1 && strcmp(push_mode, "none")) {
                    uint32_t push[2] = {0, TARGET + (strcmp(push_mode, "same") ? (s & 1) : 0)};
                    vkCmdPushConstants(cmd, layout, VK_SHADER_STAGE_VERTEX_BIT, 0, sizeof(push), push);
                }
                if (set_count) {
                    VkDescriptorSet next = sets[(d * split + s) % set_count];
                    if (fresh_sets)
                        vkUpdateDescriptorSets(dev, 1,
                                               &(VkWriteDescriptorSet){.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                                                                       .dstSet = next,
                                                                       .descriptorCount = 1,
                                                                       .descriptorType = VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,
                                                                       .pBufferInfo = &(VkDescriptorBufferInfo){uniform_buffer, 0, VK_WHOLE_SIZE}},
                                               0, NULL);
                    vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &next, 0, NULL);
                }
                if (indexed)
                    vkCmdDrawIndexed(cmd, per, 1, s * per, 0, 0);
                else
                    vkCmdDraw(cmd, per, 1, s * per, 0);
            }
        vkCmdEndRenderPass(cmd);
        vkCmdWriteTimestamp(cmd, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, queries, 1);
        submit(cmd);
        uint64_t t[2];
        CHECK(vkGetQueryPoolResults(dev, queries, 0, 2, sizeof(t), t, sizeof(uint64_t), VK_QUERY_RESULT_64_BIT | VK_QUERY_RESULT_WAIT_BIT));
        if (f >= 0)
            us[f] = (double)(t[1] - t[0]) * period / 1000.0 / PERF_REPEAT;
    }
    qsort(us, frames, sizeof(double), compare_double);
    printf("{\"mode\":\"perf\",\"vs\":\"%s\",\"indexed\":%d,\"sets\":%u,\"fresh\":%d,\"push\":\"%s\",\"split\":%u,\"topology\":\"%s\",\"strides\":\"%s\",\"vertices_per_frame\":%u,\"gpu_us_median\":%.1f,\"gpu_us_min\":%.1f,"
           "\"gpu_us_max\":%.1f,\"frames\":%d}\n",
           variant, indexed, set_count, fresh_sets, push_mode, split, triangles ? "triangles" : "points", dynamic ? "dynamic" : "static", PERF_VERTICES * PERF_DRAWS, us[frames / 2], us[0], us[frames - 1], frames);
    fflush(stdout);
    free(us);
}

static bool has_extension(const VkExtensionProperties *exts, uint32_t count, const char *name) {
    for (uint32_t i = 0; i < count; i++)
        if (!strcmp(exts[i].extensionName, name))
            return true;
    return false;
}

int main(int argc, char **argv) {
    if (argc < 2) {
        fprintf(stderr, "usage: %s SPIRV_DIR [--no-robust] [--frames N] [--only static|dynamic]\n", argv[0]);
        return 2;
    }
    bool want_robust = true;
    int frames = 40;
    const char *only = NULL;
    for (int i = 2; i < argc; i++) {
        if (!strcmp(argv[i], "--no-robust"))
            want_robust = false;
        else if (!strcmp(argv[i], "--frames") && i + 1 < argc)
            frames = atoi(argv[++i]);
        else if (!strcmp(argv[i], "--only") && i + 1 < argc)
            only = argv[++i];
        else if (!strcmp(argv[i], "--vs") && i + 1 < argc)
            variant = argv[++i];
        else if (!strcmp(argv[i], "--triangles"))
            triangles = true;
        else if (!strcmp(argv[i], "--probe"))
            probe = true;
        else if (!strcmp(argv[i], "--split") && i + 1 < argc)
            split = (uint32_t)atoi(argv[++i]);
        else if (!strcmp(argv[i], "--push") && i + 1 < argc)
            push_mode = argv[++i];
        else if (!strcmp(argv[i], "--sets") && i + 1 < argc)
            set_count = (uint32_t)atoi(argv[++i]);
        else if (!strcmp(argv[i], "--fresh"))
            fresh_sets = true;
        else if (!strcmp(argv[i], "--indexed"))
            indexed = true;
    }
    VkInstance instance;
    const char *iext[] = {"VK_KHR_portability_enumeration", "VK_KHR_get_physical_device_properties2"};
    CHECK(vkCreateInstance(&(VkInstanceCreateInfo){.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
                                                   .flags = VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,
                                                   .pApplicationInfo = &(VkApplicationInfo){.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
                                                                                            .apiVersion = VK_API_VERSION_1_2},
                                                   .enabledExtensionCount = 2,
                                                   .ppEnabledExtensionNames = iext},
                           NULL, &instance));
    uint32_t n = 1;
    vkEnumeratePhysicalDevices(instance, &n, &phys);
    VkPhysicalDeviceDriverProperties drv = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
    VkPhysicalDeviceProperties2 props = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext = &drv};
    vkGetPhysicalDeviceProperties2(phys, &props);
    uint32_t ext_count = 0;
    vkEnumerateDeviceExtensionProperties(phys, NULL, &ext_count, NULL);
    VkExtensionProperties *exts = calloc(ext_count, sizeof(*exts));
    vkEnumerateDeviceExtensionProperties(phys, NULL, &ext_count, exts);

    VkPhysicalDeviceRobustness2FeaturesEXT have_robust2 = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ROBUSTNESS_2_FEATURES_EXT};
    VkPhysicalDeviceExtendedDynamicStateFeaturesEXT have_eds = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTENDED_DYNAMIC_STATE_FEATURES_EXT,
                                                                .pNext = &have_robust2};
    VkPhysicalDeviceFeatures2 have = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, .pNext = &have_eds};
    vkGetPhysicalDeviceFeatures2(phys, &have);
    const bool robust2_ext = has_extension(exts, ext_count, "VK_EXT_robustness2");
    if (!has_extension(exts, ext_count, "VK_EXT_extended_dynamic_state") || !have_eds.extendedDynamicState) {
        fprintf(stderr, "VK_EXT_extended_dynamic_state is required\n");
        return 2;
    }
    robust2 = want_robust && robust2_ext && have_robust2.robustBufferAccess2;
    const char *dext[3];
    uint32_t dext_count = 0;
    dext[dext_count++] = "VK_EXT_extended_dynamic_state";
    if (robust2)
        dext[dext_count++] = "VK_EXT_robustness2";
    if (has_extension(exts, ext_count, "VK_KHR_portability_subset"))
        dext[dext_count++] = "VK_KHR_portability_subset";
    VkPhysicalDeviceRobustness2FeaturesEXT use_robust2 = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ROBUSTNESS_2_FEATURES_EXT,
                                                          .robustBufferAccess2 = robust2,
                                                          .nullDescriptor = robust2 && have_robust2.nullDescriptor};
    VkPhysicalDeviceExtendedDynamicStateFeaturesEXT use_eds = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTENDED_DYNAMIC_STATE_FEATURES_EXT,
                                                               .pNext = robust2 ? &use_robust2 : NULL,
                                                               .extendedDynamicState = VK_TRUE};
    VkPhysicalDeviceFeatures2 use = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
                                     .pNext = &use_eds,
                                     .features = {.robustBufferAccess = want_robust && have.features.robustBufferAccess}};
    float priority = 1;
    CHECK(vkCreateDevice(phys,
                         &(VkDeviceCreateInfo){.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
                                               .pNext = &use,
                                               .queueCreateInfoCount = 1,
                                               .pQueueCreateInfos = &(VkDeviceQueueCreateInfo){.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
                                                                                               .queueCount = 1,
                                                                                               .pQueuePriorities = &priority},
                                               .enabledExtensionCount = dext_count,
                                               .ppEnabledExtensionNames = dext},
                         NULL, &dev));
    vkGetDeviceQueue(dev, 0, 0, &queue);
    bind2 = (PFN_vkCmdBindVertexBuffers2EXT)vkGetDeviceProcAddr(dev, "vkCmdBindVertexBuffers2EXT");
    CHECK(vkCreateCommandPool(dev, &(VkCommandPoolCreateInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO}, NULL, &pool));
    fprintf(stderr, "driver %s, robustBufferAccess %d, robustBufferAccess2 %d, nullDescriptor %d\n", drv.driverName,
            use.features.robustBufferAccess, use_robust2.robustBufferAccess2, use_robust2.nullDescriptor);

    VkMemoryRequirements req;
    VkDeviceMemory image_memory;
    VkImageView view;
    CHECK(vkCreateImage(dev,
                        &(VkImageCreateInfo){.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                                             .imageType = VK_IMAGE_TYPE_2D,
                                             .format = VK_FORMAT_R32G32B32A32_SFLOAT,
                                             .extent = {TARGET, TARGET, 1},
                                             .mipLevels = 1,
                                             .arrayLayers = 1,
                                             .samples = 1,
                                             .usage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT},
                        NULL, &target));
    vkGetImageMemoryRequirements(dev, target, &req);
    CHECK(vkAllocateMemory(dev,
                           &(VkMemoryAllocateInfo){.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                                                   .allocationSize = req.size,
                                                   .memoryTypeIndex = memory_type(req.memoryTypeBits, 0)},
                           NULL, &image_memory));
    CHECK(vkBindImageMemory(dev, target, image_memory, 0));
    CHECK(vkCreateImageView(dev,
                            &(VkImageViewCreateInfo){.sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
                                                     .image = target,
                                                     .viewType = VK_IMAGE_VIEW_TYPE_2D,
                                                     .format = VK_FORMAT_R32G32B32A32_SFLOAT,
                                                     .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}},
                            NULL, &view));
    CHECK(vkCreateRenderPass(
        dev,
        &(VkRenderPassCreateInfo){
            .sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
            .attachmentCount = 1,
            .pAttachments = &(VkAttachmentDescription){.format = VK_FORMAT_R32G32B32A32_SFLOAT,
                                                       .samples = 1,
                                                       .loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR,
                                                       .storeOp = VK_ATTACHMENT_STORE_OP_STORE,
                                                       .initialLayout = VK_IMAGE_LAYOUT_UNDEFINED,
                                                       .finalLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL},
            .subpassCount = 1,
            .pSubpasses = &(VkSubpassDescription){.pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS,
                                                  .colorAttachmentCount = 1,
                                                  .pColorAttachments = &(VkAttachmentReference){0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL}},
            .dependencyCount = 1,
            .pDependencies = &(VkSubpassDependency){.srcSubpass = 0,
                                                    .dstSubpass = VK_SUBPASS_EXTERNAL,
                                                    .srcStageMask = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
                                                    .dstStageMask = VK_PIPELINE_STAGE_TRANSFER_BIT,
                                                    .srcAccessMask = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
                                                    .dstAccessMask = VK_ACCESS_TRANSFER_READ_BIT}},
        NULL, &pass));
    CHECK(vkCreateFramebuffer(dev,
                              &(VkFramebufferCreateInfo){.sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
                                                         .renderPass = pass,
                                                         .attachmentCount = 1,
                                                         .pAttachments = &view,
                                                         .width = TARGET,
                                                         .height = TARGET,
                                                         .layers = 1},
                              NULL, &fb));
    VkDescriptorSetLayout set_layout;
    CHECK(vkCreateDescriptorSetLayout(
        dev,
        &(VkDescriptorSetLayoutCreateInfo){.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
                                           .bindingCount = 1,
                                           .pBindings = &(VkDescriptorSetLayoutBinding){0, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 1,
                                                                                         VK_SHADER_STAGE_VERTEX_BIT, NULL}},
        NULL, &set_layout));
    VkDescriptorPool descriptor_pool;
    CHECK(vkCreateDescriptorPool(dev,
                                 &(VkDescriptorPoolCreateInfo){.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
                                                               .maxSets = 1 + set_count,
                                                               .poolSizeCount = 1,
                                                               .pPoolSizes = &(VkDescriptorPoolSize){VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 1 + set_count}},
                                 NULL, &descriptor_pool));
    CHECK(vkAllocateDescriptorSets(dev,
                                   &(VkDescriptorSetAllocateInfo){.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
                                                                  .descriptorPool = descriptor_pool,
                                                                  .descriptorSetCount = 1,
                                                                  .pSetLayouts = &set_layout},
                                   &set));
    struct buffer uniforms = make_buffer(65 * 64, VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT);
    float *m = uniforms.map;
    for (int k = 0; k < 65; k++)
        for (int e = 0; e < 16; e++)
            m[16 * k + e] = (e % 5 == 0 ? 1.0f : 0.0f) + (e >= 12 && e < 15 ? 0.01f * (float)k : 0.0f);
    vkUpdateDescriptorSets(dev, 1,
                           &(VkWriteDescriptorSet){.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                                                   .dstSet = set,
                                                   .descriptorCount = 1,
                                                   .descriptorType = VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,
                                                   .pBufferInfo = &(VkDescriptorBufferInfo){uniforms.buffer, 0, VK_WHOLE_SIZE}},
                           0, NULL);
    uniform_buffer = uniforms.buffer;
    sets = calloc(set_count + 1, sizeof(*sets));
    for (uint32_t i = 0; i < set_count; i++) {
        CHECK(vkAllocateDescriptorSets(dev,
                                       &(VkDescriptorSetAllocateInfo){.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
                                                                      .descriptorPool = descriptor_pool,
                                                                      .descriptorSetCount = 1,
                                                                      .pSetLayouts = &set_layout},
                                       &sets[i]));
        vkUpdateDescriptorSets(dev, 1,
                               &(VkWriteDescriptorSet){.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                                                       .dstSet = sets[i],
                                                       .descriptorCount = 1,
                                                       .descriptorType = VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER,
                                                       .pBufferInfo = &(VkDescriptorBufferInfo){uniforms.buffer, 0, VK_WHOLE_SIZE}},
                               0, NULL);
    }
    CHECK(vkCreatePipelineLayout(dev,
                                 &(VkPipelineLayoutCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
                                                               .setLayoutCount = 1,
                                                               .pSetLayouts = &set_layout,
                                                               .pushConstantRangeCount = 1,
                                                               .pPushConstantRanges =
                                                                   &(VkPushConstantRange){VK_SHADER_STAGE_VERTEX_BIT, 0, 8}},
                                 NULL, &layout));
    char vs_name[64];
    snprintf(vs_name, sizeof(vs_name), "%s.vert.spv", variant);
    VkShaderModule vs = load(argv[1], vs_name), fs = load(argv[1], strcmp(variant, "ubo") ? "fetch.frag.spv" : "fetch4.frag.spv");
    VkPipeline pipelines[2] = {make_pipeline(vs, fs, false, VK_PRIMITIVE_TOPOLOGY_POINT_LIST),
                               make_pipeline(vs, fs, true, VK_PRIMITIVE_TOPOLOGY_POINT_LIST)};
    VkPipeline timed[2] = {pipelines[0], pipelines[1]};
    if (triangles) {
        timed[0] = make_pipeline(vs, fs, false, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST);
        timed[1] = make_pipeline(vs, fs, true, VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST);
    }

    struct buffer b0 = make_buffer((VkDeviceSize)PERF_VERTICES * STRIDE0, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT);
    struct buffer b1 = make_buffer(OFFSET1 + (VkDeviceSize)PERF_VERTICES * STRIDE1, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT);
    struct buffer readback = make_buffer((VkDeviceSize)TARGET * TARGET * 16, VK_BUFFER_USAGE_TRANSFER_DST_BIT);
    fill(&b0, &b1, PERF_VERTICES);
    struct buffer indices = make_buffer((VkDeviceSize)PERF_VERTICES * 4, VK_BUFFER_USAGE_INDEX_BUFFER_BIT);
    for (uint32_t i = 0; i < PERF_VERTICES; i++)
        ((uint32_t *)indices.map)[i] = i;
    index_buffer = indices.buffer;
    VkQueryPool queries;
    CHECK(vkCreateQueryPool(dev,
                            &(VkQueryPoolCreateInfo){.sType = VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO,
                                                     .queryType = VK_QUERY_TYPE_TIMESTAMP,
                                                     .queryCount = 2},
                            NULL, &queries));
    const double period = props.properties.limits.timestampPeriod;

    for (int d = 0; d < 2; d++) {
        if (only && strcmp(only, d ? "dynamic" : "static"))
            continue;
        check(pipelines[d], d, &b0, &b1, &readback);
    }
    for (int d = 0; d < 2; d++) {
        if (only && strcmp(only, d ? "dynamic" : "static"))
            continue;
        perf(timed[d], d, &b0, &b1, queries, period, frames);
    }
    if (probe) {
        VkCommandBuffer cmd = begin();
        begin_pass(cmd, pipelines[1], 4);
        VkBuffer buffers[2] = {b0.buffer, b1.buffer};
        VkDeviceSize offsets[2] = {0, OFFSET1}, sizes[2] = {VK_WHOLE_SIZE, VK_WHOLE_SIZE}, strides[2] = {STRIDE0, 0};
        bind2(cmd, 0, 2, buffers, offsets, sizes, strides);
        vkCmdDraw(cmd, CHECK_VERTICES, 1, 0, 0);
        vkCmdEndRenderPass(cmd);
        vkCmdCopyImageToBuffer(cmd, target, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, readback.buffer, 1,
                               &(VkBufferImageCopy){.imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1},
                                                    .imageExtent = {TARGET, TARGET, 1}});
        submit(cmd);
        float pos[3], nrm[4], uv[2];
        uint8_t col[4];
        vertex_values(0, pos, nrm, uv, col);
        uint32_t bad = 0;
        const float *got = readback.map;
        for (uint32_t i = 0; i < CHECK_VERTICES; i++)
            for (int c = 0; c < 4; c++)
                bad += fabsf(got[4 * i + c] - col[c] / 255.0f) > 1e-6f;
        printf("{\"mode\":\"probe\",\"case\":\"dynamic-stride-0\",\"pass\":%s,\"mismatched_components\":%u}\n",
               bad ? "false" : "true", bad);
        failures += bad != 0;
        struct buffer small = make_buffer(4096, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT);
        memset(small.map, 0x3c, 4096);
        cmd = begin();
        begin_pass(cmd, timed[1], 0);
        VkBuffer small_buffers[2] = {b0.buffer, small.buffer};
        VkDeviceSize small_offsets[2] = {0, 0}, small_strides[2] = {STRIDE0, STRIDE1};
        bind2(cmd, 0, 2, small_buffers, small_offsets, sizes, small_strides);
        for (int d = 0; d < PERF_DRAWS; d++)
            vkCmdDraw(cmd, triangles ? PERF_VERTICES / 3 * 3 : PERF_VERTICES, 1, 0, 0);
        vkCmdEndRenderPass(cmd);
        CHECK(vkEndCommandBuffer(cmd));
        VkFence fence;
        CHECK(vkCreateFence(dev, &(VkFenceCreateInfo){.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO}, NULL, &fence));
        VkResult r = vkQueueSubmit(queue, 1, &(VkSubmitInfo){.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &cmd}, fence);
        VkResult w = r == VK_SUCCESS ? vkWaitForFences(dev, 1, &fence, VK_TRUE, 10000000000ull) : r;
        printf("{\"mode\":\"probe\",\"case\":\"fetch-past-4k-buffer\",\"submit\":%d,\"wait\":%d,\"pass\":%s}\n", r, w,
               w == VK_SUCCESS ? "true" : "false");
        failures += w != VK_SUCCESS;
    }
    return failures != 0;
}
