/* Graphics cost suite: one controlled workload per case, on any Vulkan driver.
 *
 *   gfxsuite SPV_DIR CASE [frames]      prints one JSON line
 *   gfxsuite SPV_DIR list               prints the case names
 *
 * Every case renders offscreen. A frame is: record one command buffer, submit
 * it, wait for its fence. The JSON gives the median record, submit and wait
 * times, the median frame time and the process CPU time per frame (all
 * threads, so driver worker threads count). Each case varies one thing, so a
 * difference between two drivers points at one piece of driver code.
 * Version 2: initialized attachments, explicit dependencies, optional GPU
 * progress timestamps and an untimed output checksum. --validate renders
 * visible diagnostic geometry; it is never a performance sample.
 * Assisted-by: LLM. */
#include <vulkan/vulkan.h>
#include <time.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <stdint.h>
#include <inttypes.h>
#include <stdbool.h>
#include <math.h>

#define CHECK(x) do { VkResult r_ = (x); if (r_) { fprintf(stderr, "%s = %d (line %d)\n", #x, r_, __LINE__); exit(1); } } while (0)
#define ST(x) .sType = VK_STRUCTURE_TYPE_##x

static VkPhysicalDevice phys;
static VkDevice dev;
static VkQueue queue;
static const char *spv_dir;
static uint32_t queue_family, work_scale = 1, validation_epoch;
static bool validation, timestamps, first_pass_stamped;
static const char *readback_dir;
static VkQueryPool queries;
static double timestamp_period;
static uint32_t timestamp_bits;
static uint32_t warmup_ms = 750;
static VkBuffer live_buffers[32];
static VkDeviceMemory live_buffer_memory[32];
static uint32_t buffer_count;
static VkShaderModule live_shaders[8];
static uint32_t shader_count;

static void end_pass(VkCommandBuffer cmd) {
   /* These are pipeline-progress markers, not additive shader durations.
    * Writing them can affect overlap, so the runner keeps this opt-in. */
   if (timestamps && !first_pass_stamped) {
      vkCmdWriteTimestamp(cmd, VK_PIPELINE_STAGE_VERTEX_SHADER_BIT, queries, 1);
      vkCmdWriteTimestamp(cmd, VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT, queries, 2);
      first_pass_stamped = true;
   }
   vkCmdEndRenderPass(cmd);
}

static double now_ms(void) {
   struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t);
   return 1000.0 * t.tv_sec + t.tv_nsec / 1e6;
}

static double cpu_ms(void) {
   struct rusage u; getrusage(RUSAGE_SELF, &u);
   return 1000.0 * (u.ru_utime.tv_sec + u.ru_stime.tv_sec) + (u.ru_utime.tv_usec + u.ru_stime.tv_usec) / 1000.0;
}

static uint32_t memory_type(uint32_t bits, VkMemoryPropertyFlags want) {
   VkPhysicalDeviceMemoryProperties mp;
   vkGetPhysicalDeviceMemoryProperties(phys, &mp);
   for (uint32_t i = 0; i < mp.memoryTypeCount; i++)
      if ((bits & (1u << i)) && (mp.memoryTypes[i].propertyFlags & want) == want) return i;
   fprintf(stderr, "no memory type\n"); exit(1);
}

static VkBuffer buffer(VkDeviceSize size, VkBufferUsageFlags usage, void **map) {
   VkBuffer b; VkDeviceMemory m; VkMemoryRequirements req;
   CHECK(vkCreateBuffer(dev, &(VkBufferCreateInfo){ST(BUFFER_CREATE_INFO), .size = size, .usage = usage}, NULL, &b));
   vkGetBufferMemoryRequirements(dev, b, &req);
   CHECK(vkAllocateMemory(dev, &(VkMemoryAllocateInfo){ST(MEMORY_ALLOCATE_INFO), .allocationSize = req.size,
      .memoryTypeIndex = memory_type(req.memoryTypeBits,
         VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)}, NULL, &m));
   CHECK(vkBindBufferMemory(dev, b, m, 0));
   CHECK(vkMapMemory(dev, m, 0, size, 0, map));
   memset(*map, 0, size);
   if (buffer_count == 32) abort();
   live_buffers[buffer_count] = b;
   live_buffer_memory[buffer_count++] = m;
   return b;
}

struct image { VkImage image; VkImageView view; VkDeviceMemory memory; VkFormat format; uint32_t w, h; VkImageAspectFlags aspect; };

static struct image image(VkFormat format, uint32_t w, uint32_t h, VkImageUsageFlags usage) {
   struct image i = {.format = format, .w = w, .h = h,
      .aspect = format == VK_FORMAT_D32_SFLOAT ? VK_IMAGE_ASPECT_DEPTH_BIT : VK_IMAGE_ASPECT_COLOR_BIT};
   VkDeviceMemory m; VkMemoryRequirements req;
   CHECK(vkCreateImage(dev, &(VkImageCreateInfo){ST(IMAGE_CREATE_INFO), .imageType = VK_IMAGE_TYPE_2D,
      .format = format, .extent = {w, h, 1}, .mipLevels = 1, .arrayLayers = 1, .samples = 1, .usage = usage},
      NULL, &i.image));
   vkGetImageMemoryRequirements(dev, i.image, &req);
   CHECK(vkAllocateMemory(dev, &(VkMemoryAllocateInfo){ST(MEMORY_ALLOCATE_INFO), .allocationSize = req.size,
      .memoryTypeIndex = memory_type(req.memoryTypeBits, 0)}, NULL, &m));
   CHECK(vkBindImageMemory(dev, i.image, m, 0));
   i.memory = m;
   CHECK(vkCreateImageView(dev, &(VkImageViewCreateInfo){ST(IMAGE_VIEW_CREATE_INFO), .image = i.image,
      .viewType = VK_IMAGE_VIEW_TYPE_2D, .format = format, .subresourceRange = {i.aspect, 0, 1, 0, 1}}, NULL, &i.view));
   return i;
}

static VkShaderModule shader(const char *name) {
   char path[1024]; snprintf(path, sizeof(path), "%s/%s.spv", spv_dir, name);
   FILE *f = fopen(path, "rb"); if (!f) { perror(path); exit(2); }
   fseek(f, 0, SEEK_END); long size = ftell(f); rewind(f);
   uint32_t *code = malloc(size); if (fread(code, 1, size, f) != (size_t)size) exit(2); fclose(f);
   VkShaderModule m;
   CHECK(vkCreateShaderModule(dev, &(VkShaderModuleCreateInfo){ST(SHADER_MODULE_CREATE_INFO),
      .codeSize = size, .pCode = code}, NULL, &m));
   free(code);
   if (shader_count == 8) abort();
   live_shaders[shader_count++] = m;
   return m;
}

static void transition(VkCommandBuffer cmd, struct image *i, VkImageLayout from, VkImageLayout to) {
   vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, 0, 0, NULL, 0, NULL,
      1, &(VkImageMemoryBarrier){ST(IMAGE_MEMORY_BARRIER), .srcAccessMask = VK_ACCESS_MEMORY_WRITE_BIT,
         .dstAccessMask = VK_ACCESS_MEMORY_READ_BIT | VK_ACCESS_MEMORY_WRITE_BIT, .oldLayout = from, .newLayout = to,
         .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED, .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
         .image = i->image, .subresourceRange = {i->aspect, 0, 1, 0, 1}});
}

static VkRenderPass render_pass(VkFormat color, VkAttachmentLoadOp load) {
   VkAttachmentDescription a[2]; uint32_t n = 0;
   if (color)
      a[n++] = (VkAttachmentDescription){.format = color, .samples = 1, .loadOp = load,
         .storeOp = VK_ATTACHMENT_STORE_OP_STORE, .stencilLoadOp = VK_ATTACHMENT_LOAD_OP_DONT_CARE,
         .stencilStoreOp = VK_ATTACHMENT_STORE_OP_DONT_CARE,
         .initialLayout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL, .finalLayout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};
   a[n++] = (VkAttachmentDescription){.format = VK_FORMAT_D32_SFLOAT, .samples = 1, .loadOp = load,
      .storeOp = VK_ATTACHMENT_STORE_OP_STORE, .stencilLoadOp = VK_ATTACHMENT_LOAD_OP_DONT_CARE,
      .stencilStoreOp = VK_ATTACHMENT_STORE_OP_DONT_CARE,
      .initialLayout = VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
      .finalLayout = VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL};
   VkAttachmentReference cref = {0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};
   VkAttachmentReference dref = {n - 1, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL};
   VkSubpassDependency dep = {
      .srcSubpass = VK_SUBPASS_EXTERNAL, .dstSubpass = 0,
      .srcStageMask = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT |
         VK_PIPELINE_STAGE_EARLY_FRAGMENT_TESTS_BIT | VK_PIPELINE_STAGE_LATE_FRAGMENT_TESTS_BIT,
      .dstStageMask = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT |
         VK_PIPELINE_STAGE_EARLY_FRAGMENT_TESTS_BIT | VK_PIPELINE_STAGE_LATE_FRAGMENT_TESTS_BIT,
      .srcAccessMask = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT | VK_ACCESS_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT,
      .dstAccessMask = VK_ACCESS_COLOR_ATTACHMENT_READ_BIT | VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT |
         VK_ACCESS_DEPTH_STENCIL_ATTACHMENT_READ_BIT | VK_ACCESS_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT,
      .dependencyFlags = VK_DEPENDENCY_BY_REGION_BIT};
   VkRenderPass pass;
   CHECK(vkCreateRenderPass(dev, &(VkRenderPassCreateInfo){ST(RENDER_PASS_CREATE_INFO), .attachmentCount = n,
      .pAttachments = a, .dependencyCount = 1, .pDependencies = &dep, .subpassCount = 1, .pSubpasses = &(VkSubpassDescription){
         .pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS, .colorAttachmentCount = color ? 1 : 0,
         .pColorAttachments = &cref, .pDepthStencilAttachment = &dref}}, NULL, &pass));
   return pass;
}

static VkFramebuffer framebuffer(VkRenderPass pass, struct image *color, struct image *depth) {
   VkImageView v[2]; uint32_t n = 0;
   if (color) v[n++] = color->view;
   v[n++] = depth->view;
   VkFramebuffer fb;
   CHECK(vkCreateFramebuffer(dev, &(VkFramebufferCreateInfo){ST(FRAMEBUFFER_CREATE_INFO), .renderPass = pass,
      .attachmentCount = n, .pAttachments = v, .width = depth->w, .height = depth->h, .layers = 1}, NULL, &fb));
   return fb;
}

static VkPipeline graphics(VkPipelineLayout layout, VkRenderPass pass, VkShaderModule vs, VkShaderModule fs,
                           VkCullModeFlags cull) {
   VkPipelineShaderStageCreateInfo stages[2] = {
      {ST(PIPELINE_SHADER_STAGE_CREATE_INFO), .stage = VK_SHADER_STAGE_VERTEX_BIT, .module = vs, .pName = "main"},
      {ST(PIPELINE_SHADER_STAGE_CREATE_INFO), .stage = VK_SHADER_STAGE_FRAGMENT_BIT, .module = fs, .pName = "main"}};
   VkVertexInputAttributeDescription attrs[3] = {
      {0, 0, VK_FORMAT_R32G32B32_SFLOAT, 0}, {1, 0, VK_FORMAT_R32G32B32_SFLOAT, 12}, {2, 0, VK_FORMAT_R32G32_SFLOAT, 24}};
   VkDynamicState dyn[2] = {VK_DYNAMIC_STATE_VIEWPORT, VK_DYNAMIC_STATE_SCISSOR};
   VkPipeline p;
   CHECK(vkCreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1, &(VkGraphicsPipelineCreateInfo){
      ST(GRAPHICS_PIPELINE_CREATE_INFO), .stageCount = fs ? 2 : 1, .pStages = stages,
      .pVertexInputState = &(VkPipelineVertexInputStateCreateInfo){ST(PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO),
         .vertexBindingDescriptionCount = 1,
         .pVertexBindingDescriptions = &(VkVertexInputBindingDescription){0, 32, VK_VERTEX_INPUT_RATE_VERTEX},
         .vertexAttributeDescriptionCount = 3, .pVertexAttributeDescriptions = attrs},
      .pInputAssemblyState = &(VkPipelineInputAssemblyStateCreateInfo){ST(PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO),
         .topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST},
      .pViewportState = &(VkPipelineViewportStateCreateInfo){ST(PIPELINE_VIEWPORT_STATE_CREATE_INFO),
         .viewportCount = 1, .scissorCount = 1},
      .pRasterizationState = &(VkPipelineRasterizationStateCreateInfo){ST(PIPELINE_RASTERIZATION_STATE_CREATE_INFO),
         .polygonMode = VK_POLYGON_MODE_FILL, .cullMode = cull, .frontFace = VK_FRONT_FACE_COUNTER_CLOCKWISE, .lineWidth = 1},
      .pMultisampleState = &(VkPipelineMultisampleStateCreateInfo){ST(PIPELINE_MULTISAMPLE_STATE_CREATE_INFO),
         .rasterizationSamples = 1},
      .pDepthStencilState = &(VkPipelineDepthStencilStateCreateInfo){ST(PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO),
         .depthTestEnable = 1, .depthWriteEnable = 1, .depthCompareOp = VK_COMPARE_OP_LESS_OR_EQUAL},
      .pColorBlendState = &(VkPipelineColorBlendStateCreateInfo){ST(PIPELINE_COLOR_BLEND_STATE_CREATE_INFO),
         .attachmentCount = fs ? 1 : 0, .pAttachments = &(VkPipelineColorBlendAttachmentState){.colorWriteMask = 0xf}},
      .pDynamicState = &(VkPipelineDynamicStateCreateInfo){ST(PIPELINE_DYNAMIC_STATE_CREATE_INFO),
         .dynamicStateCount = 2, .pDynamicStates = dyn},
      .layout = layout, .renderPass = pass}, NULL, &p));
   return p;
}

/* Scene resources shared by every case. */
enum { W = 1280, H = 720, D1 = 1024, ATLAS = 2048, GRID = 256, SLOTS = 4096, SLOT_STRIDE = 256, MAXCMD = 64 };
static struct image color0, depth0, depth1, atlas, tex, tex_upload, store;
static VkRenderPass rp_clear, rp_load, rpd_clear, rpd_load;
static VkFramebuffer fb_main, fb_d1, fb_atlas;
static VkPipelineLayout layout, clayout;
static VkPipeline p_main, p_alt, p_alpha, p_depth, p_compute;
static VkDescriptorSet set_a, set_b, set_store, set_compute;
static VkBuffer vbuf, ibuf, staging, copy_dst, indirect, scene_ubo, ubo_stage_a, ubo_stage_b;
static void *copy_map;
static uint32_t copy_bytes;
static uint32_t grid_indices, quad_first_index, quad_vertex_base;

struct pc { uint32_t index, loops; float scale; uint32_t mode; };

static void pass_begin(VkCommandBuffer cmd, VkRenderPass rp, VkFramebuffer fb, int x, int y, uint32_t w, uint32_t h) {
   VkClearValue clear[2] = {{.color = {{0, 0, 0, 1}}}, {.depthStencil = {1.0f, 0}}};
   if (rp == rpd_clear || rp == rpd_load) clear[0] = clear[1];
   vkCmdBeginRenderPass(cmd, &(VkRenderPassBeginInfo){ST(RENDER_PASS_BEGIN_INFO), .renderPass = rp,
      .framebuffer = fb, .renderArea = {{x, y}, {w, h}}, .clearValueCount = 2, .pClearValues = clear},
      VK_SUBPASS_CONTENTS_INLINE);
   vkCmdSetViewport(cmd, 0, 1, &(VkViewport){x, y, w, h, 0, 1});
   vkCmdSetScissor(cmd, 0, 1, &(VkRect2D){{x, y}, {w, h}});
}

static void bind_scene(VkCommandBuffer cmd, VkPipeline p, VkDescriptorSet set, struct pc pc) {
   vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, p);
   vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &set, 1, &(uint32_t){0});
   vkCmdBindVertexBuffers(cmd, 0, 1, &vbuf, &(VkDeviceSize){0});
   vkCmdBindIndexBuffer(cmd, ibuf, 0, VK_INDEX_TYPE_UINT32);
   vkCmdPushConstants(cmd, layout, VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT, 0, 16, &pc);
}

static void push(VkCommandBuffer cmd, struct pc pc) {
   vkCmdPushConstants(cmd, layout, VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT, 0, 16, &pc);
}

static void main_pass(VkCommandBuffer cmd) { pass_begin(cmd, rp_clear, fb_main, 0, 0, W, H); }

static void dispatch(VkCommandBuffer cmd, uint32_t iters) {
   vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, p_compute);
   vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, clayout, 0, 1, &set_compute, 0, NULL);
   vkCmdPushConstants(cmd, clayout, VK_SHADER_STAGE_COMPUTE_BIT, 0, 4, &iters);
   vkCmdDispatch(cmd, W / 8, H / 8, 1);
}

/* Depth-only pass with heavy vertex work and almost no pixels. */
static void vertex_pass(VkCommandBuffer cmd, VkRenderPass rp, VkFramebuffer fb, int x, int y, uint32_t size, uint32_t draws) {
   pass_begin(cmd, rp, fb, x, y, size, size);
   bind_scene(cmd, p_depth, set_a, (struct pc){0, 0, validation ? 0.5f : 0.002f, 0});
   for (uint32_t d = 0; d < draws; d++) vkCmdDrawIndexed(cmd, grid_indices, 1, 0, 0, 0);
   end_pass(cmd);
}

enum { SMALL = 6 }; /* indices of a "small" draw: one grid quad */
static uint32_t N = 6000;

struct cs { const char *name, *group, *what; int id; uint32_t work; };
enum {
   DRAWS_STATIC, DRAWS_PUSH, DRAWS_PUSH_SAME, DRAWS_SET, DRAWS_DYNOFFSET, DRAWS_VBUF, DRAWS_VOFFSET, DRAWS_PIPELINE,
   DRAWS_GAME, DRAWS_INDIRECT, DRAWS_MULTI_INDIRECT, DRAWS_INSTANCED,
   VERTEX_BIG, VERTEX_DEPTH, VERTEX_LOOPS,
   FRAG_FLAT, FRAG_TEX, FRAG_TEX9, FRAG_ALPHA,
   PASS_CLEAR, PASS_LOAD, PASS_ALTERNATE, ATLAS_CLEAR, ATLAS_LOAD,
   COMPUTE_ONLY, RENDER_ONLY, COMPUTE_RENDER, COMPUTE_RENDER_BARRIER, COMPUTE_ATLAS_TILE, COMPUTE_ATLAS_PRIOR, COMPUTE_FEEDS, COMPUTE_MANY,
   COPY_BUFFERS, UPLOAD_TEXTURES, SUBMITS_MANY, EMPTY, FRAME_UPLOADS, FRAME_UPLOADS_REUSE, FRAME_UPLOADS_EARLY, FRAME_UPLOADS_NONE,
};
static const struct cs cases[] = {
   {"draws_static", "draw", "6000 small draws, no state change", DRAWS_STATIC},
   {"draws_push", "draw", "new push constants before every draw", DRAWS_PUSH},
   {"draws_push_same", "draw", "same push constants before every draw", DRAWS_PUSH_SAME},
   {"draws_set", "draw", "alternate two descriptor sets per draw", DRAWS_SET},
   {"draws_dynoffset", "draw", "new dynamic uniform offset per draw", DRAWS_DYNOFFSET},
   {"draws_vbuf", "draw", "rebind vertex buffer at a new offset per draw", DRAWS_VBUF},
   {"draws_voffset", "draw", "new vertexOffset per draw", DRAWS_VOFFSET},
   {"draws_pipeline", "draw", "alternate two pipelines per draw", DRAWS_PIPELINE},
   {"draws_game", "draw", "push constants + dynamic offset + vertex buffer per draw", DRAWS_GAME},
   {"draws_indirect", "draw", "6000 indirect draws, one command each", DRAWS_INDIRECT},
   {"draws_multi_indirect", "draw", "one indirect call with 6000 commands", DRAWS_MULTI_INDIRECT},
   {"draws_instanced", "draw", "one draw with 6000 instances", DRAWS_INSTANCED},
   {"vertex_big", "vertex", "64 draws of 131k triangles, tiny on screen", VERTEX_BIG},
   {"vertex_depth", "vertex", "same, depth only with no fragment shader", VERTEX_DEPTH},
   {"vertex_loops", "vertex", "same, 16 extra storage-buffer reads per vertex", VERTEX_LOOPS},
   {"frag_flat", "fragment", "12 full-screen layers, flat shading", FRAG_FLAT},
   {"frag_tex", "fragment", "12 full-screen layers, one texture read", FRAG_TEX},
   {"frag_tex9", "fragment", "12 full-screen layers, nine texture reads", FRAG_TEX9},
   {"frag_alpha", "fragment", "12 full-screen layers with discard", FRAG_ALPHA},
   {"pass_clear", "pass", "200 passes, clear and store, one draw each", PASS_CLEAR},
   {"pass_load", "pass", "200 passes, load and store, one draw each", PASS_LOAD},
   {"pass_alternate", "pass", "200 passes alternating between two targets", PASS_ALTERNATE},
   {"atlas_clear", "pass", "16 tile passes into a depth atlas, clear on a partial area", ATLAS_CLEAR},
   {"atlas_load", "pass", "16 tile passes into a depth atlas, load", ATLAS_LOAD},
   {"compute_only", "compute", "one heavy full-screen dispatch", COMPUTE_ONLY},
   {"render_only", "compute", "one heavy vertex pass into an unrelated depth target", RENDER_ONLY},
   {"compute_render", "compute", "the dispatch, then the unrelated vertex pass", COMPUTE_RENDER},
   {"compute_render_barrier", "compute", "same, with a barrier before the dispatch as games issue", COMPUTE_RENDER_BARRIER},
   {"compute_atlas_tile", "compute", "the dispatch, then a vertex pass into one atlas tile (partial clear)", COMPUTE_ATLAS_TILE},
   {"compute_atlas_prior", "compute", "atlas producer, disjoint compute, then partial atlas tile", COMPUTE_ATLAS_PRIOR},
   {"compute_feeds", "compute", "the dispatch, then a pass that samples its output", COMPUTE_FEEDS},
   {"compute_many", "compute", "64 light dispatches", COMPUTE_MANY},
   {"copy_buffers", "copy", "256 buffer copies of 16 KiB", COPY_BUFFERS},
   {"upload_textures", "copy", "64 uploads of 256x256 texels", UPLOAD_TEXTURES},
   {"submits_many", "submit", "64 command buffers submitted one by one", SUBMITS_MANY},
   {"empty", "submit", "one empty command buffer", EMPTY},
   {"draws_game_heavy", "draw", "24000 state-changing draws", DRAWS_GAME, 4},
   {"vertex_loops_heavy", "vertex", "256 vertex batches with storage reads", VERTEX_LOOPS, 4},
   {"frag_tex9_heavy", "fragment", "48 textured full-screen layers", FRAG_TEX9, 4},
   {"pass_clear_heavy", "pass", "800 initialized clear/store passes", PASS_CLEAR, 4},
   {"pass_load_heavy", "pass", "800 initialized load/store passes", PASS_LOAD, 4},
   {"pass_alternate_heavy", "pass", "800 initialized alternating-target passes", PASS_ALTERNATE, 4},
   {"atlas_clear_heavy", "pass", "16 atlas tiles with 400 draws each", ATLAS_CLEAR, 4},
   {"compute_only_heavy", "compute", "4x compute arithmetic", COMPUTE_ONLY, 4},
   {"render_only_heavy", "compute", "4x independent vertex work", RENDER_ONLY, 4},
   {"compute_render_heavy", "compute", "4x independent compute plus rendering", COMPUTE_RENDER, 4},
   {"compute_feeds_heavy", "compute", "4x compute producer with sampled dependency", COMPUTE_FEEDS, 4},
   {"copy_buffers_heavy", "copy", "1024 non-overlapping buffer copies", COPY_BUFFERS, 4},
   {"upload_textures_heavy", "copy", "256 non-overlapping texture tiles", UPLOAD_TEXTURES, 4},
   {"submits_many_heavy", "submit", "64 submits of 40 draws each", SUBMITS_MANY, 4},
   {"frame_uploads", "frame", "8 tile passes, each after uploading the uniforms it reads", FRAME_UPLOADS},
   {"frame_uploads_reuse", "frame", "same, every upload overwrites the slot the previous pass read", FRAME_UPLOADS_REUSE},
   {"frame_uploads_heavy", "frame", "32 tile passes, each after uploading its uniforms", FRAME_UPLOADS, 4},
   {"frame_uploads_reuse_heavy", "frame", "32 tile passes reusing one uniform slot", FRAME_UPLOADS_REUSE, 4},
   {"frame_uploads_early", "frame", "8 tile passes after uploading all their uniforms first", FRAME_UPLOADS_EARLY},
   {"frame_uploads_early_heavy", "frame", "32 tile passes after uploading all their uniforms first", FRAME_UPLOADS_EARLY, 4},
   {"frame_uploads_none", "frame", "the same 8 tile passes with no uploads", FRAME_UPLOADS_NONE},
   {"frame_uploads_none_heavy", "frame", "the same 32 tile passes with no uploads", FRAME_UPLOADS_NONE, 4},
};

static const uint32_t COMPUTE_ITERS = 96, HEAVY_DRAWS = 48;

static void small_draws(VkCommandBuffer cmd, int id) {
   struct pc pc = {0, 0, validation ? 0.5f : 0.02f, 0};
   main_pass(cmd);
   bind_scene(cmd, p_main, set_a, pc);
   for (uint32_t d = 0; d < N; d++) {
      switch (id) {
      case DRAWS_PUSH: pc.index = d & 4095; push(cmd, pc); break;
      case DRAWS_PUSH_SAME: push(cmd, pc); break;
      case DRAWS_SET:
         vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, d & 1 ? &set_b : &set_a, 1, &(uint32_t){0});
         break;
      case DRAWS_DYNOFFSET:
         vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &set_a, 1,
                                 &(uint32_t){(d & (SLOTS - 1)) * SLOT_STRIDE});
         break;
      case DRAWS_VBUF: vkCmdBindVertexBuffers(cmd, 0, 1, &vbuf, &(VkDeviceSize){(d & 15) * 32}); break;
      case DRAWS_PIPELINE:
         if (validation) { pc.index = d & 1; pc.scale = 0.35f; push(cmd, pc); }
         vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, d & 1 ? p_alt : p_main); break;
      case DRAWS_GAME:
         pc.index = d & 4095; push(cmd, pc);
         vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &set_a, 1,
                                 &(uint32_t){(d & (SLOTS - 1)) * SLOT_STRIDE});
         if (!(d & 3)) vkCmdBindVertexBuffers(cmd, 0, 1, &vbuf, &(VkDeviceSize){((d >> 2) & 15) * 32});
         break;
      }
      if (id == DRAWS_INDIRECT) vkCmdDrawIndexedIndirect(cmd, indirect, d * 20, 1, 20);
      else vkCmdDrawIndexed(cmd, SMALL, 1, 0, id == DRAWS_VOFFSET ? (int32_t)(d & 15) : 0, 0);
   }
   end_pass(cmd);
}

static void layers(VkCommandBuffer cmd, VkPipeline p, uint32_t mode) {
   main_pass(cmd);
   bind_scene(cmd, p, set_a, (struct pc){0, 0, 1.0f, mode});
   for (int i = 0; i < 12 * (int)work_scale; i++) vkCmdDrawIndexed(cmd, 6, 1, quad_first_index, quad_vertex_base, 0);
   end_pass(cmd);
}

static void record(VkCommandBuffer cmd, int id) {
   if (validation) validation_epoch++;
   struct pc small = {0, 0, validation ? 0.5f : 0.02f, 0};
   switch (id) {
   case DRAWS_MULTI_INDIRECT:
      main_pass(cmd); bind_scene(cmd, p_main, set_a, small);
      vkCmdDrawIndexedIndirect(cmd, indirect, 0, N, 20); end_pass(cmd); break;
   case DRAWS_INSTANCED:
      main_pass(cmd); bind_scene(cmd, p_main, set_a, small);
      vkCmdDrawIndexed(cmd, SMALL, N, 0, 0, 0); end_pass(cmd); break;
   case VERTEX_BIG: case VERTEX_LOOPS:
      main_pass(cmd); bind_scene(cmd, p_main, set_a, (struct pc){0, id == VERTEX_LOOPS ? 16 : 0, validation ? 0.5f : 0.002f, 0});
      for (int d = 0; d < 64 * (int)work_scale; d++) vkCmdDrawIndexed(cmd, grid_indices, 1, 0, 0, 0);
      end_pass(cmd); break;
   case VERTEX_DEPTH: vertex_pass(cmd, rpd_clear, fb_d1, 0, 0, D1, 64 * work_scale); break;
   case FRAG_FLAT: layers(cmd, p_main, 0); break;
   case FRAG_TEX: layers(cmd, p_main, 1); break;
   case FRAG_TEX9: layers(cmd, p_main, 2); break;
   case FRAG_ALPHA: layers(cmd, p_alpha, 0); break;
   case PASS_CLEAR: case PASS_LOAD: case PASS_ALTERNATE:
      for (int i = 0; i < 200 * (int)work_scale; i++) {
         if (id == PASS_ALTERNATE && (i & 1)) {
            pass_begin(cmd, rpd_load, fb_d1, 0, 0, D1, D1); bind_scene(cmd, p_depth, set_a, small);
         } else {
            pass_begin(cmd, id == PASS_CLEAR ? rp_clear : rp_load, fb_main, 0, 0, W, H);
            bind_scene(cmd, p_main, set_a, small);
         }
         vkCmdDrawIndexed(cmd, SMALL, 1, 0, 0, 0);
         end_pass(cmd);
      }
      break;
   case ATLAS_CLEAR: case ATLAS_LOAD:
      for (int i = 0; i < 16; i++) {
         pass_begin(cmd, id == ATLAS_CLEAR ? rpd_clear : rpd_load, fb_atlas, (i & 3) * 512, (i >> 2) * 512, 512, 512);
         bind_scene(cmd, p_depth, set_a, (struct pc){0, 0, 0.5f, 0});
         for (int d = 0; d < 100 * (int)work_scale; d++) vkCmdDrawIndexed(cmd, SMALL * 16, 1, 0, 0, 0);
         end_pass(cmd);
      }
      break;
   case COMPUTE_ONLY: dispatch(cmd, COMPUTE_ITERS * work_scale); break;
   case RENDER_ONLY: vertex_pass(cmd, rpd_clear, fb_d1, 0, 0, D1, HEAVY_DRAWS * work_scale); break;
   case COMPUTE_RENDER_BARRIER:
      vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT,
         VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT | VK_PIPELINE_STAGE_EARLY_FRAGMENT_TESTS_BIT, 0, 1,
         &(VkMemoryBarrier){ST(MEMORY_BARRIER), .srcAccessMask = VK_ACCESS_MEMORY_WRITE_BIT,
            .dstAccessMask = VK_ACCESS_MEMORY_READ_BIT | VK_ACCESS_MEMORY_WRITE_BIT}, 0, NULL, 0, NULL);
      /* fallthrough */
   case COMPUTE_RENDER:
      dispatch(cmd, COMPUTE_ITERS * work_scale); vertex_pass(cmd, rpd_clear, fb_d1, 0, 0, D1, HEAVY_DRAWS * work_scale); break;
   case COMPUTE_ATLAS_PRIOR:
      vertex_pass(cmd, rpd_clear, fb_atlas, 0, 0, ATLAS, 1);
      dispatch(cmd, COMPUTE_ITERS * work_scale);
      vertex_pass(cmd, rpd_load, fb_atlas, 1024, 0, 512, HEAVY_DRAWS * work_scale);
      break;
   case COMPUTE_ATLAS_TILE:
      dispatch(cmd, COMPUTE_ITERS * work_scale); vertex_pass(cmd, rpd_clear, fb_atlas, 1024, 0, 512, HEAVY_DRAWS * work_scale); break;
   case COMPUTE_FEEDS:
      /* Alternate exact output in validation so a previous-frame sample is observable. */
      dispatch(cmd, COMPUTE_ITERS * work_scale + (validation ? (validation_epoch & 1) : 0));
      vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT, 0, 1,
         &(VkMemoryBarrier){ST(MEMORY_BARRIER), .srcAccessMask = VK_ACCESS_SHADER_WRITE_BIT,
            .dstAccessMask = VK_ACCESS_SHADER_READ_BIT}, 0, NULL, 0, NULL);
      main_pass(cmd); bind_scene(cmd, p_main, set_store, (struct pc){0, 0, 1.0f, 1});
      vkCmdDrawIndexed(cmd, 6, 1, quad_first_index, quad_vertex_base, 0);
      end_pass(cmd);
      vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, 0, 1,
         &(VkMemoryBarrier){ST(MEMORY_BARRIER), .srcAccessMask = VK_ACCESS_SHADER_READ_BIT,
            .dstAccessMask = VK_ACCESS_SHADER_WRITE_BIT}, 0, NULL, 0, NULL);
      break;
   case COMPUTE_MANY:
      for (int i = 0; i < 64 * (int)work_scale; i++) {
         if (i) vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
            VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, 0, 1, &(VkMemoryBarrier){ST(MEMORY_BARRIER),
            .srcAccessMask = VK_ACCESS_SHADER_WRITE_BIT, .dstAccessMask = VK_ACCESS_SHADER_WRITE_BIT}, 0, NULL, 0, NULL);
         dispatch(cmd, 1);
      }
      break;
   case COPY_BUFFERS:
      for (int i = 0; i < 256 * (int)work_scale; i++)
         vkCmdCopyBuffer(cmd, staging, copy_dst, 1, &(VkBufferCopy){i * 16384, i * 16384, 16384});
      break;
   case UPLOAD_TEXTURES:
      for (int i = 0; i < 64 * (int)work_scale; i++)
         vkCmdCopyBufferToImage(cmd, staging, tex_upload.image, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1,
            &(VkBufferImageCopy){.bufferOffset = 0, .imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1},
               .imageOffset = {(i & 7) * 256, (i >> 3) * 256, 0}, .imageExtent = {256, 256, 1}});
      break;
   case SUBMITS_MANY:
      main_pass(cmd); bind_scene(cmd, p_main, set_a, small);
      for (int d = 0; d < 10 * (int)work_scale; d++) vkCmdDrawIndexed(cmd, SMALL, 1, 0, 0, 0);
      end_pass(cmd); break;
   case FRAME_UPLOADS_EARLY: case FRAME_UPLOADS_NONE:
      /* The same passes and slots as FRAME_UPLOADS, with every upload moved to the start
       * of the frame, or left out, to show what interleaving the copies costs. */
      for (uint32_t i = 0; id == FRAME_UPLOADS_EARLY && i < 8 * work_scale; i++) {
         uint32_t slot = (i & 255) * 16;
         vkCmdCopyBuffer(cmd, (validation_epoch + i) & 1 ? ubo_stage_b : ubo_stage_a, scene_ubo, 1,
            &(VkBufferCopy){slot * SLOT_STRIDE, slot * SLOT_STRIDE, 80});
      }
      if (id == FRAME_UPLOADS_EARLY)
         vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT,
            VK_PIPELINE_STAGE_VERTEX_SHADER_BIT | VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT, 0, 1,
            &(VkMemoryBarrier){ST(MEMORY_BARRIER), .srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
               .dstAccessMask = VK_ACCESS_UNIFORM_READ_BIT}, 0, NULL, 0, NULL);
      for (uint32_t i = 0; i < 8 * work_scale; i++) {
         uint32_t slot = (i & 255) * 16, tile = i & 7;
         pass_begin(cmd, rp_clear, fb_main, (tile & 3) * (W / 4), (tile >> 2) * (H / 2), W / 4, H / 2);
         bind_scene(cmd, p_main, set_a, (struct pc){0, 0, 0.5f, 0});
         vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &set_a, 1,
                                 &(uint32_t){slot * SLOT_STRIDE});
         for (int d = 0; d < 4; d++) vkCmdDrawIndexed(cmd, grid_indices, 1, 0, 0, 0);
         end_pass(cmd);
      }
      if (id == FRAME_UPLOADS_EARLY)
         vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_VERTEX_SHADER_BIT | VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT,
            VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 1,
            &(VkMemoryBarrier){ST(MEMORY_BARRIER), .srcAccessMask = VK_ACCESS_UNIFORM_READ_BIT,
               .dstAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT}, 0, NULL, 0, NULL);
      break;
   case FRAME_UPLOADS: case FRAME_UPLOADS_REUSE:
      /* A game frame in miniature: before each pass, copy that pass's uniforms into the
       * buffer it reads. Alternating sources make a pass that saw the wrong upload visible. */
      for (uint32_t i = 0; i < 8 * work_scale; i++) {
         uint32_t slot = id == FRAME_UPLOADS ? (i & 255) * 16 : 0, tile = i & 7;
         vkCmdCopyBuffer(cmd, (validation_epoch + i) & 1 ? ubo_stage_b : ubo_stage_a, scene_ubo, 1,
            &(VkBufferCopy){slot * SLOT_STRIDE, slot * SLOT_STRIDE, 80});
         vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT,
            VK_PIPELINE_STAGE_VERTEX_SHADER_BIT | VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT, 0, 1,
            &(VkMemoryBarrier){ST(MEMORY_BARRIER), .srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
               .dstAccessMask = VK_ACCESS_UNIFORM_READ_BIT}, 0, NULL, 0, NULL);
         pass_begin(cmd, rp_clear, fb_main, (tile & 3) * (W / 4), (tile >> 2) * (H / 2), W / 4, H / 2);
         bind_scene(cmd, p_main, set_a, (struct pc){0, 0, 0.5f, 0});
         vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &set_a, 1,
                                 &(uint32_t){slot * SLOT_STRIDE});
         for (int d = 0; d < 4; d++) vkCmdDrawIndexed(cmd, grid_indices, 1, 0, 0, 0);
         end_pass(cmd);
         vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_VERTEX_SHADER_BIT | VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT,
            VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 1,
            &(VkMemoryBarrier){ST(MEMORY_BARRIER), .srcAccessMask = VK_ACCESS_UNIFORM_READ_BIT,
               .dstAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT}, 0, NULL, 0, NULL);
      }
      break;
   case EMPTY: break;
   default: small_draws(cmd, id);
   }
}


static uint64_t checksum(const void *data, size_t size) {
   const uint8_t *p = data; uint64_t h = UINT64_C(14695981039346656037);
   for (size_t i = 0; i < size; i++) { h ^= p[i]; h *= UINT64_C(1099511628211); }
   return h;
}

static void output_checksums(int id, VkCommandBuffer cmd, VkFence fence) {
   struct image *imgs[3]; const char *names[3]; uint32_t n = 0;
   VkImageLayout layouts[3];
#define ADD_IMAGE(p, name, layout_) do { imgs[n] = (p); names[n] = (name); layouts[n++] = (layout_); } while (0)
   if (id == COPY_BUFFERS) {
      /* Submit a device-to-host visibility barrier before reading coherent memory. */
      CHECK(vkResetFences(dev, 1, &fence));
      CHECK(vkBeginCommandBuffer(cmd, &(VkCommandBufferBeginInfo){ST(COMMAND_BUFFER_BEGIN_INFO)}));
      vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 1,
         &(VkMemoryBarrier){ST(MEMORY_BARRIER), .srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
            .dstAccessMask = VK_ACCESS_HOST_READ_BIT}, 0, NULL, 0, NULL);
      CHECK(vkEndCommandBuffer(cmd));
      CHECK(vkQueueSubmit(queue, 1, &(VkSubmitInfo){ST(SUBMIT_INFO), .commandBufferCount = 1, .pCommandBuffers = &cmd}, fence));
      CHECK(vkWaitForFences(dev, 1, &fence, VK_TRUE, UINT64_MAX));
      printf("\"checksums\":{\"buffer\":\"%016" PRIx64 "\"}", checksum(copy_map, copy_bytes));
      return;
   }
   if (id == COMPUTE_ONLY || id == COMPUTE_MANY || id == COMPUTE_RENDER || id == COMPUTE_RENDER_BARRIER ||
       id == COMPUTE_ATLAS_TILE || id == COMPUTE_ATLAS_PRIOR || id == COMPUTE_FEEDS)
      ADD_IMAGE(&store, "storage", VK_IMAGE_LAYOUT_GENERAL);
   if (id == VERTEX_DEPTH || id == RENDER_ONLY || id == COMPUTE_RENDER || id == COMPUTE_RENDER_BARRIER || id == PASS_ALTERNATE)
      ADD_IMAGE(&depth1, "depth", VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
   if (id == ATLAS_CLEAR || id == ATLAS_LOAD || id == COMPUTE_ATLAS_TILE || id == COMPUTE_ATLAS_PRIOR)
      ADD_IMAGE(&atlas, "atlas", VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
   if (id == UPLOAD_TEXTURES) ADD_IMAGE(&tex_upload, "upload", VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
   if (!n || id == COMPUTE_FEEDS || id == PASS_ALTERNATE)
      ADD_IMAGE(&color0, "color", VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL);
   void *maps[3]; VkBuffer reads[3]; size_t sizes[3];
   for (uint32_t i = 0; i < n; i++) {
      sizes[i] = (size_t)imgs[i]->w * imgs[i]->h * (imgs[i]->format == VK_FORMAT_R16G16B16A16_SFLOAT ? 8 : 4);
      reads[i] = buffer(sizes[i], VK_BUFFER_USAGE_TRANSFER_DST_BIT, &maps[i]);
   }
   CHECK(vkResetFences(dev, 1, &fence));
   CHECK(vkBeginCommandBuffer(cmd, &(VkCommandBufferBeginInfo){ST(COMMAND_BUFFER_BEGIN_INFO)}));
   for (uint32_t i = 0; i < n; i++) {
      transition(cmd, imgs[i], layouts[i], VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL);
      vkCmdCopyImageToBuffer(cmd, imgs[i]->image, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, reads[i], 1,
         &(VkBufferImageCopy){.imageSubresource = {imgs[i]->aspect, 0, 0, 1}, .imageExtent = {imgs[i]->w, imgs[i]->h, 1}});
   }
   vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 1,
      &(VkMemoryBarrier){ST(MEMORY_BARRIER), .srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
         .dstAccessMask = VK_ACCESS_HOST_READ_BIT}, 0, NULL, 0, NULL);
   CHECK(vkEndCommandBuffer(cmd));
   CHECK(vkQueueSubmit(queue, 1, &(VkSubmitInfo){ST(SUBMIT_INFO), .commandBufferCount = 1, .pCommandBuffers = &cmd}, fence));
   CHECK(vkWaitForFences(dev, 1, &fence, VK_TRUE, UINT64_MAX));
   printf("\"checksums\":{");
   for (uint32_t i = 0; i < n; i++) {
      printf("%s\"%s\":\"%016" PRIx64 "\"", i ? "," : "", names[i], checksum(maps[i], sizes[i]));
      if (readback_dir) {
         char path[2048]; snprintf(path, sizeof(path), "%s/%s-%ux%u-%u.bin", readback_dir, names[i], imgs[i]->w, imgs[i]->h, imgs[i]->format);
         FILE *fp = fopen(path, "wb"); if (!fp) { perror(path); exit(1); }
         if (fwrite(maps[i], 1, sizes[i], fp) != sizes[i]) exit(1);
         fclose(fp);
      }
   }
   printf("}");
#undef ADD_IMAGE
}

static int compare(const void *a, const void *b) { double x = *(const double *)a, y = *(const double *)b; return (x > y) - (x < y); }
static double median(double *v, uint32_t n) { qsort(v, n, sizeof(*v), compare); return v[n / 2]; }

int main(int argc, char **argv) {
   const uint32_t ncases = sizeof(cases) / sizeof(cases[0]);
   if (argc < 3) { fprintf(stderr, "usage: gfxsuite SPV_DIR CASE|list [frames]\n"); return 2; }
   spv_dir = argv[1];
   if (!strcmp(argv[2], "list")) {
      for (uint32_t i = 0; i < ncases; i++) printf("%s\t%s\t%s\n", cases[i].name, cases[i].group, cases[i].what);
      return 0;
   }
   const struct cs *cs = NULL;
   for (uint32_t i = 0; i < ncases; i++) if (!strcmp(argv[2], cases[i].name)) cs = &cases[i];
   if (!cs) { fprintf(stderr, "unknown case %s\n", argv[2]); return 2; }
   uint32_t frames = argc > 3 ? atoi(argv[3]) : 300;
   if (frames < 8) frames = 8;
   for (int a = 4; a < argc; a++) {
      if (!strcmp(argv[a], "--validate")) validation = true;
      else if (!strcmp(argv[a], "--gpu-timestamps")) timestamps = true;
      else if (!strcmp(argv[a], "--readback-dir") && a + 1 < argc) readback_dir = argv[++a];
      else if (!strcmp(argv[a], "--warmup-ms") && a + 1 < argc) warmup_ms = strtoul(argv[++a], NULL, 10);
      else { fprintf(stderr, "unknown option: %s\n", argv[a]); return 2; }
   }
   work_scale = cs->work ? cs->work : 1;
   N *= work_scale;
   copy_bytes = (4u << 20) * work_scale;

   VkInstance inst;
   const char *iext[] = {"VK_KHR_portability_enumeration"};
   uint32_t ie_count = 0;
   CHECK(vkEnumerateInstanceExtensionProperties(NULL, &ie_count, NULL));
   VkExtensionProperties *ies = calloc(ie_count, sizeof(*ies));
   CHECK(vkEnumerateInstanceExtensionProperties(NULL, &ie_count, ies));
   bool portability = false;
   for (uint32_t i = 0; i < ie_count; i++)
      if (!strcmp(ies[i].extensionName, iext[0])) portability = true;
   free(ies);
   CHECK(vkCreateInstance(&(VkInstanceCreateInfo){ST(INSTANCE_CREATE_INFO),
      .flags = portability ? VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR : 0,
      .pApplicationInfo = &(VkApplicationInfo){ST(APPLICATION_INFO), .pApplicationName = "gfxsuite",
         .apiVersion = VK_API_VERSION_1_2},
      .enabledExtensionCount = portability ? 1 : 0, .ppEnabledExtensionNames = iext}, NULL, &inst));
   uint32_t n = 0;
   CHECK(vkEnumeratePhysicalDevices(inst, &n, NULL));
   VkPhysicalDevice *devices = calloc(n, sizeof(*devices));
   if (n) CHECK(vkEnumeratePhysicalDevices(inst, &n, devices));
   if (n) phys = devices[0];
   free(devices);
   if (!n) { fprintf(stderr, "no device\n"); return 1; }
   VkPhysicalDeviceDriverProperties drv = {ST(PHYSICAL_DEVICE_DRIVER_PROPERTIES)};
   VkPhysicalDeviceProperties2 props = {ST(PHYSICAL_DEVICE_PROPERTIES_2), .pNext = &drv};
   vkGetPhysicalDeviceProperties2(phys, &props);
   VkPhysicalDeviceFeatures features; vkGetPhysicalDeviceFeatures(phys, &features);
   uint32_t ecount = 0; vkEnumerateDeviceExtensionProperties(phys, NULL, &ecount, NULL);
   VkExtensionProperties *ext = malloc(ecount * sizeof(*ext));
   vkEnumerateDeviceExtensionProperties(phys, NULL, &ecount, ext);
   const char *dext[1]; uint32_t dext_count = 0;
   for (uint32_t i = 0; i < ecount; i++)
      if (!strcmp(ext[i].extensionName, "VK_KHR_portability_subset")) dext[dext_count++] = "VK_KHR_portability_subset";
   uint32_t qcount = 0;
   vkGetPhysicalDeviceQueueFamilyProperties(phys, &qcount, NULL);
   VkQueueFamilyProperties *qp = calloc(qcount, sizeof(*qp));
   vkGetPhysicalDeviceQueueFamilyProperties(phys, &qcount, qp);
   for (queue_family = 0; queue_family < qcount; queue_family++)
      if ((qp[queue_family].queueFlags & (VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT)) ==
          (VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT)) break;
   if (queue_family == qcount) { fprintf(stderr, "no graphics+compute queue\n"); return 1; }
   timestamp_bits = qp[queue_family].timestampValidBits;
   timestamp_period = props.properties.limits.timestampPeriod;
   if (!timestamp_bits || !props.properties.limits.timestampComputeAndGraphics || cs->id == SUBMITS_MANY)
      timestamps = false;
   free(qp);
   float prio = 1;
   CHECK(vkCreateDevice(phys, &(VkDeviceCreateInfo){ST(DEVICE_CREATE_INFO), .queueCreateInfoCount = 1,
      .pQueueCreateInfos = &(VkDeviceQueueCreateInfo){ST(DEVICE_QUEUE_CREATE_INFO), .queueFamilyIndex = queue_family, .queueCount = 1, .pQueuePriorities = &prio},
      .enabledExtensionCount = dext_count, .ppEnabledExtensionNames = dext,
      .pEnabledFeatures = &(VkPhysicalDeviceFeatures){.multiDrawIndirect = features.multiDrawIndirect}}, NULL, &dev));
   vkGetDeviceQueue(dev, queue_family, 0, &queue);
   if (timestamps) CHECK(vkCreateQueryPool(dev, &(VkQueryPoolCreateInfo){ST(QUERY_POOL_CREATE_INFO),
      .queryType = VK_QUERY_TYPE_TIMESTAMP, .queryCount = 4}, NULL, &queries));
   if (cs->id == DRAWS_MULTI_INDIRECT && !features.multiDrawIndirect) { printf("{\"case\": \"%s\", \"skipped\": \"multiDrawIndirect\"}\n", cs->name); return 0; }

   const VkImageUsageFlags att = VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
   color0 = image(VK_FORMAT_R8G8B8A8_UNORM, W, H, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT);
   depth0 = image(VK_FORMAT_D32_SFLOAT, W, H, att);
   depth1 = image(VK_FORMAT_D32_SFLOAT, D1, D1, att);
   atlas = image(VK_FORMAT_D32_SFLOAT, ATLAS, ATLAS, att | VK_IMAGE_USAGE_SAMPLED_BIT);
   tex = image(VK_FORMAT_R8G8B8A8_UNORM, 1024, 1024, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT);
   tex_upload = image(VK_FORMAT_R8G8B8A8_UNORM, 2048, 2048 * work_scale, VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT);
   store = image(VK_FORMAT_R16G16B16A16_SFLOAT, W, H, VK_IMAGE_USAGE_STORAGE_BIT | VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT);
   rp_clear = render_pass(VK_FORMAT_R8G8B8A8_UNORM, VK_ATTACHMENT_LOAD_OP_CLEAR);
   rp_load = render_pass(VK_FORMAT_R8G8B8A8_UNORM, VK_ATTACHMENT_LOAD_OP_LOAD);
   rpd_clear = render_pass(0, VK_ATTACHMENT_LOAD_OP_CLEAR);
   rpd_load = render_pass(0, VK_ATTACHMENT_LOAD_OP_LOAD);
   fb_main = framebuffer(rp_clear, &color0, &depth0);
   fb_d1 = framebuffer(rpd_clear, NULL, &depth1);
   fb_atlas = framebuffer(rpd_clear, NULL, &atlas);

   /* Mesh: a GRID x GRID quad grid over [-1,1], then one full-screen quad. */
   const uint32_t side = GRID + 1, grid_vertices = side * side;
   grid_indices = GRID * GRID * 6;
   float *v; uint32_t *ix; void *map;
   vbuf = buffer((grid_vertices + 4 + 16) * 32, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &map); v = map;
   for (uint32_t y = 0; y < side; y++) for (uint32_t x = 0; x < side; x++) {
      float *p = v + (y * side + x) * 8;
      p[0] = 2.0f * x / GRID - 1; p[1] = 2.0f * y / GRID - 1; p[2] = 0.5f; p[5] = 1;
      p[6] = (float)x / GRID; p[7] = (float)y / GRID;
   }
   quad_vertex_base = grid_vertices;
   for (uint32_t i = 0; i < 4; i++) {
      float *p = v + (grid_vertices + i) * 8;
      p[0] = i & 1 ? 1 : -1; p[1] = i & 2 ? 1 : -1; p[2] = 0.5f; p[5] = 1; p[6] = i & 1; p[7] = (i >> 1) & 1;
   }
   ibuf = buffer((grid_indices + 6) * 4, VK_BUFFER_USAGE_INDEX_BUFFER_BIT, &map); ix = map;
   for (uint32_t y = 0, k = 0; y < GRID; y++) for (uint32_t x = 0; x < GRID; x++) {
      uint32_t a = y * side + x;
      ix[k++] = a; ix[k++] = a + 1; ix[k++] = a + side; ix[k++] = a + 1; ix[k++] = a + side + 1; ix[k++] = a + side;
   }
   if (validation) {
      /* A large grid quad exposes state changes that subpixel geometry hides. */
      memcpy(ix, (uint32_t[]){0, 240, 240 * side, 240, 240 * side + 240, 240 * side}, 24);
   }
   quad_first_index = grid_indices;
   memcpy(ix + grid_indices, (uint32_t[]){0, 1, 2, 1, 3, 2}, 24);

   float *ubo, *ssbo;
   VkBuffer ubuf = buffer(SLOTS * SLOT_STRIDE, VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT, &map); ubo = map;
   for (uint32_t s = 0; s < SLOTS; s++) {
      float *u = ubo + s * SLOT_STRIDE / 4;
      u[0] = u[5] = u[10] = u[15] = 1; u[16] = u[17] = u[18] = u[19] = 1;
   }
   VkBuffer ubuf_b = buffer(SLOTS * SLOT_STRIDE, VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT, &map);
   memcpy(map, ubo, SLOTS * SLOT_STRIDE);
   if (validation) for (uint32_t slot = 0; slot < SLOTS; slot++) {
      float *a = ubo + slot * SLOT_STRIDE / 4, *b = (float *)map + slot * SLOT_STRIDE / 4;
      a[16] = 0.25f + (slot & 3) * 0.125f;
      a[17] = 0.5f; a[18] = 0.75f;
      b[16] = 0.875f; b[17] = 0.25f; b[18] = 0.5f;
   }
   void *stage_map;
   scene_ubo = ubuf;
   ubo_stage_a = buffer(SLOTS * SLOT_STRIDE, VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &stage_map);
   memcpy(stage_map, ubo, SLOTS * SLOT_STRIDE);
   ubo_stage_b = buffer(SLOTS * SLOT_STRIDE, VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &stage_map);
   memcpy(stage_map, map, SLOTS * SLOT_STRIDE);
   VkBuffer sbuf = buffer(SLOTS * 64, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, &map); ssbo = map;
   for (uint32_t s = 0; s < SLOTS; s++) {
      float *m = ssbo + s * 16; m[0] = m[5] = m[10] = m[15] = 1;
      if (validation) { m[12] = ((int)(s & 7) - 3) / 64.0f; m[13] = ((int)((s >> 3) & 7) - 3) / 64.0f; }
   }
   if (validation && cs->id == DRAWS_PIPELINE) {
      /* Main paints the left tile; alternate must cull the distinct right tile. */
      ssbo[12] = -0.55f; ssbo[13] = 0;
      ssbo[16 + 12] = 0.55f; ssbo[16 + 13] = 0;
   }
   staging = buffer(copy_bytes, VK_BUFFER_USAGE_TRANSFER_SRC_BIT, &map);
   for (uint32_t i = 0; i < copy_bytes; i++) ((uint8_t *)map)[i] = (uint8_t)((i * 13u + (i >> 8)) & 255);
   copy_dst = buffer(copy_bytes, VK_BUFFER_USAGE_TRANSFER_DST_BIT, &copy_map);
   indirect = buffer(N * 20, VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT, &map);
   for (uint32_t d = 0; d < N; d++) memcpy((char *)map + d * 20, (uint32_t[]){SMALL, 1, 0, 0, 0}, 20);

   VkSampler sampler;
   CHECK(vkCreateSampler(dev, &(VkSamplerCreateInfo){ST(SAMPLER_CREATE_INFO), .magFilter = VK_FILTER_LINEAR,
      .minFilter = VK_FILTER_LINEAR, .addressModeU = VK_SAMPLER_ADDRESS_MODE_REPEAT,
      .addressModeV = VK_SAMPLER_ADDRESS_MODE_REPEAT}, NULL, &sampler));
   VkDescriptorSetLayout dsl, cdsl;
   VkDescriptorSetLayoutBinding bindings[3] = {
      {0, VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER_DYNAMIC, 1, VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT},
      {1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_VERTEX_BIT},
      {2, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, VK_SHADER_STAGE_FRAGMENT_BIT}};
   CHECK(vkCreateDescriptorSetLayout(dev, &(VkDescriptorSetLayoutCreateInfo){ST(DESCRIPTOR_SET_LAYOUT_CREATE_INFO),
      .bindingCount = 3, .pBindings = bindings}, NULL, &dsl));
   CHECK(vkCreateDescriptorSetLayout(dev, &(VkDescriptorSetLayoutCreateInfo){ST(DESCRIPTOR_SET_LAYOUT_CREATE_INFO),
      .bindingCount = 1, .pBindings = &(VkDescriptorSetLayoutBinding){0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 1,
         VK_SHADER_STAGE_COMPUTE_BIT}}, NULL, &cdsl));
   CHECK(vkCreatePipelineLayout(dev, &(VkPipelineLayoutCreateInfo){ST(PIPELINE_LAYOUT_CREATE_INFO), .setLayoutCount = 1,
      .pSetLayouts = &dsl, .pushConstantRangeCount = 1, .pPushConstantRanges = &(VkPushConstantRange){
         VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT, 0, 16}}, NULL, &layout));
   CHECK(vkCreatePipelineLayout(dev, &(VkPipelineLayoutCreateInfo){ST(PIPELINE_LAYOUT_CREATE_INFO), .setLayoutCount = 1,
      .pSetLayouts = &cdsl, .pushConstantRangeCount = 1, .pPushConstantRanges = &(VkPushConstantRange){
         VK_SHADER_STAGE_COMPUTE_BIT, 0, 4}}, NULL, &clayout));
   VkDescriptorPool pool;
   VkDescriptorPoolSize sizes[4] = {{VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER_DYNAMIC, 3}, {VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 3},
      {VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 3}, {VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 1}};
   CHECK(vkCreateDescriptorPool(dev, &(VkDescriptorPoolCreateInfo){ST(DESCRIPTOR_POOL_CREATE_INFO), .maxSets = 4,
      .poolSizeCount = 4, .pPoolSizes = sizes}, NULL, &pool));
   VkDescriptorSet *sets[3] = {&set_a, &set_b, &set_store};
   for (int i = 0; i < 3; i++) {
      CHECK(vkAllocateDescriptorSets(dev, &(VkDescriptorSetAllocateInfo){ST(DESCRIPTOR_SET_ALLOCATE_INFO),
         .descriptorPool = pool, .descriptorSetCount = 1, .pSetLayouts = &dsl}, sets[i]));
      VkWriteDescriptorSet writes[3] = {
         {ST(WRITE_DESCRIPTOR_SET), .dstSet = *sets[i], .dstBinding = 0, .descriptorCount = 1,
          .descriptorType = VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER_DYNAMIC, .pBufferInfo = &(VkDescriptorBufferInfo){i == 1 ? ubuf_b : ubuf, 0, 80}},
         {ST(WRITE_DESCRIPTOR_SET), .dstSet = *sets[i], .dstBinding = 1, .descriptorCount = 1,
          .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .pBufferInfo = &(VkDescriptorBufferInfo){sbuf, 0, VK_WHOLE_SIZE}},
         {ST(WRITE_DESCRIPTOR_SET), .dstSet = *sets[i], .dstBinding = 2, .descriptorCount = 1,
          .descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, .pImageInfo = &(VkDescriptorImageInfo){sampler,
             i == 2 ? store.view : tex.view, i == 2 ? VK_IMAGE_LAYOUT_GENERAL : VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL}}};
      vkUpdateDescriptorSets(dev, 3, writes, 0, NULL);
   }
   CHECK(vkAllocateDescriptorSets(dev, &(VkDescriptorSetAllocateInfo){ST(DESCRIPTOR_SET_ALLOCATE_INFO),
      .descriptorPool = pool, .descriptorSetCount = 1, .pSetLayouts = &cdsl}, &set_compute));
   vkUpdateDescriptorSets(dev, 1, &(VkWriteDescriptorSet){ST(WRITE_DESCRIPTOR_SET), .dstSet = set_compute,
      .descriptorCount = 1, .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_IMAGE,
      .pImageInfo = &(VkDescriptorImageInfo){VK_NULL_HANDLE, store.view, VK_IMAGE_LAYOUT_GENERAL}}, 0, NULL);

   double t_compile = now_ms();
   VkShaderModule vs = shader("scene.vert"), lit = shader("lit.frag"), alpha = shader("alpha.frag"), comp = shader("fill.comp");
   p_main = graphics(layout, rp_clear, vs, lit, VK_CULL_MODE_NONE);
   p_alt = graphics(layout, rp_clear, vs, lit, validation ? VK_CULL_MODE_FRONT_AND_BACK : VK_CULL_MODE_FRONT_BIT);
   p_alpha = graphics(layout, rp_clear, vs, alpha, VK_CULL_MODE_NONE);
   p_depth = graphics(layout, rpd_clear, vs, VK_NULL_HANDLE, VK_CULL_MODE_NONE);
   CHECK(vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &(VkComputePipelineCreateInfo){ST(COMPUTE_PIPELINE_CREATE_INFO),
      .stage = {ST(PIPELINE_SHADER_STAGE_CREATE_INFO), .stage = VK_SHADER_STAGE_COMPUTE_BIT, .module = comp, .pName = "main"},
      .layout = clayout}, NULL, &p_compute));
   t_compile = now_ms() - t_compile;

   VkCommandPool cpool;
   CHECK(vkCreateCommandPool(dev, &(VkCommandPoolCreateInfo){ST(COMMAND_POOL_CREATE_INFO),
      .flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT, .queueFamilyIndex = queue_family}, NULL, &cpool));
   VkCommandBuffer cmds[MAXCMD];
   CHECK(vkAllocateCommandBuffers(dev, &(VkCommandBufferAllocateInfo){ST(COMMAND_BUFFER_ALLOCATE_INFO),
      .commandPool = cpool, .commandBufferCount = MAXCMD}, cmds));
   VkFence fence;
   CHECK(vkCreateFence(dev, &(VkFenceCreateInfo){ST(FENCE_CREATE_INFO)}, NULL, &fence));
   const VkCommandBufferBeginInfo begin = {ST(COMMAND_BUFFER_BEGIN_INFO)};

   /* One-time setup: layouts and the texture contents. */
   VkCommandBuffer cmd = cmds[0];
   CHECK(vkBeginCommandBuffer(cmd, &begin));
   transition(cmd, &color0, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL);
   transition(cmd, &depth0, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
   transition(cmd, &depth1, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
   transition(cmd, &atlas, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
   transition(cmd, &store, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_GENERAL);
   transition(cmd, &tex_upload, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
   transition(cmd, &tex, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
   vkCmdCopyBufferToImage(cmd, staging, tex.image, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, 1, &(VkBufferImageCopy){
      .imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1}, .imageExtent = {1024, 1024, 1}});
   transition(cmd, &tex, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL);
   /* LOAD always sees defined contents, including untouched atlas tiles. */
   main_pass(cmd); vkCmdEndRenderPass(cmd);
   pass_begin(cmd, rpd_clear, fb_d1, 0, 0, D1, D1); vkCmdEndRenderPass(cmd);
   pass_begin(cmd, rpd_clear, fb_atlas, 0, 0, ATLAS, ATLAS); vkCmdEndRenderPass(cmd);
   CHECK(vkEndCommandBuffer(cmd));
   CHECK(vkQueueSubmit(queue, 1, &(VkSubmitInfo){ST(SUBMIT_INFO), .commandBufferCount = 1, .pCommandBuffers = &cmd}, fence));
   CHECK(vkWaitForFences(dev, 1, &fence, VK_TRUE, UINT64_MAX));

   const uint32_t warm = frames / 5 < 4 ? 4 : frames / 5, count = cs->id == SUBMITS_MANY ? MAXCMD : 1;
   double *rec = calloc(frames, sizeof(double)), *sub = calloc(frames, sizeof(double));
   double *wait = calloc(frames, sizeof(double)), *tot = calloc(frames, sizeof(double));
   double *gpu = calloc(frames, sizeof(double)), *vstage = calloc(frames, sizeof(double));
   double *fstage = calloc(frames, sizeof(double));
   uint32_t ngpu = 0, nstage = 0, measured = 0, warmed = 0;
   double cpu0 = 0, wall0 = 0, warm_start = now_ms();
   while (measured < frames) {
      bool timing = warmed >= warm && now_ms() - warm_start >= warmup_ms;
      if (timing && !measured) { cpu0 = cpu_ms(); wall0 = now_ms(); }
      CHECK(vkResetFences(dev, 1, &fence));
      double t0 = now_ms(), t_rec = 0, t_sub = 0;
      for (uint32_t c = 0; c < count; c++) {
         double a = now_ms();
         CHECK(vkBeginCommandBuffer(cmds[c], &begin));
         first_pass_stamped = false;
         if (timestamps) {
            vkCmdResetQueryPool(cmds[c], queries, 0, 4);
            vkCmdWriteTimestamp(cmds[c], VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT, queries, 0);
         }
         record(cmds[c], cs->id);
         if (timestamps) vkCmdWriteTimestamp(cmds[c], VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, queries, 3);
         CHECK(vkEndCommandBuffer(cmds[c]));
         double b = now_ms();
         CHECK(vkQueueSubmit(queue, 1, &(VkSubmitInfo){ST(SUBMIT_INFO), .commandBufferCount = 1,
            .pCommandBuffers = &cmds[c]}, c + 1 == count ? fence : VK_NULL_HANDLE));
         t_rec += b - a; t_sub += now_ms() - b;
      }
      double t1 = now_ms();
      CHECK(vkWaitForFences(dev, 1, &fence, VK_TRUE, UINT64_MAX));
      double t2 = now_ms();
      if (timing) {
         rec[measured] = t_rec; sub[measured] = t_sub; wait[measured] = t2 - t1; tot[measured] = t2 - t0;
         if (timestamps) {
            uint64_t q[8] = {0}, mask = timestamp_bits == 64 ? UINT64_MAX : (UINT64_C(1) << timestamp_bits) - 1;
            VkResult qr = vkGetQueryPoolResults(dev, queries, 0, 4, sizeof(q), q, 16,
               VK_QUERY_RESULT_64_BIT | VK_QUERY_RESULT_WITH_AVAILABILITY_BIT);
            if (qr != VK_SUCCESS && qr != VK_NOT_READY) CHECK(qr);
            if (q[1] && q[7]) gpu[ngpu++] = ((q[6] - q[0]) & mask) * timestamp_period / 1e6;
            if (q[1] && q[3] && q[5]) {
               vstage[nstage] = ((q[2] - q[0]) & mask) * timestamp_period / 1e6;
               fstage[nstage++] = ((q[4] - q[0]) & mask) * timestamp_period / 1e6;
            }
         }
         measured++;
      } else warmed++;
   }
   double cpu = (cpu_ms() - cpu0) / frames, mean = (now_ms() - wall0) / frames;
   printf("{\"suite_version\":2,\"case\":\"%s\",\"group\":\"%s\",\"driver\":\"%s\",\"driver_info\":\"%s\","
          "\"driver_id\":%u,\"validation\":%s,\"work_scale\":%u,\"frames\":%u,\"warm_frames\":%u,"
          "\"record_ms\":%.4f,\"submit_ms\":%.4f,\"wait_ms\":%.4f,\"frame_ms\":%.4f,"
          "\"frame_mean_ms\":%.4f,\"cpu_ms\":%.4f,\"compile_ms\":%.1f,\"timestamps\":%s,",
          cs->name, cs->group, drv.driverName, drv.driverInfo, drv.driverID, validation ? "true" : "false",
          work_scale, frames, warmed, median(rec, frames), median(sub, frames), median(wait, frames),
          median(tot, frames), mean, cpu, t_compile, timestamps ? "true" : "false");
   if (ngpu == frames) printf("\"gpu_ms\":%.4f,", median(gpu, ngpu));
   else printf("\"gpu_ms\":null,");
   if (nstage == frames) printf("\"gpu_first_vertex_end_ms\":%.4f,\"gpu_first_fragment_end_ms\":%.4f,",
      median(vstage, nstage), median(fstage, nstage));
   else printf("\"gpu_first_vertex_end_ms\":null,\"gpu_first_fragment_end_ms\":null,");
   output_checksums(cs->id, cmds[0], fence);
   printf("}\n");
   CHECK(vkDeviceWaitIdle(dev));
   vkDestroyCommandPool(dev, cpool, NULL);
   vkDestroyFence(dev, fence, NULL);
   if (queries) vkDestroyQueryPool(dev, queries, NULL);
   vkDestroyDescriptorPool(dev, pool, NULL);
   VkPipeline pipelines[] = {p_main, p_alt, p_alpha, p_depth, p_compute};
   for (uint32_t i = 0; i < 5; i++) vkDestroyPipeline(dev, pipelines[i], NULL);
   for (uint32_t i = 0; i < shader_count; i++) vkDestroyShaderModule(dev, live_shaders[i], NULL);
   vkDestroyPipelineLayout(dev, layout, NULL);
   vkDestroyPipelineLayout(dev, clayout, NULL);
   vkDestroyDescriptorSetLayout(dev, dsl, NULL);
   vkDestroyDescriptorSetLayout(dev, cdsl, NULL);
   vkDestroySampler(dev, sampler, NULL);
   vkDestroyFramebuffer(dev, fb_main, NULL);
   vkDestroyFramebuffer(dev, fb_d1, NULL);
   vkDestroyFramebuffer(dev, fb_atlas, NULL);
   vkDestroyRenderPass(dev, rp_clear, NULL);
   vkDestroyRenderPass(dev, rp_load, NULL);
   vkDestroyRenderPass(dev, rpd_clear, NULL);
   vkDestroyRenderPass(dev, rpd_load, NULL);
   struct image *images[] = {&color0, &depth0, &depth1, &atlas, &tex, &tex_upload, &store};
   for (uint32_t i = 0; i < 7; i++) {
      vkDestroyImageView(dev, images[i]->view, NULL);
      vkDestroyImage(dev, images[i]->image, NULL);
      vkFreeMemory(dev, images[i]->memory, NULL);
   }
   for (uint32_t i = 0; i < buffer_count; i++) {
      vkUnmapMemory(dev, live_buffer_memory[i]);
      vkDestroyBuffer(dev, live_buffers[i], NULL);
      vkFreeMemory(dev, live_buffer_memory[i], NULL);
   }
   vkDestroyDevice(dev, NULL);
   vkDestroyInstance(inst, NULL);
   free(rec); free(sub); free(wait); free(tot); free(gpu); free(vstage); free(fstage); free(ext);
   return 0;
}
