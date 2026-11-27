/* Does a vertex stage see data that an earlier GPU write just produced?
 *
 * Each case writes a new value late in a slow producer (a compute dispatch
 * that spins before storing, a copy of that result, or a render pass with a
 * spinning fragment shader), issues the Vulkan barrier the specification
 * requires, then draws a triangle whose vertex stage reads the value and
 * passes it to the colour output. A driver that lets the vertex stage start
 * before the producer finishes shows the previous iteration's value. The two
 * fan cases have no application barrier: they draw alternating halves through
 * the driver's own fan conversion after an unrelated slow dispatch.
 *
 *   kk_vertex_sync SPIRV_DIR [case]
 *
 * SPIRV_DIR holds vs0.spv..vs5.spv (kk_vertex_sync.vert with -DMODE=n), fs.spv,
 * fs_slow.spv (-DSLOW), fs_read.spv (-DSLOW -DREAD), comp.spv and comp_image.spv
 * (kk_vertex_sync_image.comp). SYNC_SPINS and SYNC_ITERS override the
 * producer length and the iteration count; SYNC_SPARSE=1 enables sparseBinding on the device.
 * Exit status 1 on any mismatch.
 */
#include <vulkan/vulkan.h>
#include <mach/mach_time.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define CHECK(x)                                                              \
    do {                                                                      \
        VkResult r_ = (x);                                                    \
        if (r_) {                                                             \
            fprintf(stderr, "%s = %d (line %d)\n", #x, r_, __LINE__);         \
            exit(2);                                                          \
        }                                                                     \
    } while (0)

static VkPhysicalDevice phys;
static VkDevice dev;

static double now_ms(void) {
    static mach_timebase_info_data_t tb;
    if (!tb.denom)
        mach_timebase_info(&tb);
    return (double)mach_absolute_time() * tb.numer / tb.denom / 1e6;
}

static uint32_t memory_type(uint32_t bits, VkMemoryPropertyFlags want) {
    VkPhysicalDeviceMemoryProperties mp;
    vkGetPhysicalDeviceMemoryProperties(phys, &mp);
    for (uint32_t i = 0; i < mp.memoryTypeCount; i++)
        if ((bits & (1u << i)) && (mp.memoryTypes[i].propertyFlags & want) == want)
            return i;
    exit(2);
}

static VkBuffer make_buffer(VkDeviceSize size, VkBufferUsageFlags usage, void **map) {
    VkBuffer b;
    VkDeviceMemory m;
    VkMemoryRequirements req;
    CHECK(vkCreateBuffer(
        dev, &(VkBufferCreateInfo){.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .size = size, .usage = usage},
        NULL, &b));
    vkGetBufferMemoryRequirements(dev, b, &req);
    CHECK(vkAllocateMemory(dev,
                           &(VkMemoryAllocateInfo){.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                                                   .allocationSize = req.size,
                                                   .memoryTypeIndex = memory_type(
                                                       req.memoryTypeBits,
                                                       VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT |
                                                           VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)},
                           NULL, &m));
    CHECK(vkBindBufferMemory(dev, b, m, 0));
    CHECK(vkMapMemory(dev, m, 0, size, 0, map));
    memset(*map, 0, size);
    return b;
}

static void make_image(uint32_t w, uint32_t h, VkImageUsageFlags usage, VkImage *image, VkImageView *view) {
    VkMemoryRequirements req;
    VkDeviceMemory mem;
    CHECK(vkCreateImage(dev,
                        &(VkImageCreateInfo){.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                                             .imageType = VK_IMAGE_TYPE_2D,
                                             .format = VK_FORMAT_R8G8B8A8_UNORM,
                                             .extent = {w, h, 1},
                                             .mipLevels = 1,
                                             .arrayLayers = 1,
                                             .samples = 1,
                                             .usage = usage},
                        NULL, image));
    vkGetImageMemoryRequirements(dev, *image, &req);
    CHECK(vkAllocateMemory(dev,
                           &(VkMemoryAllocateInfo){.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                                                   .allocationSize = req.size,
                                                   .memoryTypeIndex = memory_type(req.memoryTypeBits, 0)},
                           NULL, &mem));
    CHECK(vkBindImageMemory(dev, *image, mem, 0));
    CHECK(vkCreateImageView(dev,
                            &(VkImageViewCreateInfo){.sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
                                                     .image = *image,
                                                     .viewType = VK_IMAGE_VIEW_TYPE_2D,
                                                     .format = VK_FORMAT_R8G8B8A8_UNORM,
                                                     .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}},
                            NULL, view));
}

static VkShaderModule load(const char *dir, const char *name) {
    char path[1024];
    snprintf(path, sizeof(path), "%s/%s", dir, name);
    FILE *f = fopen(path, "rb");
    if (!f) {
        perror(path);
        exit(2);
    }
    static uint32_t code[65536];
    size_t size = fread(code, 1, sizeof(code), f);
    fclose(f);
    VkShaderModule m;
    CHECK(vkCreateShaderModule(
        dev, &(VkShaderModuleCreateInfo){.sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO, .codeSize = size, .pCode = code},
        NULL, &m));
    return m;
}

static VkRenderPass make_pass(VkImageLayout final) {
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
                                                       .stencilLoadOp = VK_ATTACHMENT_LOAD_OP_DONT_CARE,
                                                       .stencilStoreOp = VK_ATTACHMENT_STORE_OP_DONT_CARE,
                                                       .finalLayout = final},
            .subpassCount = 1,
            .pSubpasses = &(VkSubpassDescription){.colorAttachmentCount = 1,
                                                  .pColorAttachments = &(VkAttachmentReference){
                                                      0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL}}},
        NULL, &pass));
    return pass;
}

static VkFramebuffer make_fb(VkRenderPass pass, VkImageView view, uint32_t w, uint32_t h) {
    VkFramebuffer fb;
    CHECK(vkCreateFramebuffer(dev,
                              &(VkFramebufferCreateInfo){.sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
                                                         .renderPass = pass,
                                                         .attachmentCount = 1,
                                                         .pAttachments = &view,
                                                         .width = w,
                                                         .height = h,
                                                         .layers = 1},
                              NULL, &fb));
    return fb;
}

/* mode: the vertex shader variant, which also fixes the vertex input and topology. */
static VkPipeline make_pipeline(VkPipelineLayout layout, VkRenderPass pass, VkShaderModule vs, VkShaderModule fs,
                                int mode, uint32_t w, uint32_t h) {
    VkViewport vp = {0, 0, w, h, 0, 1};
    VkRect2D sc = {{0, 0}, {w, h}};
    VkVertexInputBindingDescription bind = {0, mode == 1 ? 4 : 8,
                                            mode == 1 ? VK_VERTEX_INPUT_RATE_INSTANCE : VK_VERTEX_INPUT_RATE_VERTEX};
    VkVertexInputAttributeDescription attr = {0, 0, mode == 1 ? VK_FORMAT_R32_UINT : VK_FORMAT_R32G32_SFLOAT, 0};
    const int has_input = mode == 1 || mode == 4;
    VkPipeline pipeline;
    CHECK(vkCreateGraphicsPipelines(
        dev, VK_NULL_HANDLE, 1,
        &(VkGraphicsPipelineCreateInfo){
            .sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
            .stageCount = 2,
            .pStages =
                (VkPipelineShaderStageCreateInfo[]){
                    {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                     .stage = VK_SHADER_STAGE_VERTEX_BIT,
                     .module = vs,
                     .pName = "main"},
                    {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                     .stage = VK_SHADER_STAGE_FRAGMENT_BIT,
                     .module = fs,
                     .pName = "main"}},
            .pVertexInputState =
                &(VkPipelineVertexInputStateCreateInfo){
                    .sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,
                    .vertexBindingDescriptionCount = has_input,
                    .pVertexBindingDescriptions = &bind,
                    .vertexAttributeDescriptionCount = has_input,
                    .pVertexAttributeDescriptions = &attr},
            .pInputAssemblyState =
                &(VkPipelineInputAssemblyStateCreateInfo){
                    .sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
                    .topology = mode == 4 ? VK_PRIMITIVE_TOPOLOGY_TRIANGLE_FAN : VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST},
            .pViewportState = &(VkPipelineViewportStateCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
                                                                   .viewportCount = 1,
                                                                   .pViewports = &vp,
                                                                   .scissorCount = 1,
                                                                   .pScissors = &sc},
            .pRasterizationState =
                &(VkPipelineRasterizationStateCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
                                                          .polygonMode = VK_POLYGON_MODE_FILL,
                                                          .cullMode = VK_CULL_MODE_NONE,
                                                          .lineWidth = 1},
            .pMultisampleState = &(VkPipelineMultisampleStateCreateInfo){
                .sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, .rasterizationSamples = 1},
            .pColorBlendState =
                &(VkPipelineColorBlendStateCreateInfo){
                    .sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
                    .attachmentCount = 1,
                    .pAttachments = &(VkPipelineColorBlendAttachmentState){.colorWriteMask = 15}},
            .layout = layout,
            .renderPass = pass},
        NULL, &pipeline));
    return pipeline;
}

enum producer { COMPUTE, COPY, RENDER, SPIN_ONLY, IMAGE, UPLOAD };
struct test {
    const char *name;
    int vs_mode;
    enum producer producer;
    int split;    /* 1: barrier ends the first command buffer; 2: barrier opens the second */
    int gap;      /* an unrelated render pass between the producer and the barrier */
    int indirect; /* consumer uses vkCmdDrawIndirect */
    int indexed;  /* the fan is drawn through an index buffer */
    int gap_after; /* an unrelated render pass between the barrier and the consumer */
    int image_after; /* an image-only dispatch right after the producer */
    int overwrite;   /* the consumer reads the buffer late in its fragment stage and a copy then overwrites it */
};
static const struct test tests[] = {
    {"ssbo", 0, COMPUTE, 0, 0, 0},
    {"vertex-buffer", 1, COMPUTE, 0, 0, 0},
    {"copy", 0, COPY, 0, 0, 0},
    {"indirect", 2, COMPUTE, 0, 0, 1},
    {"texture", 3, RENDER, 0, 0, 0},
    {"storage-image", 3, IMAGE, 0, 0, 0},
    {"texture-barrier-opens-second-buffer", 3, RENDER, 2, 0, 0},
    {"storage-image-after-pass", 3, IMAGE, 0, 1, 0},
    {"barrier-ends-first-buffer", 0, COMPUTE, 1, 0, 0},
    {"barrier-opens-second-buffer", 0, COMPUTE, 2, 0, 0},
    {"pass-between", 0, COMPUTE, 0, 1, 0},
    {"pass-after-barrier", 0, COMPUTE, 0, 0, 0, 0, 1},
    {"second-buffer-pass-after-barrier", 0, COMPUTE, 2, 0, 0, 0, 1},
    {"first-buffer-barrier-then-pass", 0, COMPUTE, 1, 0, 0, 0, 1},
    {"image-dispatch-after-write", 0, COMPUTE, 0, 1, 0, 0, 0, 1},
    {"copy-after-reading-pass", 5, COMPUTE, 0, 0, 0, 0, 0, 0, 1},
    {"copy-after-reading-pass-and-pass", 5, COMPUTE, 0, 0, 0, 0, 1, 0, 1},
    {"copy-pass-between", 0, COPY, 0, 1, 0},
    {"copy-ends-first-buffer", 0, COPY, 1, 0, 0},
    {"copy-then-pass-ends-first-buffer", 0, COPY, 1, 1, 0},
    {"texture-upload", 3, UPLOAD, 0, 0, 0},
    {"texture-upload-pass-between", 3, UPLOAD, 0, 1, 0},
    {"texture-upload-ends-first-buffer", 3, UPLOAD, 1, 0, 0},
    {"fan-unroll", 4, SPIN_ONLY, 0, 0, 0},
    {"fan-indexed-unroll", 4, SPIN_ONLY, 0, 0, 0, 1},
};

int main(int argc, char **argv) {
    if (argc < 2) {
        fprintf(stderr, "usage: kk_vertex_sync SPIRV_DIR [case]\n");
        return 2;
    }
    const char *dir = argv[1], *only = argc > 2 ? argv[2] : NULL;
    const uint32_t spins = getenv("SYNC_SPINS") ? strtoul(getenv("SYNC_SPINS"), NULL, 10) : 2000000;
    const int iterations = getenv("SYNC_ITERS") ? atoi(getenv("SYNC_ITERS")) : 16;

    VkInstance inst;
    const char *iext[] = {"VK_KHR_portability_enumeration"};
    CHECK(vkCreateInstance(
        &(VkInstanceCreateInfo){.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
                                .flags = VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,
                                .pApplicationInfo = &(VkApplicationInfo){.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
                                                                         .pApplicationName = "kk_vertex_sync",
                                                                         .apiVersion = VK_API_VERSION_1_2},
                                .enabledExtensionCount = 1,
                                .ppEnabledExtensionNames = iext},
        NULL, &inst));
    uint32_t n = 1;
    vkEnumeratePhysicalDevices(inst, &n, &phys);
    if (!n)
        return 2;
    VkPhysicalDeviceDriverProperties drv = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
    VkPhysicalDeviceProperties2 props = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext = &drv};
    vkGetPhysicalDeviceProperties2(phys, &props);
    VkPhysicalDeviceFeatures supported;
    vkGetPhysicalDeviceFeatures(phys, &supported);
    const int have_indirect = supported.drawIndirectFirstInstance;
    const int have_fans = drv.driverID != VK_DRIVER_ID_MOLTENVK;
    uint32_t ecount = 0;
    vkEnumerateDeviceExtensionProperties(phys, NULL, &ecount, NULL);
    VkExtensionProperties *ext = malloc(ecount * sizeof(*ext));
    vkEnumerateDeviceExtensionProperties(phys, NULL, &ecount, ext);
    const char *dext[1];
    uint32_t dext_count = 0;
    for (uint32_t i = 0; i < ecount; i++)
        if (!strcmp(ext[i].extensionName, "VK_KHR_portability_subset"))
            dext[dext_count++] = "VK_KHR_portability_subset";
    float prio = 1;
    CHECK(vkCreateDevice(
        phys,
        &(VkDeviceCreateInfo){.sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
                              .queueCreateInfoCount = 1,
                              .pQueueCreateInfos = &(VkDeviceQueueCreateInfo){.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
                                                                              .queueCount = 1,
                                                                              .pQueuePriorities = &prio},
                              .enabledExtensionCount = dext_count,
                              .ppEnabledExtensionNames = dext,
                              .pEnabledFeatures = &(VkPhysicalDeviceFeatures){
                                  .drawIndirectFirstInstance = have_indirect,
                                  .sparseBinding = getenv("SYNC_SPARSE") && supported.sparseBinding}},
        NULL, &dev));
    VkQueue queue;
    vkGetDeviceQueue(dev, 0, 0, &queue);

    const uint32_t W = 64, H = 64;
    uint32_t *dest_map, *x_map, *scratch_map;
    float *fan_map;
    uint8_t *pixels;
    VkBuffer dest = make_buffer(64,
                                VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_VERTEX_BUFFER_BIT |
                                    VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT,
                                (void **)&dest_map);
    VkBuffer x = make_buffer(64, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT, (void **)&x_map);
    VkBuffer scratch = make_buffer(64, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, (void **)&scratch_map);
    VkBuffer fan = make_buffer(64, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, (void **)&fan_map);
    uint16_t *index_map;
    VkBuffer indices = make_buffer(64, VK_BUFFER_USAGE_INDEX_BUFFER_BIT, (void **)&index_map);
    for (int k = 0; k < 8; k++)
        index_map[k] = k;
    VkBuffer readback = make_buffer(W * H * 4, VK_BUFFER_USAGE_TRANSFER_DST_BIT, (void **)&pixels);
    scratch_map[0] = 12345;
    const float quads[16] = {-1, -1, 0, -1, 0, 1, -1, 1, 0, -1, 1, -1, 1, 1, 0, 1};
    memcpy(fan_map, quads, sizeof(quads));

    VkImage color, tex;
    VkImageView color_view, tex_view;
    make_image(W, H, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, &color, &color_view);
    make_image(1, 1, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_STORAGE_BIT, &tex,
               &tex_view);
    VkRenderPass main_pass = make_pass(VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
    VkRenderPass tex_pass = make_pass(VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL);
    VkFramebuffer main_fb = make_fb(main_pass, color_view, W, H), tex_fb = make_fb(tex_pass, tex_view, 1, 1);
    VkImage gap_image;
    VkImageView gap_view;
    make_image(1, 1, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT, &gap_image, &gap_view);
    VkFramebuffer gap_fb = make_fb(tex_pass, gap_view, 1, 1);
    /* A plain sampled texture that is only ever written by buffer copies. */
    VkImage upload_tex;
    VkImageView upload_view;
    make_image(1, 1, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT, &upload_tex, &upload_view);
    VkSampler sampler;
    CHECK(vkCreateSampler(dev, &(VkSamplerCreateInfo){.sType = VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO}, NULL, &sampler));

    VkDescriptorSetLayout gfx_dsl, comp_dsl;
    CHECK(vkCreateDescriptorSetLayout(
        dev,
        &(VkDescriptorSetLayoutCreateInfo){
            .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
            .bindingCount = 2,
            .pBindings =
                (VkDescriptorSetLayoutBinding[]){
                    {0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT, NULL},
                    {1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, VK_SHADER_STAGE_VERTEX_BIT, NULL}}},
        NULL, &gfx_dsl));
    CHECK(vkCreateDescriptorSetLayout(
        dev,
        &(VkDescriptorSetLayoutCreateInfo){
            .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
            .bindingCount = 2,
            .pBindings =
                (VkDescriptorSetLayoutBinding[]){
                    {0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL},
                    {1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT, NULL}}},
        NULL, &comp_dsl));
    VkDescriptorSetLayout image_dsl;
    CHECK(vkCreateDescriptorSetLayout(
        dev,
        &(VkDescriptorSetLayoutCreateInfo){
            .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
            .bindingCount = 1,
            .pBindings = &(VkDescriptorSetLayoutBinding){0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 1,
                                                         VK_SHADER_STAGE_COMPUTE_BIT, NULL}},
        NULL, &image_dsl));
    VkPipelineLayout image_layout;
    CHECK(vkCreatePipelineLayout(
        dev,
        &(VkPipelineLayoutCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
                                      .setLayoutCount = 1,
                                      .pSetLayouts = &image_dsl,
                                      .pushConstantRangeCount = 1,
                                      .pPushConstantRanges = &(VkPushConstantRange){VK_SHADER_STAGE_COMPUTE_BIT, 0, 12}},
        NULL, &image_layout));
    VkPipelineLayout gfx_layout, comp_layout;
    CHECK(vkCreatePipelineLayout(
        dev,
        &(VkPipelineLayoutCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
                                      .setLayoutCount = 1,
                                      .pSetLayouts = &gfx_dsl,
                                      .pushConstantRangeCount = 1,
                                      .pPushConstantRanges = &(VkPushConstantRange){
                                          VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT, 0, 12}},
        NULL, &gfx_layout));
    CHECK(vkCreatePipelineLayout(
        dev,
        &(VkPipelineLayoutCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
                                      .setLayoutCount = 1,
                                      .pSetLayouts = &comp_dsl,
                                      .pushConstantRangeCount = 1,
                                      .pPushConstantRanges = &(VkPushConstantRange){VK_SHADER_STAGE_COMPUTE_BIT, 0, 12}},
        NULL, &comp_layout));
    VkDescriptorPool pool;
    CHECK(vkCreateDescriptorPool(
        dev,
        &(VkDescriptorPoolCreateInfo){.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
                                      .maxSets = 5,
                                      .poolSizeCount = 3,
                                      .pPoolSizes = (VkDescriptorPoolSize[]){{VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 6},
                                                                             {VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 2},
                                                                             {VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 1}}},
        NULL, &pool));
    VkDescriptorSet gfx_set, gfx_upload_set, comp_dest, comp_x;
    CHECK(vkAllocateDescriptorSets(dev,
                                   &(VkDescriptorSetAllocateInfo){.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
                                                                  .descriptorPool = pool,
                                                                  .descriptorSetCount = 1,
                                                                  .pSetLayouts = &gfx_dsl},
                                   &gfx_upload_set));
    CHECK(vkAllocateDescriptorSets(dev,
                                   &(VkDescriptorSetAllocateInfo){.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
                                                                  .descriptorPool = pool,
                                                                  .descriptorSetCount = 1,
                                                                  .pSetLayouts = &gfx_dsl},
                                   &gfx_set));
    CHECK(vkAllocateDescriptorSets(dev,
                                   &(VkDescriptorSetAllocateInfo){.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
                                                                  .descriptorPool = pool,
                                                                  .descriptorSetCount = 1,
                                                                  .pSetLayouts = &comp_dsl},
                                   &comp_dest));
    CHECK(vkAllocateDescriptorSets(dev,
                                   &(VkDescriptorSetAllocateInfo){.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
                                                                  .descriptorPool = pool,
                                                                  .descriptorSetCount = 1,
                                                                  .pSetLayouts = &comp_dsl},
                                   &comp_x));
    VkDescriptorBufferInfo dest_info = {dest, 0, 64}, x_info = {x, 0, 64}, scratch_info = {scratch, 0, 64};
    VkDescriptorImageInfo tex_info = {sampler, tex_view, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
    VkDescriptorImageInfo upload_info = {sampler, upload_view, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
#define WRITE_BUFFER(set, binding, info)                                                                     \
    {.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, .dstSet = set, .dstBinding = binding,                  \
     .descriptorCount = 1, .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .pBufferInfo = info}
    VkWriteDescriptorSet writes[] = {
        WRITE_BUFFER(gfx_set, 0, &dest_info),
        {.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
         .dstSet = gfx_set,
         .dstBinding = 1,
         .descriptorCount = 1,
         .descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
         .pImageInfo = &tex_info},
        WRITE_BUFFER(comp_dest, 0, &dest_info),
        WRITE_BUFFER(comp_dest, 1, &scratch_info),
        WRITE_BUFFER(comp_x, 0, &x_info),
        WRITE_BUFFER(comp_x, 1, &scratch_info),
        WRITE_BUFFER(gfx_upload_set, 0, &dest_info),
        {.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
         .dstSet = gfx_upload_set,
         .dstBinding = 1,
         .descriptorCount = 1,
         .descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
         .pImageInfo = &upload_info}};
    vkUpdateDescriptorSets(dev, 8, writes, 0, NULL);
    VkDescriptorSet image_set;
    CHECK(vkAllocateDescriptorSets(dev,
                                   &(VkDescriptorSetAllocateInfo){.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
                                                                  .descriptorPool = pool,
                                                                  .descriptorSetCount = 1,
                                                                  .pSetLayouts = &image_dsl},
                                   &image_set));
    vkUpdateDescriptorSets(dev, 1,
                           &(VkWriteDescriptorSet){.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                                                   .dstSet = image_set,
                                                   .descriptorCount = 1,
                                                   .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_IMAGE,
                                                   .pImageInfo = &(VkDescriptorImageInfo){VK_NULL_HANDLE, tex_view,
                                                                                          VK_IMAGE_LAYOUT_GENERAL}},
                           0, NULL);

    VkShaderModule fs = load(dir, "fs.spv"), fs_slow = load(dir, "fs_slow.spv"), comp = load(dir, "comp.spv");
    VkPipeline consumers[6], producer_pipeline, compute, image_compute;
    CHECK(vkCreateComputePipelines(
        dev, VK_NULL_HANDLE, 1,
        &(VkComputePipelineCreateInfo){.sType = VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
                                       .stage = {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                                                 .stage = VK_SHADER_STAGE_COMPUTE_BIT,
                                                 .module = load(dir, "comp_image.spv"),
                                                 .pName = "main"},
                                       .layout = image_layout},
        NULL, &image_compute));
    for (int mode = 0; mode < 5; mode++) {
        char name[16];
        snprintf(name, sizeof(name), "vs%d.spv", mode);
        consumers[mode] = mode == 4 && !have_fans
                              ? VK_NULL_HANDLE
                              : make_pipeline(gfx_layout, main_pass, load(dir, name), fs, mode, W, H);
    }
    producer_pipeline = make_pipeline(gfx_layout, tex_pass, load(dir, "vs5.spv"), fs_slow, 5, 1, 1);
    consumers[5] = make_pipeline(gfx_layout, main_pass, load(dir, "vs5.spv"), load(dir, "fs_read.spv"), 5, W, H);
    CHECK(vkCreateComputePipelines(
        dev, VK_NULL_HANDLE, 1,
        &(VkComputePipelineCreateInfo){.sType = VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
                                       .stage = {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                                                 .stage = VK_SHADER_STAGE_COMPUTE_BIT,
                                                 .module = comp,
                                                 .pName = "main"},
                                       .layout = comp_layout},
        NULL, &compute));

    VkCommandPool cpool;
    CHECK(vkCreateCommandPool(dev,
                              &(VkCommandPoolCreateInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
                                                         .flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT},
                              NULL, &cpool));
    VkCommandBuffer cmds[2];
    CHECK(vkAllocateCommandBuffers(dev,
                                   &(VkCommandBufferAllocateInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
                                                                  .commandPool = cpool,
                                                                  .commandBufferCount = 2},
                                   cmds));
    VkFence fence;
    CHECK(vkCreateFence(dev, &(VkFenceCreateInfo){.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO}, NULL, &fence));

    int failed = 0;
    for (unsigned t = 0; t < sizeof(tests) / sizeof(tests[0]); t++) {
        const struct test *test = &tests[t];
        if (only && strcmp(only, test->name))
            continue;
        if ((test->indirect && !have_indirect) || (test->vs_mode == 4 && !have_fans)) {
            printf("{\"case\":\"%s\",\"driver\":\"%s\",\"skipped\":true}\n", test->name, drv.driverName);
            continue;
        }
        int mismatches = 0, first_bad = -1;
        uint32_t bad_expected = 0, bad_seen = 0;
        const double start = now_ms();
        for (int i = 0; i < iterations; i++) {
            const uint32_t value = 1 + t * 64 + i;
            const uint32_t push[3] = {value, spins, 0};
            VkCommandBuffer cmd = cmds[0];
            CHECK(vkBeginCommandBuffer(cmd, &(VkCommandBufferBeginInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO}));
            VkClearValue clear = {0};

            /* Producer. */
            VkPipelineStageFlags src_stage = VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT;
            VkAccessFlags src_access = VK_ACCESS_SHADER_WRITE_BIT;
            if (test->producer == RENDER) {
                vkCmdBeginRenderPass(cmd,
                                     &(VkRenderPassBeginInfo){.sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
                                                              .renderPass = tex_pass,
                                                              .framebuffer = tex_fb,
                                                              .renderArea = {{0, 0}, {1, 1}},
                                                              .clearValueCount = 1,
                                                              .pClearValues = &clear},
                                     VK_SUBPASS_CONTENTS_INLINE);
                vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, producer_pipeline);
                vkCmdPushConstants(cmd, gfx_layout, VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT, 0, 12, push);
                vkCmdDraw(cmd, 3, 1, 0, 0);
                vkCmdEndRenderPass(cmd);
                src_stage = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT;
                src_access = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT;
            } else if (test->producer == IMAGE) {
                vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, 0, 0,
                                     NULL, 0, NULL, 1,
                                     &(VkImageMemoryBarrier){.sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                                                             .dstAccessMask = VK_ACCESS_SHADER_WRITE_BIT,
                                                             .oldLayout = VK_IMAGE_LAYOUT_UNDEFINED,
                                                             .newLayout = VK_IMAGE_LAYOUT_GENERAL,
                                                             .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                                                             .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                                                             .image = tex,
                                                             .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}});
                vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, image_compute);
                vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, image_layout, 0, 1, &image_set, 0, NULL);
                vkCmdPushConstants(cmd, image_layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, 12, push);
                vkCmdDispatch(cmd, 1, 1, 1);
            } else {
                const uint32_t compute_push[3] = {value, spins,
                                                  test->producer == SPIN_ONLY ? 2u : test->indirect ? 1u : 0u};
                vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, compute);
                vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, comp_layout, 0, 1,
                                        test->producer == COPY || test->producer == UPLOAD ? &comp_x : &comp_dest, 0,
                                        NULL);
                vkCmdPushConstants(cmd, comp_layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, 12, compute_push);
                vkCmdDispatch(cmd, 1, 1, 1);
                if (test->producer == COPY) {
                    vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0,
                                         NULL, 1,
                                         &(VkBufferMemoryBarrier){.sType = VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER,
                                                                  .srcAccessMask = VK_ACCESS_SHADER_WRITE_BIT,
                                                                  .dstAccessMask = VK_ACCESS_TRANSFER_READ_BIT,
                                                                  .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                                                                  .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                                                                  .buffer = x,
                                                                  .size = VK_WHOLE_SIZE},
                                         0, NULL);
                    vkCmdCopyBuffer(cmd, x, dest, 1, &(VkBufferCopy){0, 0, 4});
                    src_stage = VK_PIPELINE_STAGE_TRANSFER_BIT;
                    src_access = VK_ACCESS_TRANSFER_WRITE_BIT;
                }
                if (test->producer == UPLOAD) {
                    /* The late value goes from the buffer into a texel the vertex stage fetches. */
                    vkCmdPipelineBarrier(
                        cmd, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, NULL, 1,
                        &(VkBufferMemoryBarrier){.sType = VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER,
                                                 .srcAccessMask = VK_ACCESS_SHADER_WRITE_BIT,
                                                 .dstAccessMask = VK_ACCESS_TRANSFER_READ_BIT,
                                                 .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                                                 .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                                                 .buffer = x,
                                                 .size = VK_WHOLE_SIZE},
                        1,
                        &(VkImageMemoryBarrier){.sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                                                .dstAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
                                                .oldLayout = VK_IMAGE_LAYOUT_UNDEFINED,
                                                .newLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                                                .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                                                .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                                                .image = upload_tex,
                                                .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}});
                    vkCmdCopyBufferToImage(cmd, x, upload_tex, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1,
                                           &(VkBufferImageCopy){.imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1},
                                                                .imageExtent = {1, 1, 1}});
                    src_stage = VK_PIPELINE_STAGE_TRANSFER_BIT;
                    src_access = VK_ACCESS_TRANSFER_WRITE_BIT;
                }
            }
#define GAP_PASS()                                                                                           \
    do {                                                                                                     \
        const uint32_t idle[3] = {0, 0, 0};                                                                  \
        vkCmdBeginRenderPass(cmd,                                                                            \
                             &(VkRenderPassBeginInfo){.sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,     \
                                                      .renderPass = tex_pass,                                \
                                                      .framebuffer = gap_fb,                                 \
                                                      .renderArea = {{0, 0}, {1, 1}},                        \
                                                      .clearValueCount = 1,                                  \
                                                      .pClearValues = &clear},                               \
                             VK_SUBPASS_CONTENTS_INLINE);                                                    \
        vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, producer_pipeline);                          \
        vkCmdPushConstants(cmd, gfx_layout, VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT, 0,    \
                           12, idle);                                                                        \
        vkCmdDraw(cmd, 3, 1, 0, 0);                                                                          \
        vkCmdEndRenderPass(cmd);                                                                             \
    } while (0)
            if (test->image_after) {
                const uint32_t idle[3] = {0, 0, 0};
                vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, 0, 0,
                                     NULL, 0, NULL, 1,
                                     &(VkImageMemoryBarrier){.sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                                                             .dstAccessMask = VK_ACCESS_SHADER_WRITE_BIT,
                                                             .oldLayout = VK_IMAGE_LAYOUT_UNDEFINED,
                                                             .newLayout = VK_IMAGE_LAYOUT_GENERAL,
                                                             .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                                                             .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                                                             .image = tex,
                                                             .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}});
                vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, image_compute);
                vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, image_layout, 0, 1, &image_set, 0, NULL);
                vkCmdPushConstants(cmd, image_layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, 12, idle);
                vkCmdDispatch(cmd, 1, 1, 1);
            }
            if (test->gap)
                GAP_PASS();

            /* The dependency the specification asks for, on one side of the split. */
            if (test->split == 2) {
                CHECK(vkEndCommandBuffer(cmd));
                cmd = cmds[1];
                CHECK(vkBeginCommandBuffer(cmd,
                                           &(VkCommandBufferBeginInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO}));
            }
            if (test->producer == RENDER || test->producer == IMAGE || test->producer == UPLOAD) {
                vkCmdPipelineBarrier(cmd, src_stage, VK_PIPELINE_STAGE_VERTEX_SHADER_BIT, 0, 0, NULL, 0, NULL, 1,
                                     &(VkImageMemoryBarrier){.sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                                                             .srcAccessMask = src_access,
                                                             .dstAccessMask = VK_ACCESS_SHADER_READ_BIT,
                                                             .oldLayout = test->producer == IMAGE
                                                                              ? VK_IMAGE_LAYOUT_GENERAL
                                                                              : test->producer == UPLOAD
                                                                                  ? VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL
                                                                                  : VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
                                                             .newLayout = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
                                                             .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                                                             .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                                                             .image = test->producer == UPLOAD ? upload_tex : tex,
                                                             .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}});
            } else if (test->producer != SPIN_ONLY) {
                vkCmdPipelineBarrier(cmd, src_stage,
                                     test->indirect        ? VK_PIPELINE_STAGE_DRAW_INDIRECT_BIT
                                     : test->overwrite    ? VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT
                                     : test->vs_mode == 1 ? VK_PIPELINE_STAGE_VERTEX_INPUT_BIT
                                                          : VK_PIPELINE_STAGE_VERTEX_SHADER_BIT,
                                     0, 0, NULL, 1,
                                     &(VkBufferMemoryBarrier){.sType = VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER,
                                                              .srcAccessMask = src_access,
                                                              .dstAccessMask = test->indirect ? VK_ACCESS_INDIRECT_COMMAND_READ_BIT
                                                                               : test->vs_mode == 1
                                                                                   ? VK_ACCESS_VERTEX_ATTRIBUTE_READ_BIT
                                                                                   : VK_ACCESS_SHADER_READ_BIT,
                                                              .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                                                              .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                                                              .buffer = dest,
                                                              .size = VK_WHOLE_SIZE},
                                     0, NULL);
            }
            if (test->split == 1) {
                CHECK(vkEndCommandBuffer(cmd));
                cmd = cmds[1];
                CHECK(vkBeginCommandBuffer(cmd,
                                           &(VkCommandBufferBeginInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO}));
            }

            if (test->gap_after)
                GAP_PASS();

            /* Consumer. */
            vkCmdBeginRenderPass(cmd,
                                 &(VkRenderPassBeginInfo){.sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
                                                          .renderPass = main_pass,
                                                          .framebuffer = main_fb,
                                                          .renderArea = {{0, 0}, {W, H}},
                                                          .clearValueCount = 1,
                                                          .pClearValues = &clear},
                                 VK_SUBPASS_CONTENTS_INLINE);
            vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, consumers[test->vs_mode]);
            vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, gfx_layout, 0, 1, test->producer == UPLOAD ? &gfx_upload_set : &gfx_set, 0, NULL);
            vkCmdPushConstants(cmd, gfx_layout, VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT, 0, 12, push);
            if (test->vs_mode == 1)
                vkCmdBindVertexBuffers(cmd, 0, 1, &dest, &(VkDeviceSize){0});
            if (test->vs_mode == 4) {
                vkCmdBindVertexBuffers(cmd, 0, 1, &fan, &(VkDeviceSize){0});
                if (test->indexed) {
                    vkCmdBindIndexBuffer(cmd, indices, 0, VK_INDEX_TYPE_UINT16);
                    vkCmdDrawIndexed(cmd, 4, 1, (i & 1) * 4, 0, 0);
                } else {
                    vkCmdDraw(cmd, 4, 1, (i & 1) * 4, 0);
                }
            } else if (test->indirect) {
                vkCmdDrawIndirect(cmd, dest, 0, 1, 16);
            } else {
                vkCmdDraw(cmd, 3, 1, 0, 0);
            }
            vkCmdEndRenderPass(cmd);
            if (test->overwrite) {
                /* The pass above reads `dest` late; this copy must not land first. */
                x_map[0] = value + 7777;
                if (test->gap_after)
                    GAP_PASS();
                vkCmdCopyBuffer(cmd, x, dest, 1, &(VkBufferCopy){0, 0, 4});
                /* Keep the copy alone in its encoder: the readback below must wait
                 * for rendering, and that wait may be applied to the whole encoder. */
                GAP_PASS();
            }
            vkCmdCopyImageToBuffer(cmd, color, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, readback, 1,
                                   &(VkBufferImageCopy){.imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1},
                                                        .imageExtent = {W, H, 1}});
            CHECK(vkEndCommandBuffer(cmd));
            CHECK(vkQueueSubmit(queue, 1,
                                &(VkSubmitInfo){.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
                                                .commandBufferCount = test->split ? 2 : 1,
                                                .pCommandBuffers = cmds},
                                fence));
            if (vkWaitForFences(dev, 1, &fence, VK_TRUE, 10000000000ull) != VK_SUCCESS) {
                fprintf(stderr, "%s: iteration %d did not finish within 10 s\n", test->name, i);
                _exit(3);
            }
            CHECK(vkResetFences(dev, 1, &fence));

            /* The drawn half shows the value; for the fan case the other half stays clear. */
            const uint8_t *left = pixels + (32 * W + 16) * 4, *right = pixels + (32 * W + 48) * 4;
            const uint8_t *drawn = test->vs_mode == 4 && (i & 1) ? right : left;
            const uint8_t *other = drawn == left ? right : left;
            const uint32_t seen = drawn[0] | (drawn[1] << 8);
            int bad = seen != value;
            if (test->vs_mode == 4)
                bad |= other[0] || other[1] || other[2];
            else
                bad |= (uint32_t)(other[0] | (other[1] << 8)) != value;
            if (bad) {
                if (!mismatches) {
                    first_bad = i;
                    bad_expected = value;
                    bad_seen = seen;
                }
                mismatches++;
            }
        }
        failed |= mismatches != 0;
        printf("{\"case\":\"%s\",\"driver\":\"%s\",\"iterations\":%d,\"mismatches\":%d,\"first_bad\":%d,"
               "\"expected\":%u,\"seen\":%u,\"ms_per_iteration\":%.2f}\n",
               test->name, drv.driverName, iterations, mismatches, first_bad, bad_expected, bad_seen,
               (now_ms() - start) / iterations);
        fflush(stdout);
    }
    return failed;
}
