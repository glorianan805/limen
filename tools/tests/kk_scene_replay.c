/* Native Vulkan replay of whole captured Outskirts render passes.
 *
 * Reads the capture written by the vertex-fetch study (draws.tsv, bN.bin and
 * the original vertex SPIR-V) and replays every draw of the selected passes in
 * the captured order: one pipeline per vertex shader and vertex layout, the
 * captured vertex, index and descriptor bindings, and the captured 16-byte
 * push constants. The fragment stage is the supplied module (normally an empty
 * shader), so this prices vertex shading, tiling and depth rasterisation.
 *
 * Run in the capture directory:
 *   kk_scene_replay PASSES FRAMES FRAGMENT.spv [REPEAT] [readback.bin]
 * PASSES is a comma-separated list of captured pass numbers (1 = depth
 * prepass, 11 = opaque). REPEAT renders that pass list several times per
 * frame, each in its own render pass. Two frames stay in flight so the GPU is
 * never idle; the reported frame time is then GPU-limited.
 *
 * Environment: REPLAY_CULL=none|back|front, REPLAY_FIXED_PUSH=1 (push once per
 * pipeline bind), REPLAY_SERIAL=1 (wait for each frame before recording the
 * next), REPLAY_ONLY=SHA / REPLAY_SKIP=SHA (keep or drop one vertex shader's
 * draws, by SHA-256 prefix).
 */
#include <vulkan/vulkan.h>
#include <mach/mach_time.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>

#define CHECK(x)                                                              \
    do {                                                                      \
        VkResult r_ = (x);                                                    \
        if (r_) {                                                             \
            fprintf(stderr, "%s = %d (line %d)\n", #x, r_, __LINE__);         \
            exit(1);                                                          \
        }                                                                     \
    } while (0)

#define MAX_ATTR 16
#define MAX_BUF 4096

static VkPhysicalDevice phys;
static VkDevice dev;

static double now_ms(void) {
    static mach_timebase_info_data_t tb;
    if (!tb.denom)
        mach_timebase_info(&tb);
    return (double)mach_absolute_time() * tb.numer / tb.denom / 1e6;
}

static double cpu_ms(void) {
    struct rusage u;
    getrusage(RUSAGE_SELF, &u);
    return (u.ru_utime.tv_sec + u.ru_stime.tv_sec) * 1000.0 +
           (u.ru_utime.tv_usec + u.ru_stime.tv_usec) / 1000.0;
}

static uint32_t memory_type(uint32_t bits, VkMemoryPropertyFlags want) {
    VkPhysicalDeviceMemoryProperties mp;
    vkGetPhysicalDeviceMemoryProperties(phys, &mp);
    for (uint32_t i = 0; i < mp.memoryTypeCount; i++)
        if ((bits & (1u << i)) && (mp.memoryTypes[i].propertyFlags & want) == want)
            return i;
    fprintf(stderr, "no memory type\n");
    exit(1);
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
    return b;
}

static void *read_file(const char *path, size_t *size) {
    FILE *f = fopen(path, "rb");
    if (!f) {
        perror(path);
        exit(2);
    }
    fseek(f, 0, SEEK_END);
    *size = ftell(f);
    fseek(f, 0, SEEK_SET);
    void *data = malloc(*size ? *size : 1);
    if (fread(data, 1, *size, f) != *size) {
        perror(path);
        exit(2);
    }
    fclose(f);
    return data;
}

struct Attr {
    uint32_t loc, bind, buf, aoff, stride, fmt, rate;
    uint64_t off;
};
struct Desc {
    uint32_t buf;
    uint64_t offset, range;
};
struct Draw {
    char sha[65];
    uint32_t pass, count, inst, first, base_inst, ib, itype, nattr;
    int32_t base;
    uint64_t ioff;
    struct Attr attr[MAX_ATTR];
    struct Desc desc[4];
    uint8_t push[16];
    unsigned pipeline, set;
};
struct Pipe {
    char sha[65];
    uint32_t nattr;
    struct Attr attr[MAX_ATTR];
    VkPipeline pipeline;
    uint32_t nbind, binds[MAX_ATTR];
};

static int same_layout(const struct Pipe *p, const struct Draw *d) {
    if (strcmp(p->sha, d->sha) || p->nattr != d->nattr)
        return 0;
    for (uint32_t i = 0; i < d->nattr; i++) {
        const struct Attr *a = &p->attr[i], *b = &d->attr[i];
        if (a->loc != b->loc || a->bind != b->bind || a->aoff != b->aoff || a->stride != b->stride ||
            a->fmt != b->fmt || a->rate != b->rate)
            return 0;
    }
    return 1;
}

int main(int argc, char **argv) {
    if (argc < 4) {
        fprintf(stderr, "usage: kk_scene_replay PASSES FRAMES FRAGMENT.spv [REPEAT] [readback.bin]\n");
        return 2;
    }
    int frames = atoi(argv[2]), repeat = argc > 4 ? atoi(argv[4]) : 1;
    if (frames < 4 || repeat < 1)
        return 2;
    uint32_t want[16], nwant = 0;
    char *list = strdup(argv[1]);
    for (char *t = strtok(list, ","); t && nwant < 16; t = strtok(NULL, ","))
        want[nwant++] = atoi(t);
    const char *cull_name = getenv("REPLAY_CULL");
    VkCullModeFlags cull = cull_name && !strcmp(cull_name, "back")    ? VK_CULL_MODE_BACK_BIT
                           : cull_name && !strcmp(cull_name, "front") ? VK_CULL_MODE_FRONT_BIT
                                                                      : VK_CULL_MODE_NONE;
    const int fixed_push = getenv("REPLAY_FIXED_PUSH") != NULL, serial = getenv("REPLAY_SERIAL") != NULL;
    /* REPLAY_ONLY / REPLAY_SKIP: keep or drop the draws of one vertex shader (SHA-256 prefix). */
    const char *only = getenv("REPLAY_ONLY"), *skip = getenv("REPLAY_SKIP");
    /* REPLAY_NO_FS=1: depth-only pipelines without a fragment stage. */
    const int no_fs = getenv("REPLAY_NO_FS") != NULL;
    /* REPLAY_VS=FILE: use this vertex module for every pipeline. */
    const char *vs_override = getenv("REPLAY_VS");
    /* REPLAY_MAX_INST=N clamps instance counts; REPLAY_MIN_INST=N drops draws with fewer instances. */
    const uint32_t max_inst = getenv("REPLAY_MAX_INST") ? atoi(getenv("REPLAY_MAX_INST")) : 0;
    const uint32_t min_inst = getenv("REPLAY_MIN_INST") ? atoi(getenv("REPLAY_MIN_INST")) : 0;
    /* REPLAY_MAX_COUNT=N clamps each draw's index count, leaving per-draw cost. */
    const uint32_t max_count = getenv("REPLAY_MAX_COUNT") ? atoi(getenv("REPLAY_MAX_COUNT")) : 0;

    /* Captured draws. */
    size_t tsv_size;
    char *tsv = read_file("draws.tsv", &tsv_size);
    tsv = realloc(tsv, tsv_size + 1);
    tsv[tsv_size] = 0;
    struct Draw *draws = NULL;
    size_t ndraw = 0, cap = 0;
    for (char *save, *line = strtok_r(tsv, "\n", &save); line; line = strtok_r(NULL, "\n", &save)) {
        struct Draw d = {0};
        char *s2, *tok = strtok_r(line, " \t", &s2);
        if (!tok || strlen(tok) != 64)
            continue;
        strcpy(d.sha, tok);
#define NEXT() strtoull(strtok_r(NULL, " \t", &s2), NULL, 10)
        d.pass = NEXT();
        d.count = NEXT();
        d.inst = NEXT();
        d.first = NEXT();
        d.base = (int32_t)strtoll(strtok_r(NULL, " \t", &s2), NULL, 10);
        d.base_inst = NEXT();
        d.ib = NEXT();
        d.ioff = NEXT();
        d.itype = NEXT();
        d.nattr = NEXT();
        if (d.nattr > MAX_ATTR)
            return 3;
        if (max_inst && d.inst > max_inst)
            d.inst = max_inst;
        if (max_count && d.count > max_count)
            d.count = max_count;
        if (min_inst && d.inst < min_inst)
            d.count = 0;
        for (uint32_t i = 0; i < d.nattr; i++) {
            struct Attr *a = &d.attr[i];
            a->loc = NEXT();
            a->bind = NEXT();
            a->buf = NEXT();
            a->off = NEXT();
            a->aoff = NEXT();
            a->stride = NEXT();
            a->fmt = NEXT();
            a->rate = NEXT();
        }
        for (unsigned i = 0; i < 4; i++) {
            d.desc[i].buf = NEXT();
            d.desc[i].offset = NEXT();
            d.desc[i].range = NEXT();
        }
        const char *hex = strtok_r(NULL, " \t", &s2);
        for (unsigned i = 0; i < 16 && hex && hex[2 * i] && hex[2 * i + 1]; i++) {
            char byte[3] = {hex[2 * i], hex[2 * i + 1], 0};
            d.push[i] = strtoul(byte, NULL, 16);
        }
        int keep = 0;
        for (uint32_t i = 0; i < nwant; i++)
            keep |= want[i] == d.pass;
        if (only && strncmp(d.sha, only, strlen(only)))
            keep = 0;
        if (skip && !strncmp(d.sha, skip, strlen(skip)))
            keep = 0;
        if (!keep || !d.count)
            continue;
        if (ndraw == cap)
            draws = realloc(draws, (cap = cap ? cap * 2 : 1024) * sizeof(*draws));
        draws[ndraw++] = d;
    }
    if (!ndraw) {
        fprintf(stderr, "no draws in the selected passes\n");
        return 3;
    }

    VkInstance inst;
    const char *iext[] = {"VK_KHR_portability_enumeration"};
    CHECK(vkCreateInstance(
        &(VkInstanceCreateInfo){.sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
                                .flags = VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,
                                .pApplicationInfo =
                                    &(VkApplicationInfo){.sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
                                                         .pApplicationName = "kk_scene_replay",
                                                         .apiVersion = VK_API_VERSION_1_2},
                                .enabledExtensionCount = 1,
                                .ppEnabledExtensionNames = iext},
        NULL, &inst));
    uint32_t n = 1;
    vkEnumeratePhysicalDevices(inst, &n, &phys);
    if (!n)
        return 1;
    VkPhysicalDeviceDriverProperties drv = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
    VkPhysicalDeviceProperties2 props = {.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext = &drv};
    vkGetPhysicalDeviceProperties2(phys, &props);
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
                              .pQueueCreateInfos =
                                  &(VkDeviceQueueCreateInfo){.sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
                                                             .queueCount = 1,
                                                             .pQueuePriorities = &prio},
                              .enabledExtensionCount = dext_count,
                              .ppEnabledExtensionNames = dext},
        NULL, &dev));
    VkQueue queue;
    vkGetDeviceQueue(dev, 0, 0, &queue);

    const uint32_t W = 1280, H = 720;
    VkImage image;
    VkImageView view;
    VkDeviceMemory image_mem;
    VkMemoryRequirements req;
    CHECK(vkCreateImage(dev,
                        &(VkImageCreateInfo){.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                                             .imageType = VK_IMAGE_TYPE_2D,
                                             .format = VK_FORMAT_D32_SFLOAT,
                                             .extent = {W, H, 1},
                                             .mipLevels = 1,
                                             .arrayLayers = 1,
                                             .samples = 1,
                                             .usage = VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT |
                                                      VK_IMAGE_USAGE_TRANSFER_SRC_BIT},
                        NULL, &image));
    vkGetImageMemoryRequirements(dev, image, &req);
    CHECK(vkAllocateMemory(dev,
                           &(VkMemoryAllocateInfo){.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                                                   .allocationSize = req.size,
                                                   .memoryTypeIndex = memory_type(req.memoryTypeBits, 0)},
                           NULL, &image_mem));
    CHECK(vkBindImageMemory(dev, image, image_mem, 0));
    CHECK(vkCreateImageView(dev,
                            &(VkImageViewCreateInfo){.sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
                                                     .image = image,
                                                     .viewType = VK_IMAGE_VIEW_TYPE_2D,
                                                     .format = VK_FORMAT_D32_SFLOAT,
                                                     .subresourceRange = {VK_IMAGE_ASPECT_DEPTH_BIT, 0, 1, 0, 1}},
                            NULL, &view));
    VkRenderPass pass;
    CHECK(vkCreateRenderPass(
        dev,
        &(VkRenderPassCreateInfo){
            .sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
            .attachmentCount = 1,
            .pAttachments =
                &(VkAttachmentDescription){.format = VK_FORMAT_D32_SFLOAT,
                                           .samples = 1,
                                           .loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR,
                                           .storeOp = VK_ATTACHMENT_STORE_OP_STORE,
                                           .stencilLoadOp = VK_ATTACHMENT_LOAD_OP_DONT_CARE,
                                           .stencilStoreOp = VK_ATTACHMENT_STORE_OP_DONT_CARE,
                                           .finalLayout = VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL},
            .subpassCount = 1,
            .pSubpasses =
                &(VkSubpassDescription){.pDepthStencilAttachment = &(VkAttachmentReference){
                                            0, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL}}},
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

    /* The four vertex-stage bindings the captured shaders read. */
    VkDescriptorSetLayout layouts[4];
    VkDescriptorSetLayoutBinding set1[] = {{0, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 1, VK_SHADER_STAGE_VERTEX_BIT, NULL},
                                           {2, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_VERTEX_BIT, NULL},
                                           {21, VK_DESCRIPTOR_TYPE_SAMPLER, 1, VK_SHADER_STAGE_VERTEX_BIT, NULL}};
    VkDescriptorSetLayoutBinding set2[] = {{0, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_VERTEX_BIT, NULL}};
    VkDescriptorSetLayoutBinding set3[] = {{0, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 1, VK_SHADER_STAGE_VERTEX_BIT, NULL},
                                           {4, VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE, 1, VK_SHADER_STAGE_VERTEX_BIT, NULL}};
    const VkDescriptorSetLayoutBinding *set_bindings[4] = {NULL, set1, set2, set3};
    const uint32_t set_counts[4] = {0, 3, 1, 2};

    /* Two foliage shaders sample a wind-noise texture per vertex. The capture
     * has no texture contents, so both drivers get the same synthetic noise. */
    const uint32_t NW = 256;
    VkImage noise;
    VkImageView noise_view;
    VkSampler noise_sampler;
    VkDeviceMemory noise_mem;
    void *noise_map;
    VkBuffer noise_staging = make_buffer(NW * NW * 4, VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &noise_map);
    uint32_t seed = 12345;
    for (uint32_t i = 0; i < NW * NW * 4; i++) {
        seed = seed * 1664525u + 1013904223u;
        ((uint8_t *)noise_map)[i] = seed >> 24;
    }
    CHECK(vkCreateImage(dev,
                        &(VkImageCreateInfo){.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                                             .imageType = VK_IMAGE_TYPE_2D,
                                             .format = VK_FORMAT_R8G8B8A8_UNORM,
                                             .extent = {NW, NW, 1},
                                             .mipLevels = 1,
                                             .arrayLayers = 1,
                                             .samples = 1,
                                             .usage = VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT},
                        NULL, &noise));
    vkGetImageMemoryRequirements(dev, noise, &req);
    CHECK(vkAllocateMemory(dev,
                           &(VkMemoryAllocateInfo){.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                                                   .allocationSize = req.size,
                                                   .memoryTypeIndex = memory_type(req.memoryTypeBits, 0)},
                           NULL, &noise_mem));
    CHECK(vkBindImageMemory(dev, noise, noise_mem, 0));
    CHECK(vkCreateImageView(dev,
                            &(VkImageViewCreateInfo){.sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
                                                     .image = noise,
                                                     .viewType = VK_IMAGE_VIEW_TYPE_2D,
                                                     .format = VK_FORMAT_R8G8B8A8_UNORM,
                                                     .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}},
                            NULL, &noise_view));
    CHECK(vkCreateSampler(dev,
                          &(VkSamplerCreateInfo){.sType = VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
                                                 .magFilter = VK_FILTER_LINEAR,
                                                 .minFilter = VK_FILTER_LINEAR,
                                                 .mipmapMode = VK_SAMPLER_MIPMAP_MODE_LINEAR,
                                                 .addressModeU = VK_SAMPLER_ADDRESS_MODE_REPEAT,
                                                 .addressModeV = VK_SAMPLER_ADDRESS_MODE_REPEAT,
                                                 .addressModeW = VK_SAMPLER_ADDRESS_MODE_REPEAT,
                                                 .maxLod = VK_LOD_CLAMP_NONE},
                          NULL, &noise_sampler));
    for (unsigned i = 0; i < 4; i++)
        CHECK(vkCreateDescriptorSetLayout(
            dev,
            &(VkDescriptorSetLayoutCreateInfo){.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
                                               .bindingCount = set_counts[i],
                                               .pBindings = set_bindings[i]},
            NULL, &layouts[i]));
    VkPipelineLayout layout;
    CHECK(vkCreatePipelineLayout(
        dev,
        &(VkPipelineLayoutCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
                                      .setLayoutCount = 4,
                                      .pSetLayouts = layouts,
                                      .pushConstantRangeCount = 1,
                                      .pPushConstantRanges = &(VkPushConstantRange){VK_SHADER_STAGE_VERTEX_BIT, 0, 16}},
        NULL, &layout));

    /* Buffers. */
    static VkBuffer buffers[MAX_BUF];
    static char used[MAX_BUF];
    for (size_t i = 0; i < ndraw; i++) {
        struct Draw *d = &draws[i];
        if (d->ib >= MAX_BUF)
            return 3;
        used[d->ib] = 1;
        for (uint32_t k = 0; k < d->nattr; k++) {
            if (d->attr[k].buf >= MAX_BUF)
                return 3;
            used[d->attr[k].buf] = 1;
        }
        for (unsigned k = 0; k < 4; k++) {
            if (d->desc[k].buf >= MAX_BUF)
                return 3;
            if (d->desc[k].buf)
                used[d->desc[k].buf] = 1;
        }
    }
    size_t buffer_bytes = 0;
    for (unsigned id = 1; id < MAX_BUF; id++) {
        if (!used[id])
            continue;
        char path[64];
        snprintf(path, sizeof(path), "b%u.bin", id);
        size_t size;
        void *data = read_file(path, &size), *mapped;
        buffers[id] = make_buffer(size,
                                  VK_BUFFER_USAGE_VERTEX_BUFFER_BIT | VK_BUFFER_USAGE_INDEX_BUFFER_BIT |
                                      VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT,
                                  &mapped);
        memcpy(mapped, data, size);
        free(data);
        buffer_bytes += size;
    }

    /* Descriptor sets: one group of three per distinct captured binding tuple. */
    struct Desc(*tuples)[4] = malloc(ndraw * sizeof(*tuples));
    size_t ntuple = 0;
    for (size_t i = 0; i < ndraw; i++) {
        size_t t = 0;
        for (; t < ntuple; t++)
            if (!memcmp(tuples[t], draws[i].desc, sizeof(draws[i].desc)))
                break;
        if (t == ntuple)
            memcpy(tuples[ntuple++], draws[i].desc, sizeof(draws[i].desc));
        draws[i].set = t;
    }
    VkDescriptorPool pool;
    VkDescriptorPoolSize sizes[] = {{VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 2 * ntuple},
                                    {VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 2 * ntuple},
                                    {VK_DESCRIPTOR_TYPE_SAMPLER, ntuple},
                                    {VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE, ntuple}};
    CHECK(vkCreateDescriptorPool(dev,
                                 &(VkDescriptorPoolCreateInfo){.sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
                                                               .maxSets = 4 * ntuple,
                                                               .poolSizeCount = 4,
                                                               .pPoolSizes = sizes},
                                 NULL, &pool));
    VkDescriptorSet(*sets)[4] = malloc(ntuple * sizeof(*sets));
    for (size_t i = 0; i < ntuple; i++) {
        CHECK(vkAllocateDescriptorSets(dev,
                                       &(VkDescriptorSetAllocateInfo){
                                           .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
                                           .descriptorPool = pool,
                                           .descriptorSetCount = 4,
                                           .pSetLayouts = layouts},
                                       sets[i]));
        const unsigned set[] = {1, 1, 2, 3}, binding[] = {0, 2, 0, 0};
        for (unsigned j = 0; j < 4; j++) {
            struct Desc d = tuples[i][j];
            if (!d.buf)
                continue;
            VkDescriptorBufferInfo bi = {buffers[d.buf], d.offset, d.range};
            VkWriteDescriptorSet write = {.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                                          .dstSet = sets[i][set[j]],
                                          .dstBinding = binding[j],
                                          .descriptorCount = 1,
                                          .descriptorType = j == 0 || j == 3 ? VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER
                                                                             : VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
                                          .pBufferInfo = &bi};
            vkUpdateDescriptorSets(dev, 1, &write, 0, NULL);
        }
        VkDescriptorImageInfo si = {.sampler = noise_sampler},
                              ii = {.imageView = noise_view, .imageLayout = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
        VkWriteDescriptorSet images[] = {{.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                                          .dstSet = sets[i][1],
                                          .dstBinding = 21,
                                          .descriptorCount = 1,
                                          .descriptorType = VK_DESCRIPTOR_TYPE_SAMPLER,
                                          .pImageInfo = &si},
                                         {.sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
                                          .dstSet = sets[i][3],
                                          .dstBinding = 4,
                                          .descriptorCount = 1,
                                          .descriptorType = VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE,
                                          .pImageInfo = &ii}};
        vkUpdateDescriptorSets(dev, 2, images, 0, NULL);
    }

    /* Pipelines. */
    size_t fs_size;
    uint32_t *fs_code = read_file(argv[3], &fs_size);
    VkShaderModule fs;
    CHECK(vkCreateShaderModule(dev,
                               &(VkShaderModuleCreateInfo){.sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
                                                           .codeSize = fs_size,
                                                           .pCode = fs_code},
                               NULL, &fs));
    struct Pipe *pipes = calloc(ndraw, sizeof(*pipes));
    size_t npipe = 0;
    VkViewport vp = {0, 0, W, H, 0, 1};
    VkRect2D sc = {{0, 0}, {W, H}};
    uint64_t triangles = 0;
    for (size_t i = 0; i < ndraw; i++) {
        struct Draw *d = &draws[i];
        triangles += (uint64_t)d->count * d->inst / 3;
        size_t p = 0;
        for (; p < npipe; p++)
            if (same_layout(&pipes[p], d))
                break;
        d->pipeline = p;
        if (p < npipe)
            continue;
        struct Pipe *pp = &pipes[npipe++];
        strcpy(pp->sha, d->sha);
        pp->nattr = d->nattr;
        memcpy(pp->attr, d->attr, sizeof(d->attr));
        VkVertexInputBindingDescription vbind[MAX_ATTR];
        VkVertexInputAttributeDescription vattr[MAX_ATTR];
        for (uint32_t k = 0; k < d->nattr; k++) {
            const struct Attr *a = &d->attr[k];
            vattr[k] = (VkVertexInputAttributeDescription){a->loc, a->bind, a->fmt, a->aoff};
            uint32_t b = 0;
            for (; b < pp->nbind; b++)
                if (pp->binds[b] == a->bind)
                    break;
            if (b == pp->nbind) {
                pp->binds[pp->nbind] = a->bind;
                vbind[pp->nbind++] = (VkVertexInputBindingDescription){a->bind, a->stride, a->rate};
            }
        }
        char path[1024];
        if (vs_override)
            snprintf(path, sizeof(path), "%s", vs_override);
        else
            snprintf(path, sizeof(path), "%s.spv", d->sha);
        size_t vs_size;
        uint32_t *vs_code = read_file(path, &vs_size);
        VkShaderModule vs;
        CHECK(vkCreateShaderModule(dev,
                                   &(VkShaderModuleCreateInfo){.sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
                                                               .codeSize = vs_size,
                                                               .pCode = vs_code},
                                   NULL, &vs));
        CHECK(vkCreateGraphicsPipelines(
            dev, VK_NULL_HANDLE, 1,
            &(VkGraphicsPipelineCreateInfo){
                .sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
                .stageCount = no_fs ? 1 : 2,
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
                        .vertexBindingDescriptionCount = pp->nbind,
                        .pVertexBindingDescriptions = vbind,
                        .vertexAttributeDescriptionCount = d->nattr,
                        .pVertexAttributeDescriptions = vattr},
                .pInputAssemblyState =
                    &(VkPipelineInputAssemblyStateCreateInfo){
                        .sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
                        .topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST},
                .pViewportState =
                    &(VkPipelineViewportStateCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
                                                         .viewportCount = 1,
                                                         .pViewports = &vp,
                                                         .scissorCount = 1,
                                                         .pScissors = &sc},
                .pRasterizationState =
                    &(VkPipelineRasterizationStateCreateInfo){
                        .sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
                        .polygonMode = VK_POLYGON_MODE_FILL,
                        .cullMode = cull,
                        .frontFace = VK_FRONT_FACE_COUNTER_CLOCKWISE,
                        .lineWidth = 1},
                .pMultisampleState =
                    &(VkPipelineMultisampleStateCreateInfo){
                        .sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, .rasterizationSamples = 1},
                .pDepthStencilState =
                    &(VkPipelineDepthStencilStateCreateInfo){
                        .sType = VK_STRUCTURE_TYPE_PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO,
                        .depthTestEnable = 1,
                        .depthWriteEnable = 1,
                        .depthCompareOp = VK_COMPARE_OP_GREATER_OR_EQUAL},
                .pColorBlendState =
                    &(VkPipelineColorBlendStateCreateInfo){
                        .sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO},
                .layout = layout,
                .renderPass = pass},
            NULL, &pp->pipeline));
        free(vs_code);
    }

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
    VkFence fences[2];
    for (unsigned i = 0; i < 2; i++)
        CHECK(vkCreateFence(dev, &(VkFenceCreateInfo){.sType = VK_STRUCTURE_TYPE_FENCE_CREATE_INFO}, NULL, &fences[i]));
    const size_t image_size = W * H * sizeof(float);
    void *mapped;
    VkBuffer readback = make_buffer(image_size, VK_BUFFER_USAGE_TRANSFER_DST_BIT, &mapped);

    /* Upload the noise texture. */
    CHECK(vkBeginCommandBuffer(cmds[0], &(VkCommandBufferBeginInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO}));
    VkImageMemoryBarrier to_dst = {.sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                                   .dstAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
                                   .oldLayout = VK_IMAGE_LAYOUT_UNDEFINED,
                                   .newLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                                   .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                                   .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                                   .image = noise,
                                   .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
    vkCmdPipelineBarrier(cmds[0], VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, NULL, 0,
                         NULL, 1, &to_dst);
    vkCmdCopyBufferToImage(cmds[0], noise_staging, noise, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1,
                           &(VkBufferImageCopy){.imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1},
                                                .imageExtent = {NW, NW, 1}});
    VkImageMemoryBarrier to_read = to_dst;
    to_read.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT;
    to_read.dstAccessMask = VK_ACCESS_SHADER_READ_BIT;
    to_read.oldLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;
    to_read.newLayout = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL;
    vkCmdPipelineBarrier(cmds[0], VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_VERTEX_SHADER_BIT, 0, 0, NULL, 0,
                         NULL, 1, &to_read);
    CHECK(vkEndCommandBuffer(cmds[0]));
    CHECK(vkQueueSubmit(queue, 1,
                        &(VkSubmitInfo){.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
                                        .commandBufferCount = 1,
                                        .pCommandBuffers = &cmds[0]},
                        fences[0]));
    CHECK(vkWaitForFences(dev, 1, &fences[0], VK_TRUE, UINT64_MAX));
    CHECK(vkResetFences(dev, 1, &fences[0]));

    const int warm = frames / 3;
    double wall_begin = 0, cpu_begin = 0, record = 0;
    int pending[2] = {0, 0};
    for (int frame = 0; frame < frames; frame++) {
        const unsigned slot = frame & 1;
        if (pending[slot]) {
            CHECK(vkWaitForFences(dev, 1, &fences[slot], VK_TRUE, UINT64_MAX));
            CHECK(vkResetFences(dev, 1, &fences[slot]));
            pending[slot] = 0;
        }
        if (frame == warm) {
            /* Start the scored interval with one frame still queued. */
            wall_begin = now_ms();
            cpu_begin = cpu_ms();
        }
        VkCommandBuffer cmd = cmds[slot];
        const double record_start = now_ms();
        CHECK(vkBeginCommandBuffer(cmd, &(VkCommandBufferBeginInfo){.sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO}));
        for (int r = 0; r < repeat; r++) {
            VkClearValue clear = {0};
            vkCmdBeginRenderPass(cmd,
                                 &(VkRenderPassBeginInfo){.sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
                                                          .renderPass = pass,
                                                          .framebuffer = fb,
                                                          .renderArea = sc,
                                                          .clearValueCount = 1,
                                                          .pClearValues = &clear},
                                 VK_SUBPASS_CONTENTS_INLINE);
            const struct Draw *last = NULL;
            for (size_t j = 0; j < ndraw; j++) {
                const struct Draw *d = &draws[j];
                const struct Pipe *pp = &pipes[d->pipeline];
                const int new_pipe = !last || last->pipeline != d->pipeline;
                if (new_pipe)
                    vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pp->pipeline);
                if (!last || last->set != d->set) {
                    for (unsigned k = 1; k < 4; k++) {
                        const unsigned first = k == 1 ? 0 : k, count = k == 1 ? 2 : 1;
                        if (last && !memcmp(&last->desc[first], &d->desc[first], count * sizeof(struct Desc)))
                            continue;
                        vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, k, 1, &sets[d->set][k],
                                                0, NULL);
                    }
                }
                for (uint32_t b = 0; b < pp->nbind; b++) {
                    const struct Attr *a = NULL, *prev = NULL;
                    for (uint32_t k = 0; k < d->nattr; k++)
                        if (d->attr[k].bind == pp->binds[b])
                            a = &d->attr[k];
                    if (last && !new_pipe)
                        for (uint32_t k = 0; k < last->nattr; k++)
                            if (last->attr[k].bind == pp->binds[b])
                                prev = &last->attr[k];
                    if (prev && prev->buf == a->buf && prev->off == a->off)
                        continue;
                    VkDeviceSize off = a->off;
                    vkCmdBindVertexBuffers(cmd, pp->binds[b], 1, &buffers[a->buf], &off);
                }
                if (!last || last->ib != d->ib || last->ioff != d->ioff || last->itype != d->itype)
                    vkCmdBindIndexBuffer(cmd, buffers[d->ib], d->ioff, d->itype);
                if (!fixed_push || new_pipe)
                    vkCmdPushConstants(cmd, layout, VK_SHADER_STAGE_VERTEX_BIT, 0, 16, d->push);
                vkCmdDrawIndexed(cmd, d->count, d->inst, d->first, d->base, d->base_inst);
                last = d;
            }
            vkCmdEndRenderPass(cmd);
        }
        if (frame == frames - 1 && argc > 5) {
            VkImageMemoryBarrier barrier = {.sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                                            .srcAccessMask = VK_ACCESS_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT,
                                            .dstAccessMask = VK_ACCESS_TRANSFER_READ_BIT,
                                            .oldLayout = VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
                                            .newLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                                            .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                                            .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                                            .image = image,
                                            .subresourceRange = {VK_IMAGE_ASPECT_DEPTH_BIT, 0, 1, 0, 1}};
            vkCmdPipelineBarrier(cmd,
                                 VK_PIPELINE_STAGE_EARLY_FRAGMENT_TESTS_BIT | VK_PIPELINE_STAGE_LATE_FRAGMENT_TESTS_BIT,
                                 VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, NULL, 0, NULL, 1, &barrier);
            vkCmdCopyImageToBuffer(cmd, image, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, readback, 1,
                                   &(VkBufferImageCopy){.imageSubresource = {VK_IMAGE_ASPECT_DEPTH_BIT, 0, 0, 1},
                                                        .imageExtent = {W, H, 1}});
        }
        CHECK(vkEndCommandBuffer(cmd));
        if (frame >= warm)
            record += now_ms() - record_start;
        CHECK(vkQueueSubmit(queue, 1,
                            &(VkSubmitInfo){.sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
                                            .commandBufferCount = 1,
                                            .pCommandBuffers = &cmd},
                            fences[slot]));
        pending[slot] = 1;
        if (serial) {
            CHECK(vkWaitForFences(dev, 1, &fences[slot], VK_TRUE, UINT64_MAX));
            CHECK(vkResetFences(dev, 1, &fences[slot]));
            pending[slot] = 0;
        }
    }
    for (unsigned slot = 0; slot < 2; slot++)
        if (pending[slot])
            CHECK(vkWaitForFences(dev, 1, &fences[slot], VK_TRUE, UINT64_MAX));
    const double wall = now_ms() - wall_begin, cpu = cpu_ms() - cpu_begin;
    const int scored = frames - warm;
    if (argc > 5) {
        FILE *f = fopen(argv[5], "wb");
        if (!f || fwrite(mapped, 1, image_size, f) != image_size || fclose(f))
            return 1;
    }
    printf("{\"driver\":\"%s\",\"passes\":\"%s\",\"repeat\":%d,\"draws\":%zu,\"triangles\":%llu,\"pipelines\":%zu,"
           "\"descriptor_groups\":%zu,\"buffer_bytes\":%zu,\"frames\":%d,\"frame_ms\":%.4f,\"record_ms\":%.4f,"
           "\"cpu_ms\":%.4f}\n",
           drv.driverName, argv[1], repeat, ndraw * repeat, (unsigned long long)triangles * repeat, npipe, ntuple,
           buffer_bytes, scored, wall / scored, record / scored, cpu / scored);
    return 0;
}
