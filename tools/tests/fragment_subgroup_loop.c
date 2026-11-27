/* Attachment-free fragment subgroup loop: 64 fragments, four buckets.
 * Each iteration should retire the first active lane and its matching bucket.
 * Comparative bucket oracle, not a maximal-reconvergence conformance test.
 * LIMEN_SUBGROUP_VERTEX points to fragment_subgroup_loop.vert.spv. */
#define main shader_pipeline_creation_main
#include "shader_pipelines.c"
#undef main

enum { WORDS = 16, MAX_VERTICES = 64 };

/* Build the reference from GPU-reported membership, never x-to-lane order.
 * Keep dumping on failure: the unresolved lanes are the useful evidence. */
static int validate(const uint32_t *data) {
    unsigned failures = 0;
    for (unsigned x = 0; x < MAX_VERTICES; x++) {
        const uint32_t *r = data + x * WORDS;
        uint32_t mask[4] = {0}, active[4] = {0};
        unsigned count = 0, iterations = 0;
        uint32_t first_lane[4] = {128,128,128,128};
        int valid = r[12] < MAX_VERTICES && r[13] < 128 && r[14] > 0 && r[14] <= 128;
        if (valid) {
            for (unsigned y = 0; y < MAX_VERTICES; y++) {
                const uint32_t *s = data + y * WORDS;
                if (s[12] != r[12]) continue;
                if (s[13] >= r[14]) { valid = 0; continue; }
                uint32_t bit = 1u << (s[13] % 32);
                if (active[s[13] / 32] & bit) valid = 0;
                active[s[13] / 32] |= bit;
                if (s[13] < first_lane[y % 4]) first_lane[y % 4] = s[13];
                if (y % 4 == x % 4) { mask[s[13] / 32] |= bit; count++; }
            }
        }
        for (unsigned b = 0; b < 4; b++)
            iterations += first_lane[b] <= first_lane[x % 4];
        valid = valid && r[0] == iterations && r[1] == count && r[2] == 1 &&
                r[3] == x % 4 && r[15] == r[3] &&
                !memcmp(mask, r + 4, sizeof(mask)) && !memcmp(active, r + 8, sizeof(active));
        printf("FRAGMENT:x=%u iterations=%u ballot_count=%u resolved=%u bucket=%u leader=%u lane=%u size=%u first=%u mask=%08x:%08x:%08x:%08x reference=%08x:%08x:%08x:%08x %s\n",
               x,r[0],r[1],r[2],r[3],r[12],r[13],r[14],r[15],r[4],r[5],r[6],r[7],
               mask[0],mask[1],mask[2],mask[3],valid ? "PASS" : "FAIL");
        failures += !valid;
    }
    printf("SUBGROUP_BUFFER_RESULT:%s fragments=%u failures=%u\n", failures ? "FAIL" : "PASS", MAX_VERTICES, failures);
    return failures ? 1 : 0;
}

static VkResult subgroup_pipeline(VkDevice device, VkPipelineLayout layout, VkRenderPass pass, VkShaderModule shader, VkPipeline *pipeline) {
    VkShaderModule vertex = module(device, getenv("LIMEN_SUBGROUP_VERTEX"));
    VkPipelineShaderStageCreateInfo stages[2] = {
        { .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_VERTEX_BIT, .module = vertex, .pName = "main" },
        { .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_FRAGMENT_BIT, .module = shader, .pName = "main" }
    };
    VkPipelineVertexInputStateCreateInfo vi = { .sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO };
    VkPipelineInputAssemblyStateCreateInfo ia = { .sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, .topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST };
    VkPipelineRasterizationStateCreateInfo rs = { .sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO, .lineWidth = 1.0f };
    VkViewport viewport = {0,0,64,1,0,1}; VkRect2D scissor = {{0,0},{64,1}};
    VkPipelineViewportStateCreateInfo vp = { .sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO, .viewportCount = 1, .pViewports = &viewport, .scissorCount = 1, .pScissors = &scissor };
    VkPipelineMultisampleStateCreateInfo ms = { .sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, .rasterizationSamples = VK_SAMPLE_COUNT_1_BIT };
    VkPipelineColorBlendStateCreateInfo cb = { .sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO };
    VkGraphicsPipelineCreateInfo info = { .sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO, .stageCount = 2, .pStages = stages, .pVertexInputState = &vi, .pInputAssemblyState = &ia, .pViewportState = &vp, .pMultisampleState = &ms, .pColorBlendState = &cb, .pRasterizationState = &rs, .layout = layout, .renderPass = pass };
    *pipeline = VK_NULL_HANDLE;
    VkResult result = vkCreateGraphicsPipelines(device, VK_NULL_HANDLE, 1, &info, NULL, pipeline);
    vkDestroyShaderModule(device, vertex, NULL); return result;
}

int main(int argc, char **argv) {
    if (argc == 3 && !strcmp(argv[1], "--validate")) {
        uint32_t data[MAX_VERTICES * WORDS];
        FILE *file = fopen(argv[2], "rb");
        if (!file) { perror(argv[2]); return 2; }
        size_t nread = fread(data, sizeof(data), 1, file);
        int extra = fgetc(file); fclose(file);
        if (nread != 1 || extra != EOF) return 2;
        return validate(data);
    }
    if (argc != 2 || !getenv("LIMEN_SUBGROUP_VERTEX")) { fprintf(stderr, "usage: fragment-subgroup-loop shader.spv; set LIMEN_SUBGROUP_VERTEX\n"); return 2; }
    int failed = 0;
    VkApplicationInfo app = { .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO, .pApplicationName = "Limen fragment divergent subgroup loop", .apiVersion = VK_API_VERSION_1_3 };
    const char *portability = VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
    VkInstanceCreateInfo ici = { .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo = &app };
#ifdef __APPLE__
    ici.flags = VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR; ici.enabledExtensionCount = 1; ici.ppEnabledExtensionNames = &portability;
#else
    (void)portability;
#endif
    VkInstance instance; CHECK(vkCreateInstance(&ici, NULL, &instance));
    VkPhysicalDevice physical; uint32_t n = 1; CHECK(vkEnumeratePhysicalDevices(instance, &n, &physical));
    if (n != 1) return 1;
    VkPhysicalDeviceVulkan11Properties p11 = { .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_PROPERTIES };
    VkPhysicalDeviceDriverProperties driver = { .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES, .pNext = &p11 };
    VkPhysicalDeviceProperties2 props = { .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext = &driver };
    vkGetPhysicalDeviceProperties2(physical, &props);
    printf("SUBGROUP_DEVICE:driverID=%u driverName=%s size=%u stages=0x%x operations=0x%x\n", driver.driverID, driver.driverName, p11.subgroupSize, p11.subgroupSupportedStages, p11.subgroupSupportedOperations); fflush(stdout);
    VkSubgroupFeatureFlags required = VK_SUBGROUP_FEATURE_BASIC_BIT | VK_SUBGROUP_FEATURE_BALLOT_BIT;
    VkPhysicalDeviceFeatures supported; vkGetPhysicalDeviceFeatures(physical, &supported);
    if (!(p11.subgroupSupportedStages & VK_SHADER_STAGE_FRAGMENT_BIT) ||
        (p11.subgroupSupportedOperations & required) != required || !supported.fragmentStoresAndAtomics) {
        fprintf(stderr, "required fragment subgroup/storage features unavailable\n"); return 2;
    }
    VkQueueFamilyProperties families[32]; n = 32; vkGetPhysicalDeviceQueueFamilyProperties(physical, &n, families);
    uint32_t family = 0; while (family < n && !(families[family].queueFlags & VK_QUEUE_GRAPHICS_BIT)) family++;
    if (family == n) return 1;
    float priority = 1;
    VkDeviceQueueCreateInfo qci = { .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, .queueFamilyIndex = family, .queueCount = 1, .pQueuePriorities = &priority };
    VkPhysicalDeviceFeatures features = { .fragmentStoresAndAtomics = VK_TRUE };
    VkDeviceCreateInfo dci = { .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .queueCreateInfoCount = 1, .pQueueCreateInfos = &qci, .pEnabledFeatures = &features };
    uint32_t ext_count = 0; CHECK(vkEnumerateDeviceExtensionProperties(physical, NULL, &ext_count, NULL));
    VkExtensionProperties *extensions = calloc(ext_count, sizeof(*extensions));
    CHECK(vkEnumerateDeviceExtensionProperties(physical, NULL, &ext_count, extensions));
    const char *subset = "VK_KHR_portability_subset";
    for (uint32_t i = 0; i < ext_count; i++) if (!strcmp(extensions[i].extensionName, subset)) {
        dci.enabledExtensionCount = 1; dci.ppEnabledExtensionNames = &subset;
    }
    free(extensions);
    VkDevice device; CHECK(vkCreateDevice(physical, &dci, NULL, &device));
    VkBufferCreateInfo bci = { .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .size = MAX_VERTICES * WORDS * 4, .usage = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT };
    VkBuffer buffer; CHECK(vkCreateBuffer(device, &bci, NULL, &buffer));
    VkMemoryRequirements req; vkGetBufferMemoryRequirements(device, buffer, &req);
    VkPhysicalDeviceMemoryProperties mem; vkGetPhysicalDeviceMemoryProperties(physical, &mem);
    uint32_t type = 0; VkMemoryPropertyFlags wanted = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
    while (type < mem.memoryTypeCount && (!(req.memoryTypeBits & (1u << type)) || (mem.memoryTypes[type].propertyFlags & wanted) != wanted)) type++;
    if (type == mem.memoryTypeCount) return 1;
    VkMemoryAllocateInfo ai = { .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, .allocationSize = req.size, .memoryTypeIndex = type };
    VkDeviceMemory allocation; CHECK(vkAllocateMemory(device, &ai, NULL, &allocation)); CHECK(vkBindBufferMemory(device, buffer, allocation, 0));
    uint32_t *data; CHECK(vkMapMemory(device, allocation, 0, VK_WHOLE_SIZE, 0, (void **)&data));
    VkDescriptorSetLayoutBinding binding = { .binding = 0, .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .descriptorCount = 1, .stageFlags = VK_SHADER_STAGE_FRAGMENT_BIT };
    VkDescriptorSetLayoutCreateInfo slci = { .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, .bindingCount = 1, .pBindings = &binding };
    VkDescriptorSetLayout set_layout; CHECK(vkCreateDescriptorSetLayout(device, &slci, NULL, &set_layout));
    VkPipelineLayoutCreateInfo lci = { .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO, .setLayoutCount = 1, .pSetLayouts = &set_layout };
    VkPipelineLayout layout; CHECK(vkCreatePipelineLayout(device, &lci, NULL, &layout));
    VkDescriptorPoolSize size = { VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1 };
    VkDescriptorPoolCreateInfo dpci = { .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, .maxSets = 1, .poolSizeCount = 1, .pPoolSizes = &size };
    VkDescriptorPool pool; CHECK(vkCreateDescriptorPool(device, &dpci, NULL, &pool));
    VkDescriptorSetAllocateInfo dai = { .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, .descriptorPool = pool, .descriptorSetCount = 1, .pSetLayouts = &set_layout };
    VkDescriptorSet set; CHECK(vkAllocateDescriptorSets(device, &dai, &set));
    VkDescriptorBufferInfo dbi = { buffer, 0, VK_WHOLE_SIZE };
    VkWriteDescriptorSet write = { .sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, .dstSet = set, .descriptorCount = 1, .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .pBufferInfo = &dbi };
    vkUpdateDescriptorSets(device, 1, &write, 0, NULL);
    VkSubpassDescription sub = { .pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS };
    VkRenderPassCreateInfo rpci = { .sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO, .subpassCount = 1, .pSubpasses = &sub };
    VkRenderPass pass; CHECK(vkCreateRenderPass(device, &rpci, NULL, &pass));
    VkFramebufferCreateInfo fci = { .sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO, .renderPass = pass, .width = 64, .height = 1, .layers = 1 };
    VkFramebuffer framebuffer; CHECK(vkCreateFramebuffer(device, &fci, NULL, &framebuffer));
    VkShaderModule shader = module(device, argv[1]); VkPipeline pipeline;
    VkResult result = subgroup_pipeline(device, layout, pass, shader, &pipeline);
    printf("SUBGROUP_PIPELINE:result=%d\n", result); fflush(stdout);
    if (result != VK_SUCCESS) return 1;
    if (result == VK_SUCCESS) {
        VkCommandPoolCreateInfo cpci = { .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, .queueFamilyIndex = family };
        VkCommandPool commands; CHECK(vkCreateCommandPool(device, &cpci, NULL, &commands));
        VkCommandBufferAllocateInfo cai = { .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, .commandPool = commands, .commandBufferCount = 1 };
        VkCommandBuffer command; CHECK(vkAllocateCommandBuffers(device, &cai, &command));
        VkQueue queue; vkGetDeviceQueue(device, family, 0, &queue);
        const uint32_t counts[] = {64};
        for (unsigned c = 0; c < sizeof(counts) / sizeof(*counts); c++) {
            memset(data, 0xcd, bci.size);
            VkCommandBufferBeginInfo begin = { .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO }; CHECK(vkBeginCommandBuffer(command, &begin));
            VkRenderPassBeginInfo rpbegin = { .sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, .renderPass = pass, .framebuffer = framebuffer, .renderArea = {{0,0},{64,1}} };
            vkCmdBeginRenderPass(command, &rpbegin, VK_SUBPASS_CONTENTS_INLINE);
            vkCmdBindPipeline(command, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline);
            vkCmdBindDescriptorSets(command, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &set, 0, NULL);
            vkCmdDraw(command, 3, 1, 0, 0); vkCmdEndRenderPass(command);
            VkMemoryBarrier barrier = { .sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER, .srcAccessMask = VK_ACCESS_SHADER_WRITE_BIT, .dstAccessMask = VK_ACCESS_HOST_READ_BIT };
            vkCmdPipelineBarrier(command, VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &barrier, 0, NULL, 0, NULL);
            CHECK(vkEndCommandBuffer(command));
            VkSubmitInfo submit = { .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &command };
            CHECK(vkQueueSubmit(queue, 1, &submit, VK_NULL_HANDLE)); CHECK(vkQueueWaitIdle(queue));
            const char *dump = getenv("LIMEN_SUBGROUP_DUMP");
            if (dump) {
                char path[4096];
                int length = snprintf(path, sizeof(path), "%s-%u.bin", dump, counts[c]);
                if (length < 0 || length >= (int)sizeof(path)) return 1;
                FILE *file = fopen(path, "wb"); if (!file) return 1;
                if (fwrite(data, WORDS * sizeof(*data), counts[c], file) != counts[c]) return 1;
                if (fclose(file)) return 1;
            }
            failed |= validate(data); fflush(stdout);
            CHECK(vkResetCommandPool(device, commands, 0));
        }
        vkDestroyCommandPool(device, commands, NULL); vkDestroyPipeline(device, pipeline, NULL);
    }
    vkDestroyShaderModule(device, shader, NULL); vkDestroyFramebuffer(device, framebuffer, NULL); vkDestroyRenderPass(device, pass, NULL);
    vkDestroyDescriptorPool(device, pool, NULL); vkDestroyPipelineLayout(device, layout, NULL); vkDestroyDescriptorSetLayout(device, set_layout, NULL);
    vkUnmapMemory(device, allocation); vkDestroyBuffer(device, buffer, NULL); vkFreeMemory(device, allocation, NULL);
    vkDestroyDevice(device, NULL); vkDestroyInstance(instance, NULL);
    return failed;
}
