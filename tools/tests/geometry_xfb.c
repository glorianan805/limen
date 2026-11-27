/* Native Vulkan diagnostic: no guest, no game state. The geometry SPIR-V is
 * supplied by the caller; use the local KSl dump to reproduce its compiler bug.
 * --draw checks three point-geometry invocations in exact primitive order;
 * --triangles switches that draw and the matching SPIR-V to one triangle
 * emitting three vertices. Neither
 * mode qualifies multi-stream transform feedback. --counter proves capture
 * resumes at byte 24 and End records byte 96. --separate-counters additionally
 * requires independent Begin source and End destination buffers/offsets.
 * --capacity resumes at byte 24 with only 48 bytes bound, proving that exactly
 * one more 24-byte record is captured and that End records the bounded byte 48.
 * --four-buffers uses independent strides, offsets and guard words; the
 * --probe-unadvertised diagnostic bypasses the property gate and cannot
 * qualify Vulkan support. --pause-resume uses different inputs while paused
 * so an overwrite cannot be hidden by identical data. */
#include <vulkan/vulkan.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>

#define CHECK(call) do { VkResult r = (call); if (r != VK_SUCCESS) { \
    fprintf(stderr, "%s: VkResult %d\n", #call, r); exit(1); } } while (0)

static VkShaderModuleCreateInfo load_shader(const char *path) {
    FILE *f = fopen(path, "rb");
    if (!f) exit(2);
    fseek(f, 0, SEEK_END);
    long size = ftell(f);
    rewind(f);
    if (size <= 0 || size % 4) exit(2);
    uint32_t *code = malloc((size_t)size);
    if (!code || fread(code, 1, (size_t)size, f) != (size_t)size) exit(2);
    fclose(f);
    return (VkShaderModuleCreateInfo){ .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        .codeSize = (size_t)size, .pCode = code };
}

static int has_device_extension(VkPhysicalDevice physical, const char *name) {
    uint32_t count = 0;
    CHECK(vkEnumerateDeviceExtensionProperties(physical, NULL, &count, NULL));
    VkExtensionProperties *extensions = calloc(count ? count : 1, sizeof(*extensions));
    if (!extensions) exit(2);
    CHECK(vkEnumerateDeviceExtensionProperties(physical, NULL, &count, extensions));
    int found = 0;
    for (uint32_t i = 0; i < count; ++i)
        found |= !strcmp(extensions[i].extensionName, name);
    free(extensions);
    return found;
}

static uint32_t dense_records = 0;
static void *buffer(VkPhysicalDevice physical, VkDevice device, VkBufferUsageFlags usage,
                    VkBuffer *buf, VkDeviceMemory *mem) {
    VkBufferCreateInfo bi = { .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
        .size = dense_records && (usage & VK_BUFFER_USAGE_TRANSFORM_FEEDBACK_BUFFER_BIT_EXT)
            ? (VkDeviceSize)(dense_records + 2) * 24 : 4096, .usage = usage };
    CHECK(vkCreateBuffer(device, &bi, NULL, buf));
    VkMemoryRequirements req;
    vkGetBufferMemoryRequirements(device, *buf, &req);
    VkPhysicalDeviceMemoryProperties props;
    vkGetPhysicalDeviceMemoryProperties(physical, &props);
    uint32_t type;
    for (type = 0; type < props.memoryTypeCount; ++type)
        if ((req.memoryTypeBits & (1u << type)) &&
            (props.memoryTypes[type].propertyFlags & (VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT |
             VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)) == (VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT |
             VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)) break;
    if (type == props.memoryTypeCount) exit(2);
    VkMemoryAllocateInfo ai = { .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize = req.size, .memoryTypeIndex = type };
    CHECK(vkAllocateMemory(device, &ai, NULL, mem));
    CHECK(vkBindBufferMemory(device, *buf, *mem, 0));
    void *mapped;
    CHECK(vkMapMemory(device, *mem, 0, VK_WHOLE_SIZE, 0, &mapped));
    return mapped;
}

typedef struct {
    VkShaderModule shader;
    VkDescriptorSetLayout set_layout;
    VkPipelineLayout layout;
    VkPipeline pipeline;
    VkDescriptorPool pool;
} ArgumentWriter;

/* Arguments are written by a compute shader, then consumed without the CPU
 * reading their contents. Keep its resources alive until queue completion. */
static ArgumentWriter write_arguments(VkDevice device, VkCommandBuffer cmd,
                                     VkBuffer arguments, const uint32_t configuration[3]) {
    ArgumentWriter writer = {0};
    VkShaderModuleCreateInfo shader = load_shader(getenv("LIMEN_XFB_ARGUMENT_WRITER"));
    CHECK(vkCreateShaderModule(device, &shader, NULL, &writer.shader));
    free((void *)shader.pCode);
    VkDescriptorSetLayoutBinding binding = { .binding = 0,
        .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .descriptorCount = 1,
        .stageFlags = VK_SHADER_STAGE_COMPUTE_BIT };
    VkDescriptorSetLayoutCreateInfo set = { .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
        .bindingCount = 1, .pBindings = &binding };
    CHECK(vkCreateDescriptorSetLayout(device, &set, NULL, &writer.set_layout));
    VkPushConstantRange range = { .stageFlags = VK_SHADER_STAGE_COMPUTE_BIT, .size = 12 };
    VkPipelineLayoutCreateInfo layout = { .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        .setLayoutCount = 1, .pSetLayouts = &writer.set_layout,
        .pushConstantRangeCount = 1, .pPushConstantRanges = &range };
    CHECK(vkCreatePipelineLayout(device, &layout, NULL, &writer.layout));
    VkComputePipelineCreateInfo pipeline = { .sType = VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
        .layout = writer.layout, .stage = { .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
            .stage = VK_SHADER_STAGE_COMPUTE_BIT, .module = writer.shader, .pName = "main" } };
    CHECK(vkCreateComputePipelines(device, VK_NULL_HANDLE, 1, &pipeline, NULL, &writer.pipeline));
    VkDescriptorPoolSize pool_size = { .type = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .descriptorCount = 1 };
    VkDescriptorPoolCreateInfo pool = { .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
        .maxSets = 1, .poolSizeCount = 1, .pPoolSizes = &pool_size };
    CHECK(vkCreateDescriptorPool(device, &pool, NULL, &writer.pool));
    VkDescriptorSetAllocateInfo allocate = { .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
        .descriptorPool = writer.pool, .descriptorSetCount = 1, .pSetLayouts = &writer.set_layout };
    VkDescriptorSet descriptor;
    CHECK(vkAllocateDescriptorSets(device, &allocate, &descriptor));
    VkDescriptorBufferInfo info = { .buffer = arguments, .range = VK_WHOLE_SIZE };
    VkWriteDescriptorSet update = { .sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
        .dstSet = descriptor, .descriptorCount = 1,
        .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .pBufferInfo = &info };
    vkUpdateDescriptorSets(device, 1, &update, 0, NULL);
    vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, writer.pipeline);
    vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, writer.layout, 0, 1, &descriptor, 0, NULL);
    vkCmdPushConstants(cmd, writer.layout, VK_SHADER_STAGE_COMPUTE_BIT, 0, 12, configuration);
    vkCmdDispatch(cmd, 1, 1, 1);
    return writer;
}

int main(int argc, char **argv) {
    if (argc < 4 || argc > 19) return 2;
    int four_buffers = 0;
    int probe_unadvertised = 0, pause_resume = 0;
    int counter_slot_one = 0;
    int append_draw = 0;
    int draw = 0;
    int triangles = 0;
    int separate_inputs = 0;
    int geometry_only = 0;
    int counter = 0;
    int separate_counters = 0;
    int capacity = 0;
    int indirect_byte_count = 0;
    int geometry_indirect = 0, geometry_indexed_indirect = 0;
    int geometry_indirect_count = 0, indirect_large = 0, count_max_limited = 0;
    int dynamic_stride = 0;
    int variable_emission = 0, whole_primitive = 0, vertex_only = 0;
    int first_vertex = 0, indexed_reuse = 0, instances = 0, input_fan = 0, input_strip = 0;
    int output_strip = 0;
    const char *tess_control = NULL;
    uint32_t tess_records = 0;
    int tess_gs = 0, tess_domain = 0;
    const char *cache_save = NULL;
    const char *cache_load = NULL;
    for (int argument = 4; argument < argc; ++argument) {
        if (!strncmp(argv[argument], "--tess-control=", 15)) {
            tess_control = argv[argument] + 15; draw = 1; counter = 1; geometry_only = 1;
        }
        else if (!strncmp(argv[argument], "--tess-records=", 15)) tess_records = (uint32_t)strtoul(argv[argument] + 15, NULL, 10);
        else if (!strncmp(argv[argument], "--tess-domain=", 14)) tess_domain = atoi(argv[argument] + 14);
        else if (!strcmp(argv[argument], "--tess-gs")) tess_gs = 1;
        else if (!strcmp(argv[argument], "--tess-compile-only")) draw = 0;
        else if (!strncmp(argv[argument], "--cache-save=", 13)) cache_save = argv[argument] + 13;
        else if (!strncmp(argv[argument], "--cache-load=", 13)) cache_load = argv[argument] + 13;
        else if (!strcmp(argv[argument], "--draw")) draw = 1;
        else if (!strcmp(argv[argument], "--four-buffers")) { four_buffers = 1; draw = 1; counter = 1; }
        else if (!strcmp(argv[argument], "--probe-unadvertised")) probe_unadvertised = 1;
        else if (!strcmp(argv[argument], "--counter-slot-one")) counter_slot_one = 1;
        else if (!strcmp(argv[argument], "--append-draw")) { append_draw = 1; counter = 1; draw = 1; }
        else if (!strcmp(argv[argument], "--pause-resume")) { pause_resume = 1; counter = 1; draw = 1; }
        else if (!strcmp(argv[argument], "--triangles")) triangles = 1;
        else if (!strcmp(argv[argument], "--separate-inputs")) separate_inputs = 1;
        else if (!strcmp(argv[argument], "--geometry-only")) geometry_only = 1;
        else if (!strcmp(argv[argument], "--counter")) counter = 1;
        else if (!strcmp(argv[argument], "--separate-counters")) {
            counter = 1;
            separate_counters = 1;
        }
        else if (!strcmp(argv[argument], "--capacity")) {
            counter = 1;
            capacity = 1;
        }
        else if (!strcmp(argv[argument], "--dynamic-stride")) dynamic_stride = 1;
        else if (!strcmp(argv[argument], "--variable-emission")) variable_emission = 1;
        else if (!strcmp(argv[argument], "--vertex-only")) vertex_only = 1;
        else if (!strcmp(argv[argument], "--first-vertex")) first_vertex = 1;
        else if (!strcmp(argv[argument], "--indexed-reuse")) indexed_reuse = 1;
        else if (!strcmp(argv[argument], "--instances")) instances = 1;
        else if (!strcmp(argv[argument], "--input-fan")) { input_fan = 1; triangles = 1; }
        else if (!strcmp(argv[argument], "--input-strip")) { input_strip = 1; triangles = 1; }
        else if (!strcmp(argv[argument], "--output-strip")) { output_strip = 1; triangles = 1; }
        else if (!strcmp(argv[argument], "--whole-primitive")) {
            whole_primitive = 1; capacity = 1; counter = 1;
        }
        else if (!strcmp(argv[argument], "--geometry-indirect")) geometry_indirect = 1;
        else if (!strcmp(argv[argument], "--geometry-indirect-count")) {
            geometry_indirect = 1;
            geometry_indirect_count = 1;
        }
        else if (!strcmp(argv[argument], "--count-max-limited")) count_max_limited = 1;
        else if (!strcmp(argv[argument], "--indirect-large")) {
            geometry_indirect = 1;
            indirect_large = 1;
        }
        else if (!strcmp(argv[argument], "--indirect-sparse-page")) {
            geometry_indirect = 1; indirect_large = 2; capacity = 1; counter = 1;
        }
        else if (!strcmp(argv[argument], "--indirect-oversized")) {
            geometry_indirect = 1; indirect_large = 3;
        }
        else if (!strcmp(argv[argument], "--indirect-long-sparse")) {
            geometry_indirect = 1; indirect_large = 4; capacity = 1; counter = 1;
        }
        else if (!strcmp(argv[argument], "--indirect-65537")) {
            geometry_indirect = 1; indirect_large = 5; capacity = 1; counter = 1;
        }
        else if (!strcmp(argv[argument], "--indirect-millions")) {
            geometry_indirect = 1; indirect_large = 6; capacity = 1; counter = 1;
        }
        else if (!strcmp(argv[argument], "--indirect-large-mixed")) {
            geometry_indirect = 1; indirect_large = 7; capacity = 1; counter = 1;
        }
        else if (!strcmp(argv[argument], "--indirect-dense-millions")) {
            geometry_indirect = 1; indirect_large = 8; counter = 1; dense_records = 2097153;
        }
        else if (!strcmp(argv[argument], "--indirect-dense-mixed")) {
            geometry_indirect = 1; indirect_large = 9; counter = 1; dense_records = 2097159;
        }
        else if (!strcmp(argv[argument], "--geometry-indexed-indirect")) {
            geometry_indirect = 1;
            geometry_indexed_indirect = 1;
        }
        else if (!strcmp(argv[argument], "--indirect-byte-count")) {
            draw = 1;
            counter = 1;
            indirect_byte_count = 1;
        }
        else return 2;
    }
    if (triangles && !draw) return 2;
    /* A capacity-limited triangle may capture three vertices or none. The
     * older fixture incorrectly treated one captured vertex as success. */
    if (capacity && triangles) whole_primitive = 1;
    if (cache_save && cache_load) return 2;
    if (cache_save || cache_load) {
        if (!draw || indirect_byte_count) return 2;
        geometry_only = 1;
    }
    VkApplicationInfo app = { .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .pApplicationName = getenv("LIMEN_FUTURE_TEST_APP") ? getenv("LIMEN_FUTURE_TEST_APP") : "limen-geometry-xfb-regression", .apiVersion = VK_API_VERSION_1_2 };
    VkInstanceCreateInfo ici = { .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        .pApplicationInfo = &app };
    VkInstance instance;
    CHECK(vkCreateInstance(&ici, NULL, &instance));
    uint32_t count = 1;
    VkPhysicalDevice physical;
    CHECK(vkEnumeratePhysicalDevices(instance, &count, &physical));
    if (!count) return 2;
    VkPhysicalDeviceTransformFeedbackFeaturesEXT xfb = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TRANSFORM_FEEDBACK_FEATURES_EXT };
    VkPhysicalDeviceExtendedDynamicStateFeaturesEXT extended_dynamic = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTENDED_DYNAMIC_STATE_FEATURES_EXT };
    if (dynamic_stride) xfb.pNext = &extended_dynamic;
    VkPhysicalDeviceMaintenance5FeaturesKHR maintenance5 = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MAINTENANCE_5_FEATURES_KHR, .pNext = &xfb };
    VkPhysicalDeviceVulkan12Features v12 = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES, .pNext = &maintenance5 };
    VkPhysicalDeviceFeatures2 features = { .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
        .pNext = &v12 };
    vkGetPhysicalDeviceFeatures2(physical, &features);
    if (geometry_indirect_count && !v12.drawIndirectCount) {
        fprintf(stderr, "NOT_SUPPORTED: drawIndirectCount is false; do not invoke the empty fork entry point\n");
        vkDestroyInstance(instance, NULL);
        return 2;
    }
    if (!features.features.geometryShader || !xfb.transformFeedback || !maintenance5.maintenance5) return 2;
    if (tess_control && (!features.features.tessellationShader || tess_records > 100 || tess_domain < 1 || tess_domain > 3)) return 2;
    if (dynamic_stride && !extended_dynamic.extendedDynamicState) return 2;
    VkPhysicalDeviceTransformFeedbackPropertiesEXT xfb_properties = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TRANSFORM_FEEDBACK_PROPERTIES_EXT };
    VkPhysicalDeviceProperties2 properties = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, .pNext = &xfb_properties };
    vkGetPhysicalDeviceProperties2(physical, &properties);
    if (probe_unadvertised && !four_buffers) return 2;
    if (counter_slot_one && (!four_buffers || pause_resume || capacity)) return 2;
    if (append_draw && (pause_resume || capacity || counter_slot_one || geometry_indirect)) return 2;
    if (pause_resume && (capacity || separate_inputs || separate_counters || geometry_indirect || triangles)) return 2;
    if (probe_unadvertised) puts("IMPLEMENTATION DIAGNOSTIC: exceeds advertised buffer limit; not Vulkan qualification");
    if (four_buffers && !probe_unadvertised && xfb_properties.maxTransformFeedbackBuffers < 4) {
        fprintf(stderr, "four separate XFB buffers required, driver reports %u\n",
            xfb_properties.maxTransformFeedbackBuffers);
        vkDestroyInstance(instance, NULL);
        return 1;
    }
    if (indirect_byte_count &&
        (!features.features.vertexPipelineStoresAndAtomics || !xfb_properties.transformFeedbackDraw))
        return 2;
    float priority = 1;
    VkDeviceQueueCreateInfo qi = { .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex = 0, .queueCount = 1, .pQueuePriorities = &priority };
    const char *exts[] = { "VK_KHR_portability_subset", VK_EXT_TRANSFORM_FEEDBACK_EXTENSION_NAME,
        VK_KHR_MAINTENANCE_5_EXTENSION_NAME, VK_EXT_PIPELINE_CREATION_FEEDBACK_EXTENSION_NAME,
        VK_EXT_EXTENDED_DYNAMIC_STATE_EXTENSION_NAME };
    const uint32_t skip_portability = !has_device_extension(physical, exts[0]);
    VkDeviceCreateInfo di = { .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .pNext = &features, .queueCreateInfoCount = 1, .pQueueCreateInfos = &qi,
        .enabledExtensionCount = (dynamic_stride ? 5 : (cache_save || cache_load) ? 4 : 3) - skip_portability,
        .ppEnabledExtensionNames = exts + skip_portability };
    VkDevice device;
    CHECK(vkCreateDevice(physical, &di, NULL, &device));
    VkQueue queue;
    vkGetDeviceQueue(device, 0, 0, &queue);
    VkShaderModuleCreateInfo shaders[] = {
        load_shader(argv[1]), load_shader(argv[2]), load_shader(argv[3]) };
    VkShaderModule modules[3];
    for (int i = 0; i < 3; ++i) CHECK(vkCreateShaderModule(device, &shaders[i], NULL, &modules[i]));
    VkPipelineShaderStageCreateInfo stages[] = {
        { .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_VERTEX_BIT,
          .module = modules[0], .pName = "main" },
        { .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_GEOMETRY_BIT,
          .module = modules[1], .pName = "main" } };
    VkShaderModuleCreateInfo tcs_info = {0};
    VkShaderModule tcs_module = VK_NULL_HANDLE;
    VkPipelineShaderStageCreateInfo tess_stages[4] = {0};
    if (tess_control) {
        tcs_info = load_shader(tess_control);
        CHECK(vkCreateShaderModule(device, &tcs_info, NULL, &tcs_module));
        tess_stages[0] = stages[0];
        tess_stages[1] = (VkPipelineShaderStageCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
            .stage = VK_SHADER_STAGE_TESSELLATION_CONTROL_BIT, .module = tcs_module, .pName = "main"};
        tess_stages[2] = (VkPipelineShaderStageCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
            .stage = VK_SHADER_STAGE_TESSELLATION_EVALUATION_BIT, .module = modules[1], .pName = "main"};
        tess_stages[3] = (VkPipelineShaderStageCreateInfo){.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
            .stage = VK_SHADER_STAGE_GEOMETRY_BIT, .module = modules[2], .pName = "main"};
    }
    VkPipelineLayoutCreateInfo li = { .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO };
    VkPipelineLayout layout;
    CHECK(vkCreatePipelineLayout(device, &li, NULL, &layout));
    VkSubpassDescription subpass = { .pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS };
    VkRenderPassCreateInfo ri = { .sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
        .subpassCount = 1, .pSubpasses = &subpass };
    VkRenderPass pass;
    CHECK(vkCreateRenderPass(device, &ri, NULL, &pass));
    VkVertexInputBindingDescription bindings[] = {
        { .binding = 0, .stride = separate_inputs ? 12 : 24 },
        { .binding = 1, .stride = 12 },
    };
    VkVertexInputAttributeDescription attrs[] = {
        { .location = 0, .binding = 0, .format = VK_FORMAT_R32G32B32_SFLOAT },
        { .location = 1, .binding = separate_inputs ? 1 : 0, .format = VK_FORMAT_R32G32B32_SFLOAT,
          .offset = separate_inputs ? 0 : 12 } };
    VkPipelineVertexInputStateCreateInfo vi = { .sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,
        .vertexBindingDescriptionCount = separate_inputs ? 2 : 1, .pVertexBindingDescriptions = bindings,
        .vertexAttributeDescriptionCount = 2, .pVertexAttributeDescriptions = attrs };
    VkPipelineInputAssemblyStateCreateInfo ia = { .sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
        .topology = triangles ? VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST : VK_PRIMITIVE_TOPOLOGY_POINT_LIST };
    if (input_fan) ia.topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_FAN;
    if (input_strip) ia.topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_STRIP;
    if (tess_control) ia.topology = VK_PRIMITIVE_TOPOLOGY_PATCH_LIST;
    VkViewport viewport = { .width = 64, .height = 64, .maxDepth = 1 };
    VkRect2D scissor = { .extent = {64, 64} };
    VkPipelineViewportStateCreateInfo vp = { .sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
        .viewportCount = 1, .pViewports = &viewport, .scissorCount = 1, .pScissors = &scissor };
    VkPipelineRasterizationStateCreateInfo rs = { .sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
        .rasterizerDiscardEnable = VK_FALSE, .lineWidth = 1 };
    VkPipelineMultisampleStateCreateInfo ms = { .sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
        .rasterizationSamples = VK_SAMPLE_COUNT_1_BIT };
    VkGraphicsPipelineCreateInfo pi = { .sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
        .stageCount = 2, .pStages = stages, .pVertexInputState = &vi, .pInputAssemblyState = &ia,
        .pViewportState = &vp, .pRasterizationState = &rs, .pMultisampleState = &ms,
        .layout = layout, .renderPass = pass };
    VkPipeline pipeline;
    VkPipelineTessellationStateCreateInfo tess_state = {.sType = VK_STRUCTURE_TYPE_PIPELINE_TESSELLATION_STATE_CREATE_INFO,
        .patchControlPoints = 3};
    if (tess_control) {
        pi.pStages = tess_stages; pi.stageCount = tess_gs ? 4 : 3; pi.pTessellationState = &tess_state;
    }
    if (vertex_only) pi.stageCount = 1;
    VkDynamicState dynamic = VK_DYNAMIC_STATE_VERTEX_INPUT_BINDING_STRIDE_EXT;
    VkPipelineDynamicStateCreateInfo dynamic_info = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO,
        .dynamicStateCount = 1, .pDynamicStates = &dynamic };
    if (dynamic_stride) {
        bindings[0].stride = 0;
        pi.pDynamicState = &dynamic_info;
    }
    VkPipelineCache pipeline_cache = VK_NULL_HANDLE;
    VkPipelineCacheCreateInfo cache_info = { .sType = VK_STRUCTURE_TYPE_PIPELINE_CACHE_CREATE_INFO };
    void *cache_bytes = NULL;
    if (cache_load) {
        FILE *file = fopen(cache_load, "rb");
        if (!file || fseek(file, 0, SEEK_END)) return 2;
        long length = ftell(file);
        if (length <= 32 || fseek(file, 0, SEEK_SET)) return 2;
        cache_bytes = malloc((size_t)length);
        if (!cache_bytes || fread(cache_bytes, 1, (size_t)length, file) != (size_t)length) return 2;
        if (fclose(file)) return 2;
        cache_info.initialDataSize = (size_t)length;
        cache_info.pInitialData = cache_bytes;
    }
    VkPipelineCreationFeedback stage_feedback[2] = {{0}, {0}};
    VkPipelineCreationFeedback pipeline_feedback = {0};
    VkPipelineCreationFeedbackCreateInfo feedback_info = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_CREATION_FEEDBACK_CREATE_INFO,
        .pPipelineCreationFeedback = &pipeline_feedback,
        .pipelineStageCreationFeedbackCount = pi.stageCount,
        .pPipelineStageCreationFeedbacks = stage_feedback };
    if (cache_save || cache_load) {
        CHECK(vkCreatePipelineCache(device, &cache_info, NULL, &pipeline_cache));
        pi.pNext = &feedback_info;
    }
    free(cache_bytes);
    CHECK(vkCreateGraphicsPipelines(device, pipeline_cache, 1, &pi, NULL, &pipeline));
    if (cache_load) {
        const VkPipelineCreationFeedbackFlags required =
            VK_PIPELINE_CREATION_FEEDBACK_VALID_BIT |
            VK_PIPELINE_CREATION_FEEDBACK_APPLICATION_PIPELINE_CACHE_HIT_BIT;
        for (int stage = 0; stage < 2; ++stage) {
            printf("cache reload stage %d feedback flags: 0x%x\n", stage, stage_feedback[stage].flags);
            if ((stage_feedback[stage].flags & required) != required) {
                fprintf(stderr, "cache reload recompiled stage %d; round-trip not verified\n", stage);
                return 1;
            }
        }
    }
    puts("ordinary-module geometry pipeline compiled");
    if (!geometry_only) {
        for (int i = 0; i < 2; ++i) {
            stages[i].module = VK_NULL_HANDLE;
            stages[i].pNext = &shaders[i];
        }
        VkPipeline control;
        CHECK(vkCreateGraphicsPipelines(device, VK_NULL_HANDLE, 1, &pi, NULL, &control));
        vkDestroyPipeline(device, control, NULL);
        puts("inline-module geometry pipeline compiled");
        pi.stageCount = 1;
        CHECK(vkCreateGraphicsPipelines(device, VK_NULL_HANDLE, 1, &pi, NULL, &control));
        vkDestroyPipeline(device, control, NULL);
        puts("inline-module vertex-only control compiled");
    }
    fflush(stdout);
    int status = 0;
    if (draw) {
        VkBuffer input, normal_input, output, counter_buffer = VK_NULL_HANDLE, counter_end_buffer;
        VkDeviceMemory input_mem, normal_input_mem, output_mem, counter_mem, counter_end_mem;
        float *src = buffer(physical, device, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &input, &input_mem);
        memset(src, 0, 4096);
        float *normal_src = separate_inputs
            ? buffer(physical, device, VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, &normal_input, &normal_input_mem)
            : src;
        float *dst = buffer(physical, device, VK_BUFFER_USAGE_TRANSFORM_FEEDBACK_BUFFER_BIT_EXT, &output, &output_mem);
        VkBuffer extra_outputs[3], extra_counters[3];
        VkDeviceMemory extra_output_mem[3], extra_counter_mem[3];
        float *extra_dst[3];
        uint32_t *extra_counter_dst[3];
        const uint32_t extra_strides[3] = {8, 12, 16};
        const VkDeviceSize extra_offsets[3] = {32, 64, 96};
        const VkDeviceSize extra_counter_offsets[3] = {16, 32, 48};
        if (four_buffers) for (int b = 0; b < 3; ++b) {
            extra_dst[b] = buffer(physical, device, VK_BUFFER_USAGE_TRANSFORM_FEEDBACK_BUFFER_BIT_EXT,
                &extra_outputs[b], &extra_output_mem[b]);
            memset(extra_dst[b], 0xa5, 4096);
            extra_counter_dst[b] = buffer(physical, device,
                VK_BUFFER_USAGE_TRANSFORM_FEEDBACK_COUNTER_BUFFER_BIT_EXT,
                &extra_counters[b], &extra_counter_mem[b]);
            memset(extra_counter_dst[b], 0xa5, 4096);
            extra_counter_dst[b][extra_counter_offsets[b] / 4] = extra_strides[b];
        }
        uint32_t *counter_dst = counter ? buffer(physical, device,
            VK_BUFFER_USAGE_TRANSFORM_FEEDBACK_COUNTER_BUFFER_BIT_EXT, &counter_buffer, &counter_mem) : NULL;
        uint32_t *counter_end_dst = separate_counters ? buffer(physical, device,
            VK_BUFFER_USAGE_TRANSFORM_FEEDBACK_COUNTER_BUFFER_BIT_EXT,
            &counter_end_buffer, &counter_end_mem) : counter_dst;
        VkBuffer seen_buffer = VK_NULL_HANDLE;
        VkDeviceMemory seen_mem = VK_NULL_HANDLE;
        uint32_t *seen_dst = NULL;
        VkDescriptorSetLayout seen_set_layout = VK_NULL_HANDLE;
        VkPipelineLayout seen_pipeline_layout = VK_NULL_HANDLE;
        VkPipeline seen_pipeline = VK_NULL_HANDLE;
        VkDescriptorPool seen_pool = VK_NULL_HANDLE;
        VkDescriptorSet seen_set = VK_NULL_HANDLE;
        if (indirect_byte_count) {
            seen_dst = buffer(physical, device, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
                &seen_buffer, &seen_mem);
            *seen_dst = 0;

            VkDescriptorSetLayoutBinding seen_binding = {
                .binding = 0, .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
                .descriptorCount = 1, .stageFlags = VK_SHADER_STAGE_VERTEX_BIT };
            VkDescriptorSetLayoutCreateInfo seen_set_info = {
                .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
                .bindingCount = 1, .pBindings = &seen_binding };
            CHECK(vkCreateDescriptorSetLayout(device, &seen_set_info, NULL, &seen_set_layout));
            VkPipelineLayoutCreateInfo seen_layout_info = {
                .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
                .setLayoutCount = 1, .pSetLayouts = &seen_set_layout };
            CHECK(vkCreatePipelineLayout(device, &seen_layout_info, NULL, &seen_pipeline_layout));

            VkPipelineShaderStageCreateInfo seen_stage = {
                .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                .stage = VK_SHADER_STAGE_VERTEX_BIT, .module = modules[2], .pName = "main" };
            VkPipelineVertexInputStateCreateInfo seen_vi = {
                .sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO };
            VkPipelineRasterizationStateCreateInfo seen_rs = rs;
            seen_rs.rasterizerDiscardEnable = VK_TRUE;
            VkGraphicsPipelineCreateInfo seen_pi = pi;
            seen_pi.stageCount = 1;
            seen_pi.pStages = &seen_stage;
            seen_pi.pVertexInputState = &seen_vi;
            seen_pi.pRasterizationState = &seen_rs;
            seen_pi.layout = seen_pipeline_layout;
            CHECK(vkCreateGraphicsPipelines(device, VK_NULL_HANDLE, 1, &seen_pi, NULL, &seen_pipeline));

            VkDescriptorPoolSize seen_pool_size = {
                .type = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .descriptorCount = 1 };
            VkDescriptorPoolCreateInfo seen_pool_info = {
                .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
                .maxSets = 1, .poolSizeCount = 1, .pPoolSizes = &seen_pool_size };
            CHECK(vkCreateDescriptorPool(device, &seen_pool_info, NULL, &seen_pool));
            VkDescriptorSetAllocateInfo seen_alloc = {
                .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
                .descriptorPool = seen_pool, .descriptorSetCount = 1,
                .pSetLayouts = &seen_set_layout };
            CHECK(vkAllocateDescriptorSets(device, &seen_alloc, &seen_set));
            VkDescriptorBufferInfo seen_buffer_info = {
                .buffer = seen_buffer, .offset = 0, .range = sizeof(uint32_t) };
            VkWriteDescriptorSet seen_write = {
                .sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, .dstSet = seen_set,
                .dstBinding = 0, .descriptorCount = 1,
                .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
                .pBufferInfo = &seen_buffer_info };
            vkUpdateDescriptorSets(device, 1, &seen_write, 0, NULL);
        }
        float expected[36] = { 1, 2, 3, 4, 5, 6, 7, 8, 9,
            10, 11, 12, 13, 14, 15, 16, 17, 18 };
        const uint32_t records = tess_control ? tess_records : instances || input_fan || input_strip || output_strip ? 6u : 3u;
        if (separate_inputs) {
            const float positions[] = { 1, 2, 3, 7, 8, 9, 13, 14, 15 };
            const float normals[] = { 4, 5, 6, 10, 11, 12, 16, 17, 18 };
            memcpy(src, positions, sizeof(positions));
            memcpy(normal_src, normals, sizeof(normals));
        } else {
            memcpy(src, expected, 18 * sizeof(float));
        }
        if (first_vertex) {
            memmove(src + 30, src, 18 * sizeof(float));
            memset(src, 0, 30 * sizeof(float));
        }
        if (input_fan || input_strip) {
            for (int i = 0; i < 6; ++i) src[18 + i] = (float)(19 + i);
            memcpy(expected + 18, expected + (input_fan ? 0 : 12), 6 * sizeof(float));
            memcpy(expected + 24, expected + (input_fan ? 12 : 6), 6 * sizeof(float));
            memcpy(expected + 30, src + 18, 6 * sizeof(float));
        }
        if (instances) for (int i = 0; i < 18; ++i) expected[18 + i] = expected[i] + 100;
        if (output_strip) {
            memcpy(expected + 18, expected + 12, 6 * sizeof(float));
            memcpy(expected + 24, expected + 6, 6 * sizeof(float));
            memcpy(expected + 30, expected, 6 * sizeof(float));
        }
        if (indexed_reuse) {
            float saved[18]; memcpy(saved, expected, sizeof(saved));
            memcpy(expected, saved + 12, 6 * sizeof(float));
            memcpy(expected + 6, saved, 6 * sizeof(float));
            memcpy(expected + 12, saved + 12, 6 * sizeof(float));
        }
        /* Invocation 0 emits twice, invocation 1 emits nothing, invocation 2
         * emits once. Equal total output hides holes unless order is checked. */
        if (variable_emission) memcpy(expected + 6, expected, 6 * sizeof(float));
        memset(dst, 0xcd, dense_records ? (size_t)(dense_records + 2) * 24 : 4096);
        VkBuffer argument_buffer = VK_NULL_HANDLE, index_buffer = VK_NULL_HANDLE;
        VkDeviceMemory argument_memory = VK_NULL_HANDLE, index_memory = VK_NULL_HANDLE;
        ArgumentWriter argument_writer = {0};
        if (indexed_reuse) {
            uint32_t *indices = buffer(physical, device, VK_BUFFER_USAGE_INDEX_BUFFER_BIT,
                &index_buffer, &index_memory);
            indices[0] = 2; indices[1] = 0; indices[2] = 2;
        }
        if (geometry_indirect) {
            buffer(physical, device, VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT |
                VK_BUFFER_USAGE_TRANSFER_DST_BIT | VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,
                &argument_buffer, &argument_memory);
            /* Leave five wrong vertices before the real input: firstVertex or
             * signed baseVertex must actually reach the vertex shader. */
            memmove(src + 30, src, sizeof(expected));
            memset(src, 0, 30 * sizeof(float));
            if (geometry_indexed_indirect) {
                uint32_t *indices = buffer(physical, device, VK_BUFFER_USAGE_INDEX_BUFFER_BIT,
                    &index_buffer, &index_memory);
                indices[0] = 99; indices[1] = 99;
                indices[2] = 7; indices[3] = 8; indices[4] = 9;
            }
        }
        VkDeviceSize counter_begin_offset = separate_counters ? 16 : 0;
        VkDeviceSize counter_end_offset = separate_counters ? 32 : 0;
        if (counter) counter_dst[counter_begin_offset / sizeof(uint32_t)] = 24;
        if (separate_counters)
            counter_end_dst[counter_end_offset / sizeof(uint32_t)] = 0xdeadbeef;
        VkFramebufferCreateInfo fi = { .sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
            .renderPass = pass, .width = 64, .height = 64, .layers = 1 };
        VkFramebuffer framebuffer;
        CHECK(vkCreateFramebuffer(device, &fi, NULL, &framebuffer));
        VkCommandPoolCreateInfo pci = { .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO };
        VkCommandPool pool;
        CHECK(vkCreateCommandPool(device, &pci, NULL, &pool));
        VkCommandBufferAllocateInfo cai = { .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
            .commandPool = pool, .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY, .commandBufferCount = 1 };
        VkCommandBuffer cmd;
        CHECK(vkAllocateCommandBuffers(device, &cai, &cmd));
        VkCommandBufferBeginInfo cbi = { .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO };
        CHECK(vkBeginCommandBuffer(cmd, &cbi));
        if (geometry_indirect) {
            /* Two padded records, empty then real. Update is executed on the
             * GPU; CPU contents of argument_memory deliberately stay unused. */
            uint32_t arguments[24] = {0};
            arguments[8] = 3; arguments[9] = 1;
            if (indirect_large) arguments[8] = indirect_large >= 6 ? 2097153 : indirect_large == 5 ? 65537 : indirect_large == 4 ? 4097 : indirect_large == 3 ? UINT32_MAX : indirect_large == 2 ? 1025 : 128;
            if (indirect_large == 3) arguments[9] = UINT32_MAX;
            arguments[10] = geometry_indexed_indirect ? 2 : 5;
            arguments[11] = geometry_indexed_indirect ? (uint32_t)-2 : 3;
            if (geometry_indexed_indirect) arguments[12] = 3;
            if (indirect_large == 7 || indirect_large == 9) {
                arguments[0] = 3; arguments[1] = 1;
                arguments[2] = 5; arguments[3] = 3;
            }
            if (indirect_large == 9) {
                arguments[16] = 3; arguments[17] = 1;
                arguments[18] = 5; arguments[19] = 3;
            }
            if (geometry_indirect_count) memcpy(arguments + 16, arguments + 8, 8 * sizeof(uint32_t));
            if (geometry_indirect_count && !getenv("LIMEN_XFB_ARGUMENT_WRITER")) {
                /* The third padded record is excluded by the GPU-written count.
                 * A driver that ignores the count would append extra output. */
                const uint32_t count_value = count_max_limited ? UINT32_MAX : 2;
                vkCmdUpdateBuffer(cmd, argument_buffer, 128, sizeof(count_value), &count_value);
            }
            int compute_written = getenv("LIMEN_XFB_ARGUMENT_WRITER") != NULL;
            if (compute_written) {
                const uint32_t configuration[] = {
                    (uint32_t)geometry_indexed_indirect, count_max_limited ? 2u : (uint32_t)geometry_indirect_count, (uint32_t)indirect_large };
                argument_writer = write_arguments(device, cmd, argument_buffer, configuration);
            } else vkCmdUpdateBuffer(cmd, argument_buffer, 16, sizeof(arguments), arguments);
            VkBufferMemoryBarrier ready = { .sType = VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER,
                .srcAccessMask = compute_written ? VK_ACCESS_SHADER_WRITE_BIT : VK_ACCESS_TRANSFER_WRITE_BIT,
                .dstAccessMask = VK_ACCESS_INDIRECT_COMMAND_READ_BIT,
                .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
                .buffer = argument_buffer, .offset = 0, .size = VK_WHOLE_SIZE };
            vkCmdPipelineBarrier(cmd, compute_written ? VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT : VK_PIPELINE_STAGE_TRANSFER_BIT,
                VK_PIPELINE_STAGE_DRAW_INDIRECT_BIT, 0, 0, NULL, 1, &ready, 0, NULL);
        }
        VkRenderPassBeginInfo rbi = { .sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
            .renderPass = pass, .framebuffer = framebuffer, .renderArea = scissor };
        vkCmdBeginRenderPass(cmd, &rbi, VK_SUBPASS_CONTENTS_INLINE);
        vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline);
        VkDeviceSize offset = 0, size = dense_records ? (VkDeviceSize)(dense_records + 1) * 24 : capacity ? 48 : 4096;
        if (dynamic_stride) {
            PFN_vkCmdBindVertexBuffers2EXT bind2 = (PFN_vkCmdBindVertexBuffers2EXT)
                vkGetDeviceProcAddr(device, "vkCmdBindVertexBuffers2EXT");
            if (!bind2 || separate_inputs) return 2;
            VkDeviceSize vertex_size = 4096, stride = 24;
            bind2(cmd, 0, 1, &input, &offset, &vertex_size, &stride);
        } else if (separate_inputs) {
            VkBuffer inputs[] = { input, normal_input };
            VkDeviceSize input_offsets[] = { 0, 0 };
            vkCmdBindVertexBuffers(cmd, 0, 2, inputs, input_offsets);
        } else {
            vkCmdBindVertexBuffers(cmd, 0, 1, &input, &offset);
        }
        PFN_vkCmdBindTransformFeedbackBuffersEXT bind_xfb = (PFN_vkCmdBindTransformFeedbackBuffersEXT)
            vkGetDeviceProcAddr(device, "vkCmdBindTransformFeedbackBuffersEXT");
        PFN_vkCmdBeginTransformFeedbackEXT begin_xfb = (PFN_vkCmdBeginTransformFeedbackEXT)
            vkGetDeviceProcAddr(device, "vkCmdBeginTransformFeedbackEXT");
        PFN_vkCmdEndTransformFeedbackEXT end_xfb = (PFN_vkCmdEndTransformFeedbackEXT)
            vkGetDeviceProcAddr(device, "vkCmdEndTransformFeedbackEXT");
        PFN_vkCmdDrawIndirectByteCountEXT draw_indirect_byte_count =
            (PFN_vkCmdDrawIndirectByteCountEXT)
                vkGetDeviceProcAddr(device, "vkCmdDrawIndirectByteCountEXT");
        if (!bind_xfb || !begin_xfb || !end_xfb ||
            (indirect_byte_count && !draw_indirect_byte_count)) return 2;
        bind_xfb(cmd, 0, 1, &output, &offset, &size);
        if (four_buffers) {
            VkDeviceSize sizes[3] = {64, 96, 128};
            /* Split updates exercise firstBinding and preserve earlier bindings. */
            bind_xfb(cmd, 1, 1, extra_outputs, extra_offsets, sizes);
            bind_xfb(cmd, 2, 2, extra_outputs + 1, extra_offsets + 1, sizes + 1);
        }
        VkBuffer all_counters[4] = {counter_buffer};
        VkDeviceSize all_counter_offsets[4] = {counter_begin_offset};
        if (four_buffers) for (int b = 0; b < 3; ++b) {
            all_counters[b + 1] = extra_counters[b];
            all_counter_offsets[b + 1] = extra_counter_offsets[b];
        }
        begin_xfb(cmd, counter_slot_one ? 1 : 0,
            counter_slot_one ? 3 : four_buffers ? 4 : counter ? 1 : 0,
            counter ? all_counters + counter_slot_one : NULL,
            counter ? all_counter_offsets + counter_slot_one : NULL);
        if (geometry_indexed_indirect) {
            vkCmdBindIndexBuffer(cmd, index_buffer, 0, VK_INDEX_TYPE_UINT32);
            if (geometry_indirect_count) {
                PFN_vkCmdDrawIndexedIndirectCount draw_count = (PFN_vkCmdDrawIndexedIndirectCount)
                    vkGetDeviceProcAddr(device, "vkCmdDrawIndexedIndirectCount");
                if (!draw_count) return 2;
                draw_count(cmd, argument_buffer, 16, argument_buffer, 128, count_max_limited ? 2 : 3, 32);
            } else vkCmdDrawIndexedIndirect(cmd, argument_buffer, 16, 2, 32);
        } else if (geometry_indirect_count) {
            PFN_vkCmdDrawIndirectCount draw_count = (PFN_vkCmdDrawIndirectCount)
                vkGetDeviceProcAddr(device, "vkCmdDrawIndirectCount");
            if (!draw_count) return 2;
            draw_count(cmd, argument_buffer, 16, argument_buffer, 128, count_max_limited ? 2 : 3, 32);
        } else if (geometry_indirect) {
            vkCmdDrawIndirect(cmd, argument_buffer, 16, indirect_large == 9 ? 3 : 2, 32);
        } else {
            if (indexed_reuse) {
                vkCmdBindIndexBuffer(cmd, index_buffer, 0, VK_INDEX_TYPE_UINT32);
                vkCmdDrawIndexed(cmd, 3, 1, 0, 0, 0);
            } else vkCmdDraw(cmd, input_fan || input_strip ? 4 : 3, instances ? 2 : 1,
                first_vertex ? 5 : 0, 0);
        }
        if (append_draw) vkCmdDraw(cmd, 3, 1, 0, 0);
        VkBuffer *end_counter = separate_counters ? &counter_end_buffer : &counter_buffer;
        if (four_buffers) end_xfb(cmd, 0, 4, all_counters, all_counter_offsets);
        else end_xfb(cmd, 0, counter ? 1 : 0, counter ? end_counter : NULL,
            counter ? &counter_end_offset : NULL);
        vkCmdEndRenderPass(cmd);
        if (pause_resume) {
            VkMemoryBarrier resume_barrier = { .sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
                .srcAccessMask = VK_ACCESS_TRANSFORM_FEEDBACK_COUNTER_WRITE_BIT_EXT,
                .dstAccessMask = VK_ACCESS_TRANSFORM_FEEDBACK_COUNTER_READ_BIT_EXT };
            vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFORM_FEEDBACK_BIT_EXT,
                VK_PIPELINE_STAGE_TRANSFORM_FEEDBACK_BIT_EXT, 0, 1, &resume_barrier,
                0, NULL, 0, NULL);
            vkCmdBeginRenderPass(cmd, &rbi, VK_SUBPASS_CONTENTS_INLINE);
            vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline);
            VkDeviceSize paused_input_offset = 256;
            vkCmdBindVertexBuffers(cmd, 0, 1, &input, &paused_input_offset);
            vkCmdDraw(cmd, 3, 1, 0, 0); /* Paused: must neither write nor advance counters. */
            vkCmdBindVertexBuffers(cmd, 0, 1, &input, &offset);
            begin_xfb(cmd, 0, four_buffers ? 4 : 1, all_counters, all_counter_offsets);
            vkCmdDraw(cmd, 3, 1, 0, 0);
            end_xfb(cmd, 0, four_buffers ? 4 : 1, all_counters, all_counter_offsets);
            vkCmdEndRenderPass(cmd);
        }
        if (indirect_byte_count) {
            VkMemoryBarrier counter_barrier = {
                .sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
                .srcAccessMask = VK_ACCESS_TRANSFORM_FEEDBACK_COUNTER_WRITE_BIT_EXT,
                .dstAccessMask = VK_ACCESS_INDIRECT_COMMAND_READ_BIT };
            vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFORM_FEEDBACK_BIT_EXT,
                VK_PIPELINE_STAGE_DRAW_INDIRECT_BIT, 0, 1, &counter_barrier,
                0, NULL, 0, NULL);
            vkCmdBeginRenderPass(cmd, &rbi, VK_SUBPASS_CONTENTS_INLINE);
            vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, seen_pipeline);
            vkCmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS,
                seen_pipeline_layout, 0, 1, &seen_set, 0, NULL);
            draw_indirect_byte_count(cmd, 1, 0, *end_counter, counter_end_offset, 24, 24);
            vkCmdEndRenderPass(cmd);
        }
        VkMemoryBarrier barrier = { .sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
            .srcAccessMask = VK_ACCESS_TRANSFORM_FEEDBACK_WRITE_BIT_EXT |
                (counter ? VK_ACCESS_TRANSFORM_FEEDBACK_COUNTER_WRITE_BIT_EXT : 0) |
                (indirect_byte_count ? VK_ACCESS_SHADER_WRITE_BIT : 0),
            .dstAccessMask = VK_ACCESS_HOST_READ_BIT };
        VkPipelineStageFlags host_source_stage = VK_PIPELINE_STAGE_TRANSFORM_FEEDBACK_BIT_EXT |
            (indirect_byte_count ? VK_PIPELINE_STAGE_VERTEX_SHADER_BIT : 0);
        vkCmdPipelineBarrier(cmd, host_source_stage,
            VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &barrier, 0, NULL, 0, NULL);
        CHECK(vkEndCommandBuffer(cmd));
        VkSubmitInfo si = { .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &cmd };
        CHECK(vkQueueSubmit(queue, 1, &si, VK_NULL_HANDLE));
        CHECK(vkQueueWaitIdle(queue));
        VkMappedMemoryRange invalidate = { .sType = VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE,
            .memory = output_mem, .offset = 0, .size = VK_WHOLE_SIZE };
        CHECK(vkInvalidateMappedMemoryRanges(device, 1, &invalidate));
        if (four_buffers) for (int b = 0; b < 3; ++b) {
            invalidate.memory = extra_output_mem[b];
            CHECK(vkInvalidateMappedMemoryRanges(device, 1, &invalidate));
            invalidate.memory = extra_counter_mem[b];
            CHECK(vkInvalidateMappedMemoryRanges(device, 1, &invalidate));
            const uint32_t captured_records = whole_primitive ? 0u : capacity ? 1u : (pause_resume || append_draw) ? 6u : records;
            for (uint32_t v = 0; v < captured_records; ++v) {
                uint32_t word = (uint32_t)(extra_offsets[b] / 4) +
                    (uint32_t)(v + 1) * extra_strides[b] / 4 + (extra_strides[b] / 4 - 1);
                float want = expected[(v % records) * 6 + b] + (float)((b + 1) * 10);
                if (extra_dst[b][word] != want) {
                    fprintf(stderr, "XFB buffer %d record %u: expected %f, got %f\n",
                        b + 1, v, want, extra_dst[b][word]);
                    status = 1;
                }
            }
            if (extra_counter_dst[b][extra_counter_offsets[b] / 4] != (captured_records + 1u) * extra_strides[b]) {
                fprintf(stderr, "XFB buffer %d counter incorrect\n", b + 1);
                status = 1;
            }
            for (uint32_t word = 0; word < 1024; ++word) {
                uint32_t first = (uint32_t)(extra_offsets[b] / 4) + extra_strides[b] / 4;
                uint32_t relative = word >= first ? word - first : UINT32_MAX;
                int written = relative != UINT32_MAX &&
                    relative / (extra_strides[b] / 4) < captured_records &&
                    relative % (extra_strides[b] / 4) == extra_strides[b] / 4 - 1;
                uint32_t bits;
                memcpy(&bits, extra_dst[b] + word, sizeof(bits));
                if (!written && bits != 0xa5a5a5a5) {
                    fprintf(stderr, "XFB buffer %d guard word %u overwritten\n", b + 1, word);
                    status = 1;
                    break;
                }
                if (word != extra_counter_offsets[b] / 4 && extra_counter_dst[b][word] != 0xa5a5a5a5) {
                    fprintf(stderr, "XFB counter %d guard word %u overwritten\n", b + 1, word);
                    status = 1;
                    break;
                }
            }
        }
        if (counter) {
            invalidate.memory = counter_mem;
            CHECK(vkInvalidateMappedMemoryRanges(device, 1, &invalidate));
        }
        if (separate_counters) {
            invalidate.memory = counter_end_mem;
            CHECK(vkInvalidateMappedMemoryRanges(device, 1, &invalidate));
        }
        if (indirect_byte_count) {
            invalidate.memory = seen_mem;
            CHECK(vkInvalidateMappedMemoryRanges(device, 1, &invalidate));
            if (*seen_dst != 3) {
                fprintf(stderr, "XFB indirect byte-count consumer: expected 3 vertices, got %u\n",
                    *seen_dst);
                status = 1;
            }
        }
        const int xfb_start = counter && !counter_slot_one ? 6 : 0;
        const int expected_values = dense_records ? (int)dense_records * 6 : whole_primitive ? 0 : capacity ? 6 : (pause_resume || append_draw) ? 36 : (int)records * 6;
        for (int i = 0; !tess_control && i < expected_values; ++i) {
            uint32_t vertex = (uint32_t)(i / 6);
            if (indirect_large == 9 && vertex >= 3)
                vertex -= vertex < 2097156 ? 3 : 2097156;
            float want = dense_records && i % 6 == 0 ? (float)(vertex + 5)
                : dense_records && i % 6 == 3 ? 3.0f
                : expected[i % (dense_records ? 6 : records * 6)];
            if (want != dst[xfb_start + i]) {
                fprintf(stderr, "XFB[%d]: expected %g, got %g\n", xfb_start + i, want, dst[xfb_start + i]);
                status = 1; break;
            }
        }
        if (tess_control) for (uint32_t record = 0; record < records; ++record) {
            const float *v = dst + xfb_start + record * 6;
            int valid = v[0] >= 0 && v[0] <= 1 && v[1] >= 0 && v[1] <= 1 && v[2] >= 0 && v[2] <= 1;
            if (tess_domain == 1) valid &= fabsf(v[0] + v[1] + v[2] - 1) < 0.00001f;
            else valid &= v[2] == 0;
            valid &= v[3] == 0 && v[4] == 1 && v[5] == 1;
            if (!valid) { fprintf(stderr, "TES capture record %u has wrong coordinates/patch/payload\n", record); status = 1; break; }
        }
        if (capacity || dense_records || tess_control) {
            uint32_t *bits = (uint32_t *)dst;
            for (int i = xfb_start + expected_values; i < xfb_start + expected_values + 6; ++i) {
                if (bits[i] != 0xcdcdcdcd) {
                    fprintf(stderr, "XFB capacity overflow at float slot %d: got 0x%08x\n", i, bits[i]);
                    status = 1;
                }
            }
        }
        const uint32_t expected_end_counter = dense_records ? 24 + dense_records * 24 : whole_primitive ? 24 : capacity ? 48 : (pause_resume || append_draw) ? 168 : counter_slot_one ? 72 : 24 + records * 24;
        if (counter && counter_end_dst[counter_end_offset / sizeof(uint32_t)] != expected_end_counter) {
            fprintf(stderr, "XFB End counter: expected byte %u, got %u\n", expected_end_counter,
                counter_end_dst[counter_end_offset / sizeof(uint32_t)]);
            status = 1;
        }
        if (separate_counters && counter_dst[counter_begin_offset / sizeof(uint32_t)] != 24) {
            fprintf(stderr, "XFB Begin source mutated: expected byte 24, got %u\n",
                counter_dst[counter_begin_offset / sizeof(uint32_t)]);
            status = 1;
        }
        if (!status) puts(indirect_byte_count ? "transform-feedback saved byte-count consumer passed"
            : capacity ? "transform-feedback capacity limit passed" : triangles
            ? (separate_counters ? "triangle transform-feedback separate counters passed"
                : counter ? "triangle transform-feedback counter resume passed" : "triangle transform-feedback records passed")
            : (separate_counters ? "point transform-feedback separate counters passed"
                : counter ? "point transform-feedback counter resume passed" : "point transform-feedback primitive order passed"));
        vkDestroyCommandPool(device, pool, NULL);
        if (geometry_indirect) {
            if (argument_writer.pipeline) {
                vkDestroyPipeline(device, argument_writer.pipeline, NULL);
                vkDestroyPipelineLayout(device, argument_writer.layout, NULL);
                vkDestroyDescriptorPool(device, argument_writer.pool, NULL);
                vkDestroyDescriptorSetLayout(device, argument_writer.set_layout, NULL);
                vkDestroyShaderModule(device, argument_writer.shader, NULL);
            }
            vkDestroyBuffer(device, argument_buffer, NULL);
            vkFreeMemory(device, argument_memory, NULL);
        }
        if (geometry_indexed_indirect || indexed_reuse) {
            vkDestroyBuffer(device, index_buffer, NULL);
            vkFreeMemory(device, index_memory, NULL);
        }
        vkDestroyFramebuffer(device, framebuffer, NULL);
        if (four_buffers) for (int b = 0; b < 3; ++b) {
            vkDestroyBuffer(device, extra_outputs[b], NULL);
            vkFreeMemory(device, extra_output_mem[b], NULL);
            vkDestroyBuffer(device, extra_counters[b], NULL);
            vkFreeMemory(device, extra_counter_mem[b], NULL);
        }
        vkDestroyBuffer(device, input, NULL); vkDestroyBuffer(device, output, NULL);
        vkFreeMemory(device, input_mem, NULL); vkFreeMemory(device, output_mem, NULL);
        if (counter) {
            vkDestroyBuffer(device, counter_buffer, NULL);
            vkFreeMemory(device, counter_mem, NULL);
        }
        if (separate_counters) {
            vkDestroyBuffer(device, counter_end_buffer, NULL);
            vkFreeMemory(device, counter_end_mem, NULL);
        }
        if (separate_inputs) {
            vkDestroyBuffer(device, normal_input, NULL);
            vkFreeMemory(device, normal_input_mem, NULL);
        }
        if (indirect_byte_count) {
            vkDestroyDescriptorPool(device, seen_pool, NULL);
            vkDestroyPipeline(device, seen_pipeline, NULL);
            vkDestroyPipelineLayout(device, seen_pipeline_layout, NULL);
            vkDestroyDescriptorSetLayout(device, seen_set_layout, NULL);
            vkDestroyBuffer(device, seen_buffer, NULL);
            vkFreeMemory(device, seen_mem, NULL);
        }
    }
    if (cache_save && !status) {
        size_t size = 0;
        CHECK(vkGetPipelineCacheData(device, pipeline_cache, &size, NULL));
        if (size <= 32) return 1;
        void *data = malloc(size);
        if (!data) return 2;
        CHECK(vkGetPipelineCacheData(device, pipeline_cache, &size, data));
        FILE *file = fopen(cache_save, "wb");
        if (!file || fwrite(data, 1, size, file) != size || fclose(file)) return 2;
        free(data);
        printf("serialized populated pipeline cache: %zu bytes\n", size);
    }
    if (pipeline_cache) vkDestroyPipelineCache(device, pipeline_cache, NULL);
    vkDestroyPipeline(device, pipeline, NULL);
    vkDestroyRenderPass(device, pass, NULL);
    vkDestroyPipelineLayout(device, layout, NULL);
    for (int i = 0; i < 3; ++i) { vkDestroyShaderModule(device, modules[i], NULL); free((void *)shaders[i].pCode); }
    if (tcs_module) { vkDestroyShaderModule(device, tcs_module, NULL); free((void *)tcs_info.pCode); }
    vkDestroyDevice(device, NULL);
    vkDestroyInstance(instance, NULL);
    return status;
}
