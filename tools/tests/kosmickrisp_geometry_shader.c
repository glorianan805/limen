/* Native Vulkan rendered/readback regression for KosmicKrisp application GS. */
#include <vulkan/vulkan.h>

#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

enum { WIDTH = 64, HEIGHT = 64, PIXEL_BYTES = 4, IMAGE_BYTES = WIDTH * HEIGHT * PIXEL_BYTES };

#define VK_OK(call) do { VkResult r_ = (call); if (r_ != VK_SUCCESS) {     fprintf(stderr, "%s: VkResult %d\n", #call, r_); goto fail; } } while (0)

static bool
has_instance_extension(const char *name)
{
    uint32_t n = 0;
    if (vkEnumerateInstanceExtensionProperties(NULL, &n, NULL) != VK_SUCCESS)
        return false;
    VkExtensionProperties *p = calloc(n, sizeof(*p));
    if (!p)
        return false;
    bool found = false;
    if (vkEnumerateInstanceExtensionProperties(NULL, &n, p) == VK_SUCCESS) {
        for (uint32_t i = 0; i < n; ++i)
            if (!strcmp(p[i].extensionName, name))
                found = true;
    }
    free(p);
    return found;
}

static uint32_t
memory_type(VkPhysicalDevice physical, uint32_t bits, VkMemoryPropertyFlags required)
{
    VkPhysicalDeviceMemoryProperties p;
    vkGetPhysicalDeviceMemoryProperties(physical, &p);
    for (uint32_t i = 0; i < p.memoryTypeCount; ++i)
        if ((bits & (1u << i)) &&
            (p.memoryTypes[i].propertyFlags & required) == required)
            return i;
    return UINT32_MAX;
}

static VkShaderModule
load_shader(VkDevice device, const char *path)
{
    FILE *f = fopen(path, "rb");
    if (!f)
        return VK_NULL_HANDLE;
    fseek(f, 0, SEEK_END);
    long sz = ftell(f);
    rewind(f);
    if (sz <= 0 || (sz & 3)) {
        fclose(f);
        return VK_NULL_HANDLE;
    }
    uint32_t *code = malloc((size_t)sz);
    if (!code || fread(code, 1, (size_t)sz, f) != (size_t)sz) {
        free(code);
        fclose(f);
        return VK_NULL_HANDLE;
    }
    fclose(f);
    VkShaderModuleCreateInfo ci = {
        .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        .codeSize = (size_t)sz,
        .pCode = code,
    };
    VkShaderModule module = VK_NULL_HANDLE;
    VkResult r = vkCreateShaderModule(device, &ci, NULL, &module);
    free(code);
    if (r != VK_SUCCESS)
        fprintf(stderr, "vkCreateShaderModule(%s): %d\n", path, r);
    return r == VK_SUCCESS ? module : VK_NULL_HANDLE;
}

static VkPrimitiveTopology
parse_topology(const char *s)
{
    if (!strcmp(s, "points")) return VK_PRIMITIVE_TOPOLOGY_POINT_LIST;
    if (!strcmp(s, "lines")) return VK_PRIMITIVE_TOPOLOGY_LINE_LIST;
    if (!strcmp(s, "lines_adj")) return VK_PRIMITIVE_TOPOLOGY_LINE_LIST_WITH_ADJACENCY;
    if (!strcmp(s, "triangles")) return VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST;
    if (!strcmp(s, "triangles_adj")) return VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST_WITH_ADJACENCY;
    fprintf(stderr, "unknown topology: %s\n", s);
    exit(2);
}

int
main(int argc, char **argv)
{
    setvbuf(stdout, NULL, _IOLBF, 0);
    if (argc < 7 || argc > 9) {
        fprintf(stderr, "usage: %s VERT.spv GEOM.spv FRAG.spv TOPOLOGY VERTEX_COUNT EXPECT_NONZERO [LAYERS] [VIEWPORTS]\n", argv[0]);
        return 2;
    }
    uint32_t layers = argc >= 8 ? (uint32_t)strtoul(argv[7], NULL, 0) : 1;
    uint32_t viewport_count =
        argc >= 9 ? (uint32_t)strtoul(argv[8], NULL, 0) : 1;
    if (!layers || layers > 2 || !viewport_count || viewport_count > 2) {
        fprintf(stderr, "test harness supports one or two layers/viewports\n");
        return 2;
    }
    const VkDeviceSize readback_bytes = (VkDeviceSize)IMAGE_BYTES * layers;
    const char *rounds_env = getenv("LIMEN_GEOMETRY_REUSE_ROUNDS");
    uint32_t rounds = rounds_env ? (uint32_t)strtoul(rounds_env, NULL, 0) : 1;
    if (!rounds || rounds > 64) {
        fprintf(stderr, "reuse rounds must be between one and 64\n");
        return 2;
    }
    uint64_t reference_hash = 0;

    int exit_code = 1;
    VkInstance instance = VK_NULL_HANDLE;
    VkDevice device = VK_NULL_HANDLE;
    VkPhysicalDevice physical = VK_NULL_HANDLE;
    VkQueue queue = VK_NULL_HANDLE;
    VkCommandPool pool = VK_NULL_HANDLE;
    VkCommandBuffer cmd = VK_NULL_HANDLE;
    VkImage image = VK_NULL_HANDLE;
    VkDeviceMemory image_mem = VK_NULL_HANDLE;
    VkImageView view = VK_NULL_HANDLE;
    VkBuffer readback = VK_NULL_HANDLE;
    VkDeviceMemory readback_mem = VK_NULL_HANDLE;
    VkRenderPass render_pass = VK_NULL_HANDLE;
    VkFramebuffer framebuffer = VK_NULL_HANDLE;
    VkPipelineLayout layout = VK_NULL_HANDLE;
    VkPipeline pipeline = VK_NULL_HANDLE;
    VkShaderModule vs = VK_NULL_HANDLE, gs = VK_NULL_HANDLE, fs = VK_NULL_HANDLE;

    const char *inst_exts[1];
    uint32_t inst_ext_count = 0;
    VkInstanceCreateFlags inst_flags = 0;
    if (has_instance_extension(VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME)) {
        inst_exts[inst_ext_count++] = VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
        inst_flags |= VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR;
    }

    VkApplicationInfo app = {
        .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .pApplicationName = "limen-kosmickrisp-gs",
        .apiVersion = VK_API_VERSION_1_2,
    };
    VkInstanceCreateInfo ici = {
        .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        .flags = inst_flags,
        .pApplicationInfo = &app,
        .enabledExtensionCount = inst_ext_count,
        .ppEnabledExtensionNames = inst_exts,
    };
    VK_OK(vkCreateInstance(&ici, NULL, &instance));

    uint32_t physical_count = 0;
    VK_OK(vkEnumeratePhysicalDevices(instance, &physical_count, NULL));
    VkPhysicalDevice *physicals = calloc(physical_count, sizeof(*physicals));
    if (!physicals) goto fail;
    VK_OK(vkEnumeratePhysicalDevices(instance, &physical_count, physicals));
    for (uint32_t i = 0; i < physical_count; ++i) {
        VkPhysicalDeviceDriverProperties driver = {
            .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES,
        };
        VkPhysicalDeviceProperties2 p2 = {
            .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
            .pNext = &driver,
        };
        vkGetPhysicalDeviceProperties2(physicals[i], &p2);
        if (strstr(driver.driverName, "KosmicKrisp")) {
            physical = physicals[i];
            break;
        }
    }
    free(physicals);
    if (!physical) {
        fprintf(stderr, "KosmicKrisp device not found\n");
        goto fail;
    }

    VkPhysicalDeviceFeatures features;
    vkGetPhysicalDeviceFeatures(physical, &features);
    VkPhysicalDeviceProperties props;
    vkGetPhysicalDeviceProperties(physical, &props);
    printf("device=%s geometryShader=%u maxInvocations=%u maxOutputVertices=%u maxTotalOutput=%u\n",
           props.deviceName, features.geometryShader,
           props.limits.maxGeometryShaderInvocations,
           props.limits.maxGeometryOutputVertices,
           props.limits.maxGeometryTotalOutputComponents);
    if (!features.geometryShader) {
        fprintf(stderr, "geometryShader is false\n");
        goto fail;
    }

    uint32_t family_count = 0;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &family_count, NULL);
    VkQueueFamilyProperties *families = calloc(family_count, sizeof(*families));
    if (!families) goto fail;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &family_count, families);
    uint32_t family = UINT32_MAX;
    for (uint32_t i = 0; i < family_count; ++i)
        if (families[i].queueCount && (families[i].queueFlags & VK_QUEUE_GRAPHICS_BIT)) {
            family = i;
            break;
        }
    free(families);
    if (family == UINT32_MAX) goto fail;

    float priority = 1.0f;
    VkDeviceQueueCreateInfo qci = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex = family, .queueCount = 1, .pQueuePriorities = &priority,
    };
    VkPhysicalDeviceFeatures enabled = {
        .geometryShader = VK_TRUE,
        .multiViewport = features.multiViewport,
        .shaderClipDistance = features.shaderClipDistance,
        .shaderCullDistance = features.shaderCullDistance,
        .shaderTessellationAndGeometryPointSize =
            features.shaderTessellationAndGeometryPointSize,
    };
    VkDeviceCreateInfo dci = {
        .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .queueCreateInfoCount = 1, .pQueueCreateInfos = &qci,
        .pEnabledFeatures = &enabled,
    };
    VK_OK(vkCreateDevice(physical, &dci, NULL, &device));
    vkGetDeviceQueue(device, family, 0, &queue);

    VkCommandPoolCreateInfo pci = {
        .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
        .flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
        .queueFamilyIndex = family,
    };
    VK_OK(vkCreateCommandPool(device, &pci, NULL, &pool));

    vs = load_shader(device, argv[1]);
    const bool use_gs = strcmp(argv[2], "-") != 0;
    gs = use_gs ? load_shader(device, argv[2]) : VK_NULL_HANDLE;
    fs = load_shader(device, argv[3]);
    if (!vs || (use_gs && !gs) || !fs) goto fail;

    VkImageCreateInfo image_ci = {
        .sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
        .imageType = VK_IMAGE_TYPE_2D,
        .format = VK_FORMAT_R8G8B8A8_UNORM,
        .extent = {WIDTH, HEIGHT, 1},
        .mipLevels = 1, .arrayLayers = layers, .samples = VK_SAMPLE_COUNT_1_BIT,
        .tiling = VK_IMAGE_TILING_OPTIMAL,
        .usage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
        .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
        .initialLayout = VK_IMAGE_LAYOUT_UNDEFINED,
    };
    VK_OK(vkCreateImage(device, &image_ci, NULL, &image));
    VkMemoryRequirements image_req;
    vkGetImageMemoryRequirements(device, image, &image_req);
    uint32_t image_type = memory_type(physical, image_req.memoryTypeBits,
                                      VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
    if (image_type == UINT32_MAX)
        image_type = memory_type(physical, image_req.memoryTypeBits, 0);
    if (image_type == UINT32_MAX) goto fail;
    VkMemoryAllocateInfo image_ai = {
        .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize = image_req.size, .memoryTypeIndex = image_type,
    };
    VK_OK(vkAllocateMemory(device, &image_ai, NULL, &image_mem));
    VK_OK(vkBindImageMemory(device, image, image_mem, 0));
    VkImageViewCreateInfo view_ci = {
        .sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
        .image = image,
        .viewType = layers > 1 ? VK_IMAGE_VIEW_TYPE_2D_ARRAY
                               : VK_IMAGE_VIEW_TYPE_2D,
        .format = VK_FORMAT_R8G8B8A8_UNORM,
        .subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, layers},
    };
    VK_OK(vkCreateImageView(device, &view_ci, NULL, &view));

    VkBufferCreateInfo rb_ci = {
        .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
        .size = readback_bytes, .usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT,
        .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
    };
    VK_OK(vkCreateBuffer(device, &rb_ci, NULL, &readback));
    VkMemoryRequirements rb_req;
    vkGetBufferMemoryRequirements(device, readback, &rb_req);
    uint32_t rb_type = memory_type(physical, rb_req.memoryTypeBits,
                                   VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT);
    if (rb_type == UINT32_MAX) goto fail;
    VkMemoryAllocateInfo rb_ai = {
        .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize = rb_req.size, .memoryTypeIndex = rb_type,
    };
    VK_OK(vkAllocateMemory(device, &rb_ai, NULL, &readback_mem));
    VK_OK(vkBindBufferMemory(device, readback, readback_mem, 0));

    VkAttachmentDescription attachment = {
        .format = VK_FORMAT_R8G8B8A8_UNORM, .samples = VK_SAMPLE_COUNT_1_BIT,
        .loadOp = VK_ATTACHMENT_LOAD_OP_CLEAR, .storeOp = VK_ATTACHMENT_STORE_OP_STORE,
        .stencilLoadOp = VK_ATTACHMENT_LOAD_OP_DONT_CARE,
        .stencilStoreOp = VK_ATTACHMENT_STORE_OP_DONT_CARE,
        .initialLayout = VK_IMAGE_LAYOUT_UNDEFINED,
        .finalLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
    };
    VkAttachmentReference color_ref = {
        .attachment = 0, .layout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
    };
    VkSubpassDescription subpass = {
        .pipelineBindPoint = VK_PIPELINE_BIND_POINT_GRAPHICS,
        .colorAttachmentCount = 1, .pColorAttachments = &color_ref,
    };
    VkSubpassDependency dep = {
        .srcSubpass = 0, .dstSubpass = VK_SUBPASS_EXTERNAL,
        .srcStageMask = VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
        .dstStageMask = VK_PIPELINE_STAGE_TRANSFER_BIT,
        .srcAccessMask = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
        .dstAccessMask = VK_ACCESS_TRANSFER_READ_BIT,
    };
    VkRenderPassCreateInfo rp_ci = {
        .sType = VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,
        .attachmentCount = 1, .pAttachments = &attachment,
        .subpassCount = 1, .pSubpasses = &subpass,
        .dependencyCount = 1, .pDependencies = &dep,
    };
    VK_OK(vkCreateRenderPass(device, &rp_ci, NULL, &render_pass));
    VkFramebufferCreateInfo fb_ci = {
        .sType = VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,
        .renderPass = render_pass, .attachmentCount = 1, .pAttachments = &view,
        .width = WIDTH, .height = HEIGHT, .layers = layers,
    };
    VK_OK(vkCreateFramebuffer(device, &fb_ci, NULL, &framebuffer));

    VkPipelineLayoutCreateInfo layout_ci = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
    };
    VK_OK(vkCreatePipelineLayout(device, &layout_ci, NULL, &layout));

    VkPipelineShaderStageCreateInfo stages[3] = {
        {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
         .stage = VK_SHADER_STAGE_VERTEX_BIT, .module = vs, .pName = "main"},
        {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
         .stage = use_gs ? VK_SHADER_STAGE_GEOMETRY_BIT
                         : VK_SHADER_STAGE_FRAGMENT_BIT,
         .module = use_gs ? gs : fs, .pName = "main"},
        {.sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
         .stage = VK_SHADER_STAGE_FRAGMENT_BIT, .module = fs, .pName = "main"},
    };
    VkPipelineVertexInputStateCreateInfo vi = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,
    };
    VkPipelineInputAssemblyStateCreateInfo ia = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
        .topology = parse_topology(argv[4]),
    };
    VkViewport viewports[2] = {
        {0, 0, WIDTH, HEIGHT, 0, 1},
        {WIDTH / 2.0f, 0, WIDTH / 2.0f, HEIGHT, 0, 1},
    };
    VkRect2D scissors[2] = {
        {{0, 0}, {WIDTH, HEIGHT}},
        {{WIDTH / 2, 0}, {WIDTH / 2, HEIGHT}},
    };
    if (viewport_count == 2) {
        viewports[0].width = WIDTH / 2.0f;
        scissors[0].extent.width = WIDTH / 2;
    }
    VkPipelineViewportStateCreateInfo vp = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
        .viewportCount = viewport_count, .pViewports = viewports,
        .scissorCount = viewport_count, .pScissors = scissors,
    };
    VkPipelineRasterizationStateCreateInfo rs = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
        .polygonMode = VK_POLYGON_MODE_FILL, .cullMode = VK_CULL_MODE_NONE,
        .frontFace = VK_FRONT_FACE_COUNTER_CLOCKWISE, .lineWidth = 1.0f,
    };
    VkPipelineMultisampleStateCreateInfo ms = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
        .rasterizationSamples = VK_SAMPLE_COUNT_1_BIT,
    };
    VkPipelineColorBlendAttachmentState ba = {
        .colorWriteMask = VK_COLOR_COMPONENT_R_BIT | VK_COLOR_COMPONENT_G_BIT |
                          VK_COLOR_COMPONENT_B_BIT | VK_COLOR_COMPONENT_A_BIT,
    };
    VkPipelineColorBlendStateCreateInfo cb = {
        .sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
        .attachmentCount = 1, .pAttachments = &ba,
    };
    VkGraphicsPipelineCreateInfo gp = {
        .sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
        .stageCount = use_gs ? 3 : 2, .pStages = stages,
        .pVertexInputState = &vi, .pInputAssemblyState = &ia,
        .pViewportState = &vp, .pRasterizationState = &rs,
        .pMultisampleState = &ms, .pColorBlendState = &cb,
        .layout = layout, .renderPass = render_pass, .subpass = 0,
    };
    VK_OK(vkCreateGraphicsPipelines(device, VK_NULL_HANDLE, 1, &gp, NULL, &pipeline));

    VkCommandBufferAllocateInfo cai = {
        .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        .commandPool = pool, .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
        .commandBufferCount = 1,
    };
    VK_OK(vkAllocateCommandBuffers(device, &cai, &cmd));
    for (uint32_t round = 0; round < rounds; round++) {
        if (round) {
            VkCommandPoolResetFlags flags = (round % 8 == 0)
                ? VK_COMMAND_POOL_RESET_RELEASE_RESOURCES_BIT : 0;
            VK_OK(vkResetCommandPool(device, pool, flags));
            if (round % 12 == 0)
                vkTrimCommandPool(device, pool, 0);
        }
        VkCommandBufferBeginInfo cbi = {
            .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            .flags = rounds > 1 ? 0 : VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
        };
        VK_OK(vkBeginCommandBuffer(cmd, &cbi));
        VkClearValue clear = {.color = {.float32 = {0, 0, 0, 0}}};
        VkRenderPassBeginInfo rbi = {
            .sType = VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,
            .renderPass = render_pass, .framebuffer = framebuffer,
            .renderArea = {{0, 0}, {WIDTH, HEIGHT}},
            .clearValueCount = 1, .pClearValues = &clear,
        };
        vkCmdBeginRenderPass(cmd, &rbi, VK_SUBPASS_CONTENTS_INLINE);
        vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline);
        uint32_t instances = rounds > 1 ? (round % 2 ? 4096 : 2048) : 1;
        vkCmdDraw(cmd, (uint32_t)strtoul(argv[5], NULL, 0), instances, 0, 0);
        vkCmdEndRenderPass(cmd);

        VkBufferImageCopy copy = {
            .imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, layers},
            .imageExtent = {WIDTH, HEIGHT, 1},
        };
        vkCmdCopyImageToBuffer(cmd, image, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,
                               readback, 1, &copy);
        VkMemoryBarrier barrier = {
            .sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
            .srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
            .dstAccessMask = VK_ACCESS_HOST_READ_BIT,
        };
        vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT,
                             VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &barrier,
                             0, NULL, 0, NULL);
        VK_OK(vkEndCommandBuffer(cmd));
        VkSubmitInfo submit = {
            .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
            .commandBufferCount = 1, .pCommandBuffers = &cmd,
        };
        VK_OK(vkQueueSubmit(queue, 1, &submit, VK_NULL_HANDLE));
        VK_OK(vkQueueWaitIdle(queue));
        if (rounds > 1) {
            VK_OK(vkQueueSubmit(queue, 1, &submit, VK_NULL_HANDLE));
            VK_OK(vkQueueWaitIdle(queue));
        }

        void *mapped = NULL;
        VK_OK(vkMapMemory(device, readback_mem, 0, readback_bytes, 0, &mapped));
        VkMappedMemoryRange range = {
            .sType = VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE,
            .memory = readback_mem, .offset = 0, .size = VK_WHOLE_SIZE,
        };
        vkInvalidateMappedMemoryRanges(device, 1, &range);
        const uint8_t *pixels = mapped;
        uint64_t hash = UINT64_C(14695981039346656037);
        for (VkDeviceSize i = 0; i < readback_bytes; i++)
            hash = (hash ^ pixels[i]) * UINT64_C(1099511628211);
        if (!round)
            reference_hash = hash;
        else if (hash != reference_hash) {
            fprintf(stderr, "reuse round %u changed image hash: %016llx != %016llx\n",
                    round, (unsigned long long)hash,
                    (unsigned long long)reference_hash);
            vkUnmapMemory(device, readback_mem);
            goto fail;
        }
        uint32_t nonzero = 0;
        uint32_t red = 0, green = 0, blue = 0, white = 0;
        uint32_t layer_nonzero[2] = {0, 0};
        uint32_t left_nonzero = 0, right_nonzero = 0;
        for (uint32_t i = 0; i < WIDTH * HEIGHT * layers; ++i) {
            const uint8_t *p = pixels + i * 4;
            if (p[0] || p[1] || p[2] || p[3]) {
                ++nonzero;
                ++layer_nonzero[i / (WIDTH * HEIGHT)];
                if ((i % WIDTH) < WIDTH / 2)
                    ++left_nonzero;
                else
                    ++right_nonzero;
            }
            if (p[0] > 200 && p[1] < 40 && p[2] < 40) ++red;
            if (p[1] > 200 && p[0] < 40 && p[2] < 40) ++green;
            if (p[2] > 200 && p[0] < 40 && p[1] < 40) ++blue;
            if (p[0] > 200 && p[1] > 200 && p[2] > 200) ++white;
        }
        uint8_t center[4];
        memcpy(center, pixels + (HEIGHT / 2 * WIDTH + WIDTH / 2) * 4,
               sizeof(center));
        vkUnmapMemory(device, readback_mem);
        printf("nonzero=%u red=%u green=%u blue=%u white=%u center=%u,%u,%u,%u layer0=%u layer1=%u left=%u right=%u\n",
               nonzero, red, green, blue, white,
               center[0], center[1], center[2], center[3],
               layer_nonzero[0], layer_nonzero[1], left_nonzero, right_nonzero);

        bool expect_nonzero = strtoul(argv[6], NULL, 0) != 0;
        if ((nonzero != 0) != expect_nonzero) {
            fprintf(stderr, "readback expectation failed: nonzero=%u expected_nonzero=%u\n",
                    nonzero, expect_nonzero);
            goto fail;
        }
        printf("reuse_round=%u instances=%u image_hash=%016llx\n", round,
               instances, (unsigned long long)hash);
    }
    puts("KOSMICKRISP_GEOMETRY_SHADER_RENDER_OK");
    exit_code = 0;

fail:
    if (device) vkDeviceWaitIdle(device);
    if (cmd && device) vkFreeCommandBuffers(device, pool, 1, &cmd);
    if (pipeline) vkDestroyPipeline(device, pipeline, NULL);
    if (layout) vkDestroyPipelineLayout(device, layout, NULL);
    if (framebuffer) vkDestroyFramebuffer(device, framebuffer, NULL);
    if (render_pass) vkDestroyRenderPass(device, render_pass, NULL);
    if (view) vkDestroyImageView(device, view, NULL);
    if (image) vkDestroyImage(device, image, NULL);
    if (image_mem) vkFreeMemory(device, image_mem, NULL);
    if (readback) vkDestroyBuffer(device, readback, NULL);
    if (readback_mem) vkFreeMemory(device, readback_mem, NULL);
    if (vs) vkDestroyShaderModule(device, vs, NULL);
    if (gs) vkDestroyShaderModule(device, gs, NULL);
    if (fs) vkDestroyShaderModule(device, fs, NULL);
    if (pool) vkDestroyCommandPool(device, pool, NULL);
    if (device) vkDestroyDevice(device, NULL);
    if (instance) vkDestroyInstance(instance, NULL);
    return exit_code;
}
