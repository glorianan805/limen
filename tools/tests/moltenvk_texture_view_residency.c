/* Native Vulkan/MoltenVK regression for texture-view residency.
 *
 * A non-identity VkImageView component mapping forces MoltenVK to create an
 * MTLTexture view. The view is then referenced indirectly through a Metal
 * argument buffer by the fragment shader. With MTLResidencySet enabled, the
 * actual view allocation must be resident independently of the base texture.
 */
#include <vulkan/vulkan.h>

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define WIDTH 32u
#define HEIGHT 32u

#define CHECK(call) do { \
    VkResult _result = (call); \
    if (_result != VK_SUCCESS) { \
        fprintf(stderr, "%s failed: VkResult=%d line=%d\n", #call, _result, __LINE__); \
        return 2; \
    } \
} while (0)

static uint32_t memory_type(VkPhysicalDevice physical,
                            uint32_t bits,
                            VkMemoryPropertyFlags required) {
    VkPhysicalDeviceMemoryProperties properties;
    vkGetPhysicalDeviceMemoryProperties(physical, &properties);
    for (uint32_t i = 0; i < properties.memoryTypeCount; ++i) {
        if ((bits & (1u << i)) &&
            (properties.memoryTypes[i].propertyFlags & required) == required) {
            return i;
        }
    }
    fprintf(stderr, "no memory type for flags=0x%x\n", required);
    exit(2);
}

static VkShaderModule shader_module(VkDevice device, const char *path) {
    FILE *file = fopen(path, "rb");
    if (!file) { perror(path); exit(2); }
    fseek(file, 0, SEEK_END);
    long size = ftell(file);
    rewind(file);
    if (size <= 0 || (size % 4)) exit(2);
    uint32_t *code = malloc((size_t)size);
    if (!code || fread(code, 1, (size_t)size, file) != (size_t)size) exit(2);
    fclose(file);
    VkShaderModuleCreateInfo info = {
        .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        .codeSize = (size_t)size,
        .pCode = code,
    };
    VkShaderModule module = VK_NULL_HANDLE;
    VkResult result = vkCreateShaderModule(device, &info, NULL, &module);
    free(code);
    if (result != VK_SUCCESS) {
        fprintf(stderr, "vkCreateShaderModule failed: %d\n", result);
        exit(2);
    }
    return module;
}

static void create_image(VkPhysicalDevice physical,
                         VkDevice device,
                         VkImageUsageFlags usage,
                         VkImage *image,
                         VkDeviceMemory *memory) {
    VkImageCreateInfo info = {
        .sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
        .imageType = VK_IMAGE_TYPE_2D,
        .format = VK_FORMAT_R8G8B8A8_UNORM,
        .extent = { WIDTH, HEIGHT, 1 },
        .mipLevels = 1,
        .arrayLayers = 1,
        .samples = VK_SAMPLE_COUNT_1_BIT,
        .tiling = VK_IMAGE_TILING_OPTIMAL,
        .usage = usage,
        .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
        .initialLayout = VK_IMAGE_LAYOUT_UNDEFINED,
    };
    if (vkCreateImage(device, &info, NULL, image) != VK_SUCCESS) exit(2);
    VkMemoryRequirements requirements;
    vkGetImageMemoryRequirements(device, *image, &requirements);
    VkMemoryAllocateInfo allocation = {
        .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize = requirements.size,
        .memoryTypeIndex = memory_type(physical, requirements.memoryTypeBits,
                                       VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT),
    };
    if (vkAllocateMemory(device, &allocation, NULL, memory) != VK_SUCCESS) exit(2);
    if (vkBindImageMemory(device, *image, *memory, 0) != VK_SUCCESS) exit(2);
}

static void create_readback(VkPhysicalDevice physical,
                            VkDevice device,
                            VkBuffer *buffer,
                            VkDeviceMemory *memory,
                            uint8_t **mapped,
                            VkBufferUsageFlags usage) {
    VkBufferCreateInfo info = {
        .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
        .size = WIDTH * HEIGHT * 4,
        .usage = usage,
        .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
    };
    if (vkCreateBuffer(device, &info, NULL, buffer) != VK_SUCCESS) exit(2);
    VkMemoryRequirements requirements;
    vkGetBufferMemoryRequirements(device, *buffer, &requirements);
    VkMemoryAllocateInfo allocation = {
        .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize = requirements.size,
        .memoryTypeIndex = memory_type(physical, requirements.memoryTypeBits,
            VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT),
    };
    if (vkAllocateMemory(device, &allocation, NULL, memory) != VK_SUCCESS) exit(2);
    if (vkBindBufferMemory(device, *buffer, *memory, 0) != VK_SUCCESS) exit(2);
    if (vkMapMemory(device, *memory, 0, VK_WHOLE_SIZE, 0, (void **)mapped) != VK_SUCCESS) exit(2);
}

int main(int argc, char **argv) {
    int topology_probe = argc == 5 && strcmp(argv[3], "--geometry-topology") == 0;
    int packed_probe = argc == 5 && strcmp(argv[3], "--packed-vertex") == 0;
    VkFormat packed_format = VK_FORMAT_UNDEFINED;
    if (packed_probe) {
        const char *format = getenv("TEST_PACKED_FORMAT");
        if (!format) return 2;
        packed_format = (VkFormat)atoi(format);
        if (packed_format < VK_FORMAT_A2R10G10B10_UNORM_PACK32 ||
            packed_format > VK_FORMAT_A2B10G10R10_SSCALED_PACK32) return 2;
    }
    VkPrimitiveTopology effective = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST;
    VkPrimitiveTopology created = effective;
    unsigned topology_count = 0;
    int topology_dynamic = 0, topology_indexed = 0, topology_direct = 0;
    if (topology_probe) {
        const char *a = getenv("TEST_CREATED_TOPOLOGY"), *b = getenv("TEST_EFFECTIVE_TOPOLOGY");
        const char *d = getenv("TEST_DYNAMIC_TOPOLOGY"), *m = getenv("TEST_DRAW_MODE");
        if (!a || !b || !d || !m) return 2;
        created = (VkPrimitiveTopology)atoi(a); effective = (VkPrimitiveTopology)atoi(b);
        if (created < VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST || created > VK_PRIMITIVE_TOPOLOGY_TRIANGLE_FAN ||
            effective < VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST || effective > VK_PRIMITIVE_TOPOLOGY_TRIANGLE_FAN ||
            (strcmp(d, "0") && strcmp(d, "1"))) return 2;
        topology_dynamic = !strcmp(d, "1");
        topology_indexed = !strcmp(m, "indexed") || !strcmp(m, "indexed-indirect");
        topology_direct = !strcmp(m, "direct") || !strcmp(m, "indexed");
        if (!topology_direct && strcmp(m, "indirect") && strcmp(m, "indexed-indirect")) return 2;
        topology_count = effective == VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST ? 6 : 4;
        printf("created=%u effective=%u dynamic=%d mode=%s vertices=%u\n",
               created, effective, topology_dynamic, m, topology_count);
    }
    int restart = argc == 4 && strcmp(argv[3], "--adjacency-indirect-restart") == 0;
    int negative_base = argc == 4 && strcmp(argv[3], "--adjacency-indirect-negative-base") == 0;
    int nonindexed_large = argc == 4 && strcmp(argv[3], "--adjacency-nonindexed-large") == 0;
    int nonindexed_multi = argc == 4 && strcmp(argv[3], "--adjacency-nonindexed-multi") == 0;
    int nonindexed_direct = argc == 4 && strcmp(argv[3], "--adjacency-nonindexed-direct") == 0;
    int geometry_fan = argc == 5 && (strcmp(argv[3], "--geometry-fan-indirect") == 0 ||
        strcmp(argv[3], "--geometry-fan-indexed-indirect") == 0);
    int geometry_indexed = topology_indexed || (argc == 5 && (strcmp(argv[3], "--geometry-indexed-indirect") == 0 ||
        strcmp(argv[3], "--geometry-fan-indexed-indirect") == 0));
    int geometry_raster = (packed_probe && getenv("TEST_PACKED_GS") && atoi(getenv("TEST_PACKED_GS"))) || topology_probe || geometry_fan || geometry_indexed || (argc == 5 && strcmp(argv[3], "--geometry-indirect") == 0);
    int nonindexed = (geometry_raster && !geometry_indexed) || nonindexed_direct || nonindexed_large || nonindexed_multi ||
        (argc == 4 && strcmp(argv[3], "--adjacency-nonindexed") == 0);
    int multi_draw = nonindexed_multi || (argc == 4 && strcmp(argv[3], "--adjacency-indirect-multi-draw") == 0);
    int adjacency_indirect = packed_probe || geometry_raster || nonindexed || restart || negative_base || multi_draw ||
        (argc == 4 && strcmp(argv[3], "--adjacency-indirect") == 0);
    if (argc != 3 && !adjacency_indirect) {
        fprintf(stderr, "usage: %s vertex.spv fragment.spv [--adjacency-indirect]\n", argv[0]);
        return 2;
    }

    VkApplicationInfo app = {
        .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .pApplicationName = "limen-moltenvk-texture-view-residency",
        .apiVersion = VK_API_VERSION_1_3,
    };
    VkInstanceCreateInfo instance_info = {
        .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        .pApplicationInfo = &app,
        .flags = VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,
    };
    VkInstance instance = VK_NULL_HANDLE;
    CHECK(vkCreateInstance(&instance_info, NULL, &instance));
    uint32_t physical_count = 1;
    VkPhysicalDevice physical = VK_NULL_HANDLE;
    CHECK(vkEnumeratePhysicalDevices(instance, &physical_count, &physical));
    if (!physical_count || physical == VK_NULL_HANDLE) return 2;

    uint32_t family_count = 0;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &family_count, NULL);
    VkQueueFamilyProperties *families = calloc(family_count, sizeof(*families));
    if (!families) return 2;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &family_count, families);
    uint32_t queue_family = UINT32_MAX;
    for (uint32_t i = 0; i < family_count; ++i) {
        if (families[i].queueCount && (families[i].queueFlags & VK_QUEUE_GRAPHICS_BIT)) {
            queue_family = i;
            break;
        }
    }
    free(families);
    if (queue_family == UINT32_MAX) return 2;

    float priority = 1.0f;
    VkDeviceQueueCreateInfo queue_info = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex = queue_family,
        .queueCount = 1,
        .pQueuePriorities = &priority,
    };
    VkPhysicalDeviceSynchronization2Features sync2 = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_SYNCHRONIZATION_2_FEATURES,
        .synchronization2 = VK_TRUE,
    };
    VkPhysicalDeviceExtendedDynamicStateFeaturesEXT dynamic_features = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTENDED_DYNAMIC_STATE_FEATURES_EXT,
    };
    if (topology_probe) {
        VkPhysicalDeviceFeatures2 features = {
            .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
            .pNext = &dynamic_features,
        };
        vkGetPhysicalDeviceFeatures2(physical, &features);
        if (!dynamic_features.extendedDynamicState || !features.features.geometryShader) {
            fprintf(stderr, "geometry/dynamic topology unsupported\n"); return 2;
        }
        sync2.pNext = &dynamic_features;
    }
    const char *xfb_size_text = getenv("TEST_XFB_CAPTURE_BYTES");
    VkDeviceSize xfb_size = xfb_size_text ? strtoul(xfb_size_text, NULL, 10) : 0;
    if (xfb_size_text && (!xfb_size || xfb_size > WIDTH * HEIGHT * 4)) return 2;
    const char *extensions[] = { "VK_KHR_portability_subset", "VK_EXT_transform_feedback" };
    VkPhysicalDeviceTransformFeedbackFeaturesEXT xfb_features = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TRANSFORM_FEEDBACK_FEATURES_EXT,
        .pNext = &sync2, .transformFeedback = VK_TRUE,
    };
    VkPhysicalDeviceFeatures enabled_features = {
        .geometryShader = adjacency_indirect, .multiDrawIndirect = multi_draw,
    };
    VkDeviceCreateInfo device_info = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .pNext = xfb_size ? (void *)&xfb_features : (void *)&sync2,
        .queueCreateInfoCount = 1,
        .pQueueCreateInfos = &queue_info,
        .enabledExtensionCount = xfb_size ? 2u : 1u,
        .ppEnabledExtensionNames = extensions,
        .pEnabledFeatures = &enabled_features,
    };
    VkDevice device = VK_NULL_HANDLE;
    CHECK(vkCreateDevice(physical, &device_info, NULL, &device));
    VkQueue queue = VK_NULL_HANDLE;
    vkGetDeviceQueue(device, queue_family, 0, &queue);
    VkBuffer xfb_output = VK_NULL_HANDLE, xfb_counter = VK_NULL_HANDLE;
    VkDeviceMemory xfb_memory = VK_NULL_HANDLE, counter_memory = VK_NULL_HANDLE;
    uint8_t *xfb_bytes = NULL, *counter_bytes = NULL;
    if (xfb_size) {
        create_readback(physical, device, &xfb_output, &xfb_memory, &xfb_bytes, VK_BUFFER_USAGE_TRANSFORM_FEEDBACK_BUFFER_BIT_EXT);
        create_readback(physical, device, &xfb_counter, &counter_memory, &counter_bytes, VK_BUFFER_USAGE_TRANSFORM_FEEDBACK_COUNTER_BUFFER_BIT_EXT);
        memset(xfb_bytes, 0xcd, WIDTH * HEIGHT * 4); memset(counter_bytes, 0, WIDTH * HEIGHT * 4);
    }

    VkImage source = VK_NULL_HANDLE, target = VK_NULL_HANDLE;
    VkDeviceMemory source_memory = VK_NULL_HANDLE, target_memory = VK_NULL_HANDLE;
    create_image(physical, device,
                 VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT,
                 &source, &source_memory);
    create_image(physical, device,
                 VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
                 &target, &target_memory);

    VkImageViewCreateInfo source_view_info = {
        .sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
        .image = source,
        .viewType = VK_IMAGE_VIEW_TYPE_2D,
        .format = VK_FORMAT_R8G8B8A8_UNORM,
        .components = {
            VK_COMPONENT_SWIZZLE_B,
            VK_COMPONENT_SWIZZLE_G,
            VK_COMPONENT_SWIZZLE_R,
            VK_COMPONENT_SWIZZLE_A,
        },
        .subresourceRange = {
            .aspectMask = VK_IMAGE_ASPECT_COLOR_BIT,
            .baseMipLevel = 0, .levelCount = 1,
            .baseArrayLayer = 0, .layerCount = 1,
        },
    };
    VkImageView source_view = VK_NULL_HANDLE;
    CHECK(vkCreateImageView(device, &source_view_info, NULL, &source_view));
    VkImageViewCreateInfo target_view_info = source_view_info;
    target_view_info.image = target;
    target_view_info.components = (VkComponentMapping) {
        VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY,
        VK_COMPONENT_SWIZZLE_IDENTITY, VK_COMPONENT_SWIZZLE_IDENTITY,
    };
    VkImageView target_view = VK_NULL_HANDLE;
    CHECK(vkCreateImageView(device, &target_view_info, NULL, &target_view));

    VkSamplerCreateInfo sampler_info = {
        .sType = VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
        .magFilter = VK_FILTER_NEAREST,
        .minFilter = VK_FILTER_NEAREST,
        .mipmapMode = VK_SAMPLER_MIPMAP_MODE_NEAREST,
        .addressModeU = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
        .addressModeV = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
        .addressModeW = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
        .maxLod = 1.0f,
    };
    VkSampler sampler = VK_NULL_HANDLE;
    CHECK(vkCreateSampler(device, &sampler_info, NULL, &sampler));

    VkDescriptorSetLayoutBinding binding = {
        .binding = 0,
        .descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
        .descriptorCount = 1,
        .stageFlags = VK_SHADER_STAGE_FRAGMENT_BIT,
    };
    VkDescriptorSetLayoutCreateInfo set_layout_info = {
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
        .bindingCount = 1,
        .pBindings = &binding,
    };
    VkDescriptorSetLayout set_layout = VK_NULL_HANDLE;
    CHECK(vkCreateDescriptorSetLayout(device, &set_layout_info, NULL, &set_layout));
    VkPipelineLayoutCreateInfo pipeline_layout_info = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
        .setLayoutCount = 1,
        .pSetLayouts = &set_layout,
    };
    VkPipelineLayout pipeline_layout = VK_NULL_HANDLE;
    CHECK(vkCreatePipelineLayout(device, &pipeline_layout_info, NULL, &pipeline_layout));

    VkAttachmentDescription attachment = {
        .format = VK_FORMAT_R8G8B8A8_UNORM,
        .samples = VK_SAMPLE_COUNT_1_BIT,
        .loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR,
        .storeOp = VK_ATTACHMENT_STORE_OP_STORE,
        .stencilLoadOp = VK_ATTACHMENT_LOAD_OP_DONT_CARE,
        .stencilStoreOp = VK_ATTACHMENT_STORE_OP_DONT_CARE,
        .initialLayout = VK_IMAGE_LAYOUT_UNDEFINED,
        .finalLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
    };
    VkAttachmentReference color_reference = {
        .attachment = 0,
        .layout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
    };
    VkSubpassDescription subpass = {
        .pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS,
        .colorAttachmentCount = 1,
        .pColorAttachments = &color_reference,
    };
    VkRenderPassCreateInfo render_pass_info = {
        .sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
        .attachmentCount = 1,
        .pAttachments = &attachment,
        .subpassCount = 1,
        .pSubpasses = &subpass,
    };
    VkRenderPass render_pass = VK_NULL_HANDLE;
    CHECK(vkCreateRenderPass(device, &render_pass_info, NULL, &render_pass));
    VkFramebufferCreateInfo framebuffer_info = {
        .sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
        .renderPass = render_pass,
        .attachmentCount = 1,
        .pAttachments = &target_view,
        .width = WIDTH,
        .height = HEIGHT,
        .layers = 1,
    };
    VkFramebuffer framebuffer = VK_NULL_HANDLE;
    CHECK(vkCreateFramebuffer(device, &framebuffer_info, NULL, &framebuffer));

    VkShaderModule vertex = shader_module(device, argv[1]);
    VkShaderModule fragment = shader_module(device, argv[2]);
    VkShaderModule geometry = geometry_raster ? shader_module(device, argv[4]) : VK_NULL_HANDLE;
    VkPipelineShaderStageCreateInfo stages[] = {
        { .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
          .stage = VK_SHADER_STAGE_VERTEX_BIT, .module = vertex, .pName = "main" },
        { .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
          .stage = VK_SHADER_STAGE_FRAGMENT_BIT, .module = fragment, .pName = "main" },
        { .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
          .stage = VK_SHADER_STAGE_GEOMETRY_BIT, .module = geometry, .pName = "main" },
    };
    VkPipelineVertexInputStateCreateInfo vertex_input = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,
    };
    VkVertexInputBindingDescription packed_binding = {0, 8, VK_VERTEX_INPUT_RATE_VERTEX};
    VkVertexInputAttributeDescription packed_attribute = {0, 0, packed_format, 4};
    if (packed_probe) {
        VkFormatProperties properties;
        vkGetPhysicalDeviceFormatProperties(physical, packed_format, &properties);
        printf("packed format=%u vertex_buffer=%d geometry=%d\n", packed_format,
               !!(properties.bufferFeatures & VK_FORMAT_FEATURE_VERTEX_BUFFER_BIT), geometry_raster);
        if (!(properties.bufferFeatures & VK_FORMAT_FEATURE_VERTEX_BUFFER_BIT)) return 1;
        vertex_input.vertexBindingDescriptionCount = vertex_input.vertexAttributeDescriptionCount = 1;
        vertex_input.pVertexBindingDescriptions = &packed_binding;
        vertex_input.pVertexAttributeDescriptions = &packed_attribute;
    }
    VkPipelineInputAssemblyStateCreateInfo input_assembly = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
        .topology = topology_probe ? created : geometry_fan ? VK_PRIMITIVE_TOPOLOGY_TRIANGLE_FAN :
            geometry_raster ? VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST :
            restart ? VK_PRIMITIVE_TOPOLOGY_TRIANGLE_STRIP_WITH_ADJACENCY :
            adjacency_indirect ? VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST_WITH_ADJACENCY : VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
        .primitiveRestartEnable = restart,
    };
    VkViewport viewport = { .x = 0, .y = 0, .width = WIDTH, .height = HEIGHT, .minDepth = 0, .maxDepth = 1 };
    VkRect2D scissor = { .offset = {0, 0}, .extent = {WIDTH, HEIGHT} };
    VkPipelineViewportStateCreateInfo viewport_state = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
        .viewportCount = 1, .pViewports = &viewport,
        .scissorCount = 1, .pScissors = &scissor,
    };
    VkPipelineRasterizationStateCreateInfo raster = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
        .polygonMode = VK_POLYGON_MODE_FILL,
        .cullMode = VK_CULL_MODE_NONE,
        .frontFace = VK_FRONT_FACE_COUNTER_CLOCKWISE,
        .lineWidth = 1.0f,
    };
    VkPipelineMultisampleStateCreateInfo multisample = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
        .rasterizationSamples = VK_SAMPLE_COUNT_1_BIT,
    };
    VkPipelineColorBlendAttachmentState blend_attachment = {
        .colorWriteMask = VK_COLOR_COMPONENT_R_BIT | VK_COLOR_COMPONENT_G_BIT |
                          VK_COLOR_COMPONENT_B_BIT | VK_COLOR_COMPONENT_A_BIT,
    };
    VkPipelineColorBlendStateCreateInfo blend = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
        .attachmentCount = 1,
        .pAttachments = &blend_attachment,
    };
    VkDynamicState topology_state = VK_DYNAMIC_STATE_PRIMITIVE_TOPOLOGY;
    VkPipelineDynamicStateCreateInfo dynamic_state = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO,
        .dynamicStateCount = 1, .pDynamicStates = &topology_state,
    };
    VkGraphicsPipelineCreateInfo pipeline_info = {
        .sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
        .stageCount = geometry_raster ? 3 : 2,
        .pStages = stages,
        .pVertexInputState = &vertex_input,
        .pInputAssemblyState = &input_assembly,
        .pViewportState = &viewport_state,
        .pRasterizationState = &raster,
        .pMultisampleState = &multisample,
        .pColorBlendState = &blend,
        .pDynamicState = topology_dynamic ? &dynamic_state : NULL,
        .layout = pipeline_layout,
        .renderPass = render_pass,
        .subpass = 0,
    };
    VkPipeline pipeline = VK_NULL_HANDLE;
    CHECK(vkCreateGraphicsPipelines(device, VK_NULL_HANDLE, 1, &pipeline_info, NULL, &pipeline));

    VkDescriptorPoolSize pool_size = {
        .type = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
        .descriptorCount = 1,
    };
    VkDescriptorPoolCreateInfo pool_info = {
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
        .maxSets = 1,
        .poolSizeCount = 1,
        .pPoolSizes = &pool_size,
    };
    VkDescriptorPool descriptor_pool = VK_NULL_HANDLE;
    CHECK(vkCreateDescriptorPool(device, &pool_info, NULL, &descriptor_pool));
    VkDescriptorSetAllocateInfo allocate = {
        .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
        .descriptorPool = descriptor_pool,
        .descriptorSetCount = 1,
        .pSetLayouts = &set_layout,
    };
    VkDescriptorSet descriptor_set = VK_NULL_HANDLE;
    CHECK(vkAllocateDescriptorSets(device, &allocate, &descriptor_set));
    VkDescriptorImageInfo image_descriptor = {
        .sampler = sampler,
        .imageView = source_view,
        .imageLayout = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL,
    };
    VkWriteDescriptorSet descriptor_write = {
        .sType = VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
        .dstSet = descriptor_set,
        .dstBinding = 0,
        .descriptorCount = 1,
        .descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
        .pImageInfo = &image_descriptor,
    };
    vkUpdateDescriptorSets(device, 1, &descriptor_write, 0, NULL);

    VkBuffer readback = VK_NULL_HANDLE;
    VkDeviceMemory readback_memory = VK_NULL_HANDLE;
    uint8_t *pixels = NULL;
    create_readback(physical, device, &readback, &readback_memory, &pixels, VK_BUFFER_USAGE_TRANSFER_DST_BIT);
    memset(pixels, 0, WIDTH * HEIGHT * 4);

    VkBuffer draw_data = VK_NULL_HANDLE;
    VkDeviceMemory draw_memory = VK_NULL_HANDLE;
    if (adjacency_indirect) {
        VkBufferCreateInfo info = {
            .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
            .size = 128,
            .usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT | VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT | VK_BUFFER_USAGE_INDEX_BUFFER_BIT | VK_BUFFER_USAGE_VERTEX_BUFFER_BIT,
        };
        CHECK(vkCreateBuffer(device, &info, NULL, &draw_data));
        VkMemoryRequirements requirements;
        vkGetBufferMemoryRequirements(device, draw_data, &requirements);
        VkMemoryAllocateInfo allocation = {
            .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
            .allocationSize = requirements.size,
            .memoryTypeIndex = memory_type(physical, requirements.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT),
        };
        CHECK(vkAllocateMemory(device, &allocation, NULL, &draw_memory));
        CHECK(vkBindBufferMemory(device, draw_data, draw_memory, 0));
    }

    VkCommandPoolCreateInfo command_pool_info = {
        .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
        .flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
        .queueFamilyIndex = queue_family,
    };
    VkCommandPool command_pool = VK_NULL_HANDLE;
    CHECK(vkCreateCommandPool(device, &command_pool_info, NULL, &command_pool));
    VkCommandBufferAllocateInfo command_allocate = {
        .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        .commandPool = command_pool,
        .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
        .commandBufferCount = 1,
    };
    VkCommandBuffer command_buffer = VK_NULL_HANDLE;
    CHECK(vkAllocateCommandBuffers(device, &command_allocate, &command_buffer));
    VkCommandBufferBeginInfo begin = { .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO };
    CHECK(vkBeginCommandBuffer(command_buffer, &begin));

    if (adjacency_indirect) {
        // The destination arguments/indices are produced on the GPU. The
        // driver must not inspect their pre-submission CPU contents.
        VkDrawIndexedIndirectCommand draw = {topology_probe ? topology_count : geometry_fan ? 4u : geometry_raster ? 3u : restart ? 10u : 6u, 1, 2, negative_base ? -5 : 5, 0};
        const uint32_t indices[] = {99, 99, negative_base ? 10u : 0u, 33,
            negative_base ? 11u : 1u, 33, negative_base ? 12u : 2u, 33};
        const uint32_t restarted_indices[] = {99, 99, 33, 33, 33, UINT32_MAX, 0, 33, 1, 33, 2, 33};
        vkCmdUpdateBuffer(command_buffer, draw_data, 0, sizeof(draw), &draw);
        if (multi_draw) {
            VkDrawIndexedIndirectCommand empty = {0, 1, 0, 0, 0};
            vkCmdUpdateBuffer(command_buffer, draw_data, 0, sizeof(empty), &empty);
            vkCmdUpdateBuffer(command_buffer, draw_data, 32, sizeof(draw), &draw);
        }
        vkCmdUpdateBuffer(command_buffer, draw_data, 64,
            restart ? sizeof(restarted_indices) : sizeof(indices), restart ? restarted_indices : indices);
        if (geometry_indexed) {
            const uint32_t triangle_indices[] = {99, 99, 0, 1, 2, 3, 4, 5};
            vkCmdUpdateBuffer(command_buffer, draw_data, 64, sizeof(triangle_indices), triangle_indices);
        }
        if (nonindexed) {
            VkDrawIndirectCommand plain = {topology_probe ? topology_count : geometry_fan ? 4u : geometry_raster ? 3u : nonindexed_large ? 131076u : 6u, 1, 5, 0};
            VkDrawIndirectCommand empty = {0, 1, 0, 0};
            vkCmdUpdateBuffer(command_buffer, draw_data, 0, sizeof(plain), nonindexed_multi ? &empty : &plain);
            if (nonindexed_multi) vkCmdUpdateBuffer(command_buffer, draw_data, 32, sizeof(plain), &plain);
        }
        if (packed_probe) {
            // Unequal components, signed extrema and alpha -2 catch order,
            // normalization and sign-extension mistakes. GPU-written input.
            const uint32_t data[16] = {
                0, 0, 0, 0, 0, 0, 0, 0,
                0, 0, 0, 0x900403ffu, 0, 0x900403ffu, 0, 0x900403ffu,
            };
            vkCmdUpdateBuffer(command_buffer, draw_data, 0, sizeof(data), data);
        }
        VkMemoryBarrier barrier = {
            .sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
            .srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
            .dstAccessMask = VK_ACCESS_INDIRECT_COMMAND_READ_BIT | VK_ACCESS_INDEX_READ_BIT | VK_ACCESS_VERTEX_ATTRIBUTE_READ_BIT | VK_ACCESS_SHADER_READ_BIT,
        };
        vkCmdPipelineBarrier(command_buffer, VK_PIPELINE_STAGE_TRANSFER_BIT,
            VK_PIPELINE_STAGE_DRAW_INDIRECT_BIT | VK_PIPELINE_STAGE_VERTEX_INPUT_BIT | VK_PIPELINE_STAGE_VERTEX_SHADER_BIT,
            0, 1, &barrier, 0, NULL, 0, NULL);
    }

    VkImageMemoryBarrier source_to_transfer = {
        .sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
        .srcAccessMask = 0,
        .dstAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
        .oldLayout = VK_IMAGE_LAYOUT_UNDEFINED,
        .newLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
        .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
        .image = source,
        .subresourceRange = source_view_info.subresourceRange,
    };
    vkCmdPipelineBarrier(command_buffer, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,
                         VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, NULL, 0, NULL,
                         1, &source_to_transfer);
    VkClearColorValue red = { .float32 = {1.0f, 0.0f, 0.0f, 1.0f} };
    vkCmdClearColorImage(command_buffer, source, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
                         &red, 1, &source_view_info.subresourceRange);
    VkImageMemoryBarrier source_to_sample = source_to_transfer;
    source_to_sample.srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT;
    source_to_sample.dstAccessMask = VK_ACCESS_SHADER_READ_BIT;
    source_to_sample.oldLayout = VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;
    source_to_sample.newLayout = VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL;
    vkCmdPipelineBarrier(command_buffer, VK_PIPELINE_STAGE_TRANSFER_BIT,
                         VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT, 0, 0, NULL, 0, NULL,
                         1, &source_to_sample);

    VkClearValue clear = { .color.float32 = {0, 0, 0, 1} };
    VkRenderPassBeginInfo render_begin = {
        .sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
        .renderPass = render_pass,
        .framebuffer = framebuffer,
        .renderArea = scissor,
        .clearValueCount = 1,
        .pClearValues = &clear,
    };
    vkCmdBeginRenderPass(command_buffer, &render_begin, VK_SUBPASS_CONTENTS_INLINE);
    vkCmdBindPipeline(command_buffer, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline);
    vkCmdBindDescriptorSets(command_buffer, VK_PIPELINE_BIND_POINT_GRAPHICS,
                            pipeline_layout, 0, 1, &descriptor_set, 0, NULL);
    if (packed_probe) {
        VkDeviceSize offset = 0;
        vkCmdBindVertexBuffers(command_buffer, 0, 1, &draw_data, &offset);
    }
    if (topology_dynamic) vkCmdSetPrimitiveTopology(command_buffer, effective);
    if (xfb_size) {
        PFN_vkCmdBindTransformFeedbackBuffersEXT bind_xfb = (PFN_vkCmdBindTransformFeedbackBuffersEXT)vkGetDeviceProcAddr(device, "vkCmdBindTransformFeedbackBuffersEXT");
        PFN_vkCmdBeginTransformFeedbackEXT begin_xfb = (PFN_vkCmdBeginTransformFeedbackEXT)vkGetDeviceProcAddr(device, "vkCmdBeginTransformFeedbackEXT");
        if (!bind_xfb || !begin_xfb) return 2;
        VkDeviceSize zero = 0;
        bind_xfb(command_buffer, 0, 1, &xfb_output, &zero, &xfb_size);
        begin_xfb(command_buffer, 0, 1, &xfb_counter, &zero);
    }
    if (packed_probe) {
        vkCmdDraw(command_buffer, 3, 1, 5, 0);
    } else if (topology_probe && topology_direct) {
        if (topology_indexed) {
            vkCmdBindIndexBuffer(command_buffer, draw_data, 64, VK_INDEX_TYPE_UINT32);
            vkCmdDrawIndexed(command_buffer, topology_count, 1, 2, 5, 0);
        } else vkCmdDraw(command_buffer, topology_count, 1, 5, 0);
    } else if (nonindexed_direct) {
        vkCmdDraw(command_buffer, 6, 1, 5, 0);
    } else if (nonindexed) {
        vkCmdDrawIndirect(command_buffer, draw_data, 0, nonindexed_multi ? 2 : 1,
            nonindexed_multi ? 32 : sizeof(VkDrawIndirectCommand));
    } else if (adjacency_indirect) {
        vkCmdBindIndexBuffer(command_buffer, draw_data, 64, VK_INDEX_TYPE_UINT32);
        vkCmdDrawIndexedIndirect(command_buffer, draw_data, 0, multi_draw ? 2 : 1,
            multi_draw ? 32 : sizeof(VkDrawIndexedIndirectCommand));
    } else {
        vkCmdDraw(command_buffer, 3, 1, 0, 0);
    }
    if (xfb_size) {
        PFN_vkCmdEndTransformFeedbackEXT end_xfb = (PFN_vkCmdEndTransformFeedbackEXT)vkGetDeviceProcAddr(device, "vkCmdEndTransformFeedbackEXT");
        if (!end_xfb) return 2;
        VkDeviceSize zero = 0;
        end_xfb(command_buffer, 0, 1, &xfb_counter, &zero);
    }
    vkCmdEndRenderPass(command_buffer);
    if (xfb_size) {
        VkMemoryBarrier xfb_to_host = {
            .sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
            .srcAccessMask = VK_ACCESS_TRANSFORM_FEEDBACK_WRITE_BIT_EXT | VK_ACCESS_TRANSFORM_FEEDBACK_COUNTER_WRITE_BIT_EXT,
            .dstAccessMask = VK_ACCESS_HOST_READ_BIT,
        };
        vkCmdPipelineBarrier(command_buffer, VK_PIPELINE_STAGE_TRANSFORM_FEEDBACK_BIT_EXT,
            VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &xfb_to_host, 0, NULL, 0, NULL);
    }

    VkBufferImageCopy copy = {
        .bufferOffset = 0,
        .bufferRowLength = 0,
        .bufferImageHeight = 0,
        .imageSubresource = {
            .aspectMask = VK_IMAGE_ASPECT_COLOR_BIT,
            .mipLevel = 0,
            .baseArrayLayer = 0,
            .layerCount = 1,
        },
        .imageOffset = {0, 0, 0},
        .imageExtent = {WIDTH, HEIGHT, 1},
    };
    vkCmdCopyImageToBuffer(command_buffer, target, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                           readback, 1, &copy);
    VkMemoryBarrier host_barrier = {
        .sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
        .srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
        .dstAccessMask = VK_ACCESS_HOST_READ_BIT,
    };
    vkCmdPipelineBarrier(command_buffer, VK_PIPELINE_STAGE_TRANSFER_BIT,
                         VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &host_barrier,
                         0, NULL, 0, NULL);
    CHECK(vkEndCommandBuffer(command_buffer));
    VkCommandBufferSubmitInfo command_submit = {
        .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_SUBMIT_INFO,
        .commandBuffer = command_buffer,
    };
    VkSubmitInfo2 submit = {
        .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO_2,
        .commandBufferInfoCount = 1,
        .pCommandBufferInfos = &command_submit,
    };
    CHECK(vkQueueSubmit2(queue, 1, &submit, VK_NULL_HANDLE));
    CHECK(vkQueueWaitIdle(queue));
    if (xfb_size) {
        uint32_t expected = xfb_size >= 24 ? 24u : 0u;
        if (*(uint32_t *)counter_bytes != expected) {
            fprintf(stderr, "XFB raster counter: %u expected %u\n", *(uint32_t *)counter_bytes, expected); return 1;
        }
        for (uint32_t byte = expected; byte < WIDTH * HEIGHT * 4; ++byte)
            if (xfb_bytes[byte] != 0xcd) { fprintf(stderr, "XFB raster guard overwritten\n"); return 1; }
    }

    const size_t center = ((HEIGHT / 2) * WIDTH + (WIDTH / 2)) * 4;
    const size_t begin_pixel = adjacency_indirect ? 0 : center;
    const size_t end_pixel = adjacency_indirect ? WIDTH * HEIGHT * 4 : center + 4;
    if (topology_probe || xfb_size) {
        const char *output = getenv("TEST_OUTPUT_IMAGE");
        if (!output) return 2;
        FILE *file = fopen(output, "wb");
        if (!file || fwrite(pixels, 1, WIDTH * HEIGHT * 4, file) != WIDTH * HEIGHT * 4) return 2;
        fclose(file);
    }
    for (size_t offset = begin_pixel; !topology_probe && offset < end_pixel; offset += 4) {
        if (pixels[offset] <= 3 && pixels[offset + 1] <= 3 &&
            pixels[offset + 2] >= 252 && pixels[offset + 3] >= 252) continue;
        fprintf(stderr, "unexpected swizzled pixel: %u %u %u %u\n",
                pixels[offset], pixels[offset + 1], pixels[offset + 2], pixels[offset + 3]);
        return 1;
    }

    vkDeviceWaitIdle(device);
    if (xfb_size) {
        vkUnmapMemory(device, xfb_memory); vkUnmapMemory(device, counter_memory);
        vkDestroyBuffer(device, xfb_output, NULL); vkDestroyBuffer(device, xfb_counter, NULL);
        vkFreeMemory(device, xfb_memory, NULL); vkFreeMemory(device, counter_memory, NULL);
    }
    vkDestroyCommandPool(device, command_pool, NULL);
    vkUnmapMemory(device, readback_memory);
    vkDestroyBuffer(device, readback, NULL);
    vkFreeMemory(device, readback_memory, NULL);
    if (draw_data) vkDestroyBuffer(device, draw_data, NULL);
    if (draw_memory) vkFreeMemory(device, draw_memory, NULL);
    vkDestroyDescriptorPool(device, descriptor_pool, NULL);
    vkDestroyPipeline(device, pipeline, NULL);
    vkDestroyShaderModule(device, fragment, NULL);
    vkDestroyShaderModule(device, vertex, NULL);
    if (geometry) vkDestroyShaderModule(device, geometry, NULL);
    vkDestroyFramebuffer(device, framebuffer, NULL);
    vkDestroyRenderPass(device, render_pass, NULL);
    vkDestroyPipelineLayout(device, pipeline_layout, NULL);
    vkDestroyDescriptorSetLayout(device, set_layout, NULL);
    vkDestroySampler(device, sampler, NULL);
    vkDestroyImageView(device, target_view, NULL);
    vkDestroyImageView(device, source_view, NULL);
    vkDestroyImage(device, target, NULL);
    vkFreeMemory(device, target_memory, NULL);
    vkDestroyImage(device, source, NULL);
    vkFreeMemory(device, source_memory, NULL);
    vkDestroyDevice(device, NULL);
    vkDestroyInstance(instance, NULL);
    puts(geometry_raster ? "PASS: GPU-produced indirect geometry rendered all pixels correctly" :
         nonindexed_direct ? "PASS: direct nonindexed adjacency control rendered all pixels correctly" :
         nonindexed ? "PASS: GPU-produced nonindexed indirect adjacency rendered all pixels correctly" :
         packed_format ? "PASS: packed vertex input rendered all pixels correctly" :
         adjacency_indirect ? "PASS: GPU-produced indexed indirect adjacency rendered all pixels correctly" :
         "PASS: swizzled argument-buffer texture view rendered correctly");
    return 0;
}
