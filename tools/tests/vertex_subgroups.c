/* Offscreen subgroup correctness. Group by GPU-reported broadcast leader;
 * the CPU reference never assumes a vertex-to-subgroup assignment. */
#define main shader_pipeline_creation_main
#include "shader_pipelines.c"
#undef main

enum { WORDS = 40, MAX_VERTICES = 129 };

static VkResult subgroup_pipeline(VkDevice device, VkPipelineLayout layout, VkRenderPass pass, VkShaderModule shader, VkPipeline *pipeline) {
    VkPipelineShaderStageCreateInfo stage = { .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_VERTEX_BIT, .module = shader, .pName = "main" };
    VkPipelineVertexInputStateCreateInfo vi = { .sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO };
    VkPipelineInputAssemblyStateCreateInfo ia = { .sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, .topology = VK_PRIMITIVE_TOPOLOGY_POINT_LIST };
    VkPipelineRasterizationStateCreateInfo rs = { .sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO, .rasterizerDiscardEnable = VK_TRUE, .lineWidth = 1.0f };
    VkGraphicsPipelineCreateInfo info = { .sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO, .stageCount = 1, .pStages = &stage, .pVertexInputState = &vi, .pInputAssemblyState = &ia, .pRasterizationState = &rs, .layout = layout, .renderPass = pass };
    *pipeline = VK_NULL_HANDLE;
    return vkCreateGraphicsPipelines(device, VK_NULL_HANDLE, 1, &info, NULL, pipeline);
}

static void equal(uint32_t vertex, unsigned field, uint32_t got, uint32_t expected) {
    if (got != expected) {
        fprintf(stderr, "SUBGROUP_MISMATCH:vertex=%u field=%u got=%u expected=%u\n", vertex, field, got, expected);
        exit(1);
    }
}

static void reference(uint32_t *data, uint32_t count, int minimal) {
    for (uint32_t v = 0; v < count; v++) {
        uint32_t *r = data + v * WORDS;
        uint32_t leader = r[0], lane = r[1];
        if (leader >= count || (!minimal && lane >= 32)) exit(1);
        uint32_t mask = 0, odd = 0, total = 0, maximum = 0, members = 0;
        uint32_t inclusive = 0, exclusive = 0, incmax = 0, excmax = 0;
        uint32_t branchmask = 0, branchsum = 0, branchmax = 0, branchleader = UINT32_MAX;
        uint32_t bi = 0, be = 0, bim = 0, bem = 0;
        unsigned elections = 0, branch_elections = 0;
        for (uint32_t w = 0; w < count; w++) {
            uint32_t *s = data + w * WORDS;
            if (s[0] != leader) continue;
            uint32_t x = 17 + 13 * w;
            total += x; if (x > maximum) maximum = x;
            members++; elections += s[6];
            equal(w, 3, s[3], r[3]);
            if (minimal) continue;
            uint32_t l = s[1]; if (l >= 32 || (mask & (1u << l))) exit(1);
            mask |= 1u << l; odd |= (l & 1) ? 1u << l : 0;
            if (l <= lane) { inclusive += x; if (x > incmax) incmax = x; }
            if (l < lane) { exclusive += x; if (x > excmax) excmax = x; }
            if (!(w & 1)) {
                branchmask |= 1u << l; branchsum += x;
                if (x > branchmax) branchmax = x;
                branch_elections += s[22];
                if (branchleader == UINT32_MAX || l < data[branchleader * WORDS + 1]) branchleader = w;
                if (l <= lane) { bi += x; if (x > bim) bim = x; }
                if (l < lane) { be += x; if (x > bem) bem = x; }
            }
        }
        equal(v, 4, r[4], total); equal(v, 5, r[5], maximum);
        equal(v, 6, elections, 1); equal(v, 7, r[7], leader);
        equal(v, 3, (uint32_t)__builtin_popcount(r[3]), members);
        equal(v, 32, r[32], 0);
        if (minimal) continue;
        equal(v, 2, r[2], 32); equal(v, 3, r[3], mask);
        equal(v, 0, data[leader * WORDS + 1], (uint32_t)__builtin_ctz(mask));
        equal(v, 6, r[6], lane == (uint32_t)__builtin_ctz(mask));
        equal(v, 8, r[8], inclusive); equal(v, 9, r[9], exclusive);
        equal(v, 10, r[10], incmax); equal(v, 11, r[11], excmax);
        uint32_t lt = (1u << lane) - 1, le = lt | (1u << lane);
        equal(v, 12, r[12], 1u << lane); equal(v, 13, r[13], ~lt);
        equal(v, 14, r[14], ~le); equal(v, 15, r[15], le); equal(v, 16, r[16], lt);
        equal(v, 17, r[17], odd); equal(v, 29, r[29], lane);
        equal(v, 30, r[30], 1); equal(v, 31, r[31], odd != 0);
        equal(v, 33, r[33], 0);
        if (!(v & 1)) {
            equal(v, 18, r[18], lane); equal(v, 19, r[19], branchmask);
            equal(v, 20, r[20], branchsum); equal(v, 21, r[21], branchmax);
            equal(v, 22, branch_elections, 1);
            equal(v, 22, r[22], lane == (uint32_t)__builtin_ctz(branchmask));
            equal(v, 23, r[23], branchleader); equal(v, 28, r[28], branchleader);
            equal(v, 24, r[24], bi); equal(v, 25, r[25], be);
            equal(v, 26, r[26], bim); equal(v, 27, r[27], bem);
            equal(v, 34, r[34], 0);
        }
    }
}

int main(int argc, char **argv) {
    if (argc != 4) { fprintf(stderr, "usage: vertex-subgroups shader.spv minimal expected-create-result\n"); return 2; }
    int minimal = atoi(argv[2]), expected = atoi(argv[3]);
    VkApplicationInfo app = { .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO, .pApplicationName = "Limen vertex subgroup correctness", .apiVersion = VK_API_VERSION_1_3 };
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
    VkQueueFamilyProperties families[32]; n = 32; vkGetPhysicalDeviceQueueFamilyProperties(physical, &n, families);
    uint32_t family = 0; while (family < n && !(families[family].queueFlags & VK_QUEUE_GRAPHICS_BIT)) family++;
    if (family == n) return 1;
    float priority = 1;
    VkDeviceQueueCreateInfo qci = { .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, .queueFamilyIndex = family, .queueCount = 1, .pQueuePriorities = &priority };
    VkPhysicalDeviceFeatures features = { .vertexPipelineStoresAndAtomics = VK_TRUE };
    VkPhysicalDeviceVulkan12Features f12 = { .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES, .subgroupBroadcastDynamicId = VK_TRUE };
    VkDeviceCreateInfo dci = { .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .pNext = &f12, .queueCreateInfoCount = 1, .pQueueCreateInfos = &qci, .pEnabledFeatures = &features };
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
    VkDescriptorSetLayoutBinding binding = { .binding = 0, .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .descriptorCount = 1, .stageFlags = VK_SHADER_STAGE_VERTEX_BIT };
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
    VkFramebufferCreateInfo fci = { .sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO, .renderPass = pass, .width = 1, .height = 1, .layers = 1 };
    VkFramebuffer framebuffer; CHECK(vkCreateFramebuffer(device, &fci, NULL, &framebuffer));
    VkShaderModule shader = module(device, argv[1]); VkPipeline pipeline;
    VkResult result = subgroup_pipeline(device, layout, pass, shader, &pipeline);
    printf("SUBGROUP_PIPELINE:result=%d expected=%d minimal=%d\n", result, expected, minimal); fflush(stdout);
    if (result != expected) return 1;
    if (result == VK_SUCCESS) {
        VkCommandPoolCreateInfo cpci = { .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, .queueFamilyIndex = family };
        VkCommandPool commands; CHECK(vkCreateCommandPool(device, &cpci, NULL, &commands));
        VkCommandBufferAllocateInfo cai = { .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, .commandPool = commands, .commandBufferCount = 1 };
        VkCommandBuffer command; CHECK(vkAllocateCommandBuffers(device, &cai, &command));
        VkQueue queue; vkGetDeviceQueue(device, family, 0, &queue);
        const uint32_t counts[] = {1, 3, 17, 31, 32, 33, 65, 97, 129};
        for (unsigned c = 0; c < sizeof(counts) / sizeof(*counts); c++) {
            memset(data, 0xcd, bci.size);
            VkCommandBufferBeginInfo begin = { .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO }; CHECK(vkBeginCommandBuffer(command, &begin));
            VkRenderPassBeginInfo rpbegin = { .sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, .renderPass = pass, .framebuffer = framebuffer, .renderArea = {{0,0},{1,1}} };
            vkCmdBeginRenderPass(command, &rpbegin, VK_SUBPASS_CONTENTS_INLINE);
            vkCmdBindPipeline(command, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline);
            vkCmdBindDescriptorSets(command, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &set, 0, NULL);
            vkCmdDraw(command, counts[c], 1, 0, 0); vkCmdEndRenderPass(command);
            VkMemoryBarrier barrier = { .sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER, .srcAccessMask = VK_ACCESS_SHADER_WRITE_BIT, .dstAccessMask = VK_ACCESS_HOST_READ_BIT };
            vkCmdPipelineBarrier(command, VK_PIPELINE_STAGE_VERTEX_SHADER_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &barrier, 0, NULL, 0, NULL);
            CHECK(vkEndCommandBuffer(command));
            VkSubmitInfo submit = { .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &command };
            CHECK(vkQueueSubmit(queue, 1, &submit, VK_NULL_HANDLE)); CHECK(vkQueueWaitIdle(queue));
            reference(data, counts[c], minimal);
            const char *dump = getenv("LIMEN_SUBGROUP_DUMP");
            if (dump) {
                char path[4096];
                int length = snprintf(path, sizeof(path), "%s-%u.bin", dump, counts[c]);
                if (length < 0 || length >= (int)sizeof(path)) return 1;
                FILE *file = fopen(path, "wb"); if (!file) return 1;
                if (fwrite(data, WORDS * sizeof(*data), counts[c], file) != counts[c]) return 1;
                if (fclose(file)) return 1;
            }
            printf("SUBGROUP_CPU_REFERENCE_OK:vertices=%u minimal=%d\n", counts[c], minimal); fflush(stdout);
            CHECK(vkResetCommandPool(device, commands, 0));
        }
        vkDestroyCommandPool(device, commands, NULL); vkDestroyPipeline(device, pipeline, NULL);
    }
    vkDestroyShaderModule(device, shader, NULL); vkDestroyFramebuffer(device, framebuffer, NULL); vkDestroyRenderPass(device, pass, NULL);
    vkDestroyDescriptorPool(device, pool, NULL); vkDestroyPipelineLayout(device, layout, NULL); vkDestroyDescriptorSetLayout(device, set_layout, NULL);
    vkUnmapMemory(device, allocation); vkDestroyBuffer(device, buffer, NULL); vkFreeMemory(device, allocation, NULL);
    vkDestroyDevice(device, NULL); vkDestroyInstance(instance, NULL);
    return 0;
}
