/* Exercise retained graphics pipeline state and GPL clone ownership after
 * a late emulation trigger. Libraries are destroyed before the first draw;
 * every pixel is checked by the existing integer output/write-mask oracle.
 * Assisted-by: LLM. SPDX-License-Identifier: MIT */
#define main shader_pipeline_control_main
#include "shader_pipelines.c"
#undef main
#include <stdbool.h>

static bool gpl_lto;
static bool monolithic, triggered;
static VkDevice late_device;

static VkResult gpl_phase(VkDevice device, VkPipelineCache cache,
                          const VkGraphicsPipelineCreateInfo *info,
                          const VkAllocationCallbacks *alloc, VkPipeline *out,
                          const char *phase, unsigned part)
{
    bool trace = getenv("LIMEN_GPL_COMPILE_PHASES") != NULL;
    if (trace)
        fprintf(stderr, "GPL_COMPILE_PHASE begin phase=%s part=%u lto=%u\n", phase, part, gpl_lto);
    VkResult result = vkCreateGraphicsPipelines(device, cache, 1, info, alloc, out);
    if (trace)
        fprintf(stderr, "GPL_COMPILE_PHASE end phase=%s part=%u lto=%u result=%d\n",
                phase, part, gpl_lto, result);
    return result;
}

static VkResult gpl_create(VkDevice device, VkPipelineCache cache, uint32_t count,
                          const VkGraphicsPipelineCreateInfo *info,
                          const VkAllocationCallbacks *alloc, VkPipeline *out)
{
    if (monolithic) return vkCreateGraphicsPipelines(device, cache, count, info, alloc, out);
    if (count != 1 || info->stageCount != 2) exit(1);
    VkPipeline libraries[4];
    for (unsigned i = 0; i < 4; ++i) {
        VkGraphicsPipelineLibraryCreateInfoEXT subset = {
            .sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_LIBRARY_CREATE_INFO_EXT, .flags = 1u << i };
        VkGraphicsPipelineCreateInfo part = *info;
        part.pNext = &subset;
        part.flags = VK_PIPELINE_CREATE_LIBRARY_BIT_KHR |
                     VK_PIPELINE_CREATE_RETAIN_LINK_TIME_OPTIMIZATION_INFO_BIT_EXT;
        part.stageCount = (i == 1 || i == 2) ? 1 : 0;
        part.pStages = part.stageCount ? &info->pStages[i == 1 ? 0 : 1] : NULL;
        if (i == 0 || i == 3) part.layout = VK_NULL_HANDLE;
        if (i == 0) part.renderPass = VK_NULL_HANDLE;
        CHECK(gpl_phase(device, cache, &part, alloc, &libraries[i], "library", i));
    }
    VkPipelineLibraryCreateInfoKHR link = { .sType = VK_STRUCTURE_TYPE_PIPELINE_LIBRARY_CREATE_INFO_KHR,
        .libraryCount = 4, .pLibraries = libraries };
    VkGraphicsPipelineCreateInfo linked = { .sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
        .pNext = &link, .layout = info->layout,
        .flags = VK_PIPELINE_CREATE_LIBRARY_BIT_KHR |
                 VK_PIPELINE_CREATE_RETAIN_LINK_TIME_OPTIMIZATION_INFO_BIT_EXT };
    if (getenv("LIMEN_GPL_DIRECT_LINK")) {
        linked.flags = gpl_lto ? VK_PIPELINE_CREATE_LINK_TIME_OPTIMIZATION_BIT_EXT : 0;
        VkResult result = gpl_phase(device, cache, &linked, alloc, out, "executable-link", 5);
        for (unsigned i = 0; i < 4; ++i) vkDestroyPipeline(device, libraries[i], alloc);
        return result;
    }
    VkPipeline combined;
    CHECK(gpl_phase(device, cache, &linked, alloc, &combined, "combined-library", 4));
    for (unsigned i = 0; i < 4; ++i) vkDestroyPipeline(device, libraries[i], alloc);
    link.libraryCount = 1;
    link.pLibraries = &combined;
    linked.flags = gpl_lto ? VK_PIPELINE_CREATE_LINK_TIME_OPTIMIZATION_BIT_EXT : 0;
    VkResult result = gpl_phase(device, cache, &linked, alloc, out, "executable-link", 5);
    vkDestroyPipeline(device, combined, alloc);
    return result;
}

static void late_begin_render_pass(VkCommandBuffer cmd, const VkRenderPassBeginInfo *info,
                                   VkSubpassContents contents)
{
    if (!triggered) {
        triggered = true;
        if (getenv("LIMEN_LEAN_TEST_DRAIN")) CHECK(vkDeviceWaitIdle(late_device));
        VkSamplerCustomBorderColorCreateInfoEXT custom = {
            .sType = VK_STRUCTURE_TYPE_SAMPLER_CUSTOM_BORDER_COLOR_CREATE_INFO_EXT,
            .customBorderColor = {.float32 = {0.25f, 0.5f, 0.75f, 1.0f}},
            .format = VK_FORMAT_UNDEFINED };
        VkSamplerCreateInfo ci = { .sType = VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
            .pNext = &custom, .borderColor = VK_BORDER_COLOR_FLOAT_CUSTOM_EXT,
            .addressModeU = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_BORDER,
            .addressModeV = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_BORDER,
            .addressModeW = VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_BORDER, .maxLod = 1 };
        VkSampler sampler;
        CHECK(vkCreateSampler(late_device, &ci, NULL, &sampler));
        vkDestroySampler(late_device, sampler, NULL);
        fprintf(stderr, "MSC_LEAN_GRAPHICS late-sampler-created-after-pipeline=1\n");
    }
    vkCmdBeginRenderPass(cmd, info, contents);
}

#define vkCmdBeginRenderPass late_begin_render_pass
#define color_control gpl_color_control
#define vkCreateGraphicsPipelines gpl_create
#include "pipeline_color_control.h"
#undef vkCmdBeginRenderPass
#undef vkCreateGraphicsPipelines
#undef color_control

int main(int argc, char **argv)
{
    if (argc != 4 || (strcmp(argv[3], "mono") && strcmp(argv[3], "gpl") && strcmp(argv[3], "gpl-lto"))) return 2;
    monolithic = !strcmp(argv[3], "mono");
    gpl_lto = !strcmp(argv[3], "gpl-lto");
    setenv("LIMEN_SHADER_INTEGER_NO_BLEND", "1", 1);
    VkApplicationInfo app = { .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO, .apiVersion = VK_API_VERSION_1_3 };
    VkInstanceCreateInfo ici = { .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo = &app };
    VkInstance instance; CHECK(vkCreateInstance(&ici, NULL, &instance));
    uint32_t count = 1; VkPhysicalDevice physical;
    CHECK(vkEnumeratePhysicalDevices(instance, &count, &physical));
    VkPhysicalDeviceCustomBorderColorFeaturesEXT border = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_CUSTOM_BORDER_COLOR_FEATURES_EXT };
    VkPhysicalDeviceGraphicsPipelineLibraryFeaturesEXT gpl = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_GRAPHICS_PIPELINE_LIBRARY_FEATURES_EXT, .pNext = &border };
    VkPhysicalDeviceFeatures2 features = { .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, .pNext = &gpl };
    vkGetPhysicalDeviceFeatures2(physical, &features);
    VkPhysicalDeviceGraphicsPipelineLibraryPropertiesEXT props = {
        .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_GRAPHICS_PIPELINE_LIBRARY_PROPERTIES_EXT };
    VkPhysicalDeviceDriverProperties driver = { .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES,
        .pNext = &props };
    VkPhysicalDeviceProperties2 properties = { .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
        .pNext = &driver };
    vkGetPhysicalDeviceProperties2(physical, &properties);
    printf("GPL_GUEST:driver=%s id=%d graphicsPipelineLibrary : %u fast=%u independent=%u\n",
           driver.driverName, driver.driverID, gpl.graphicsPipelineLibrary,
           props.graphicsPipelineLibraryFastLinking, props.graphicsPipelineLibraryIndependentInterpolationDecoration);
    if (!border.customBorderColors || !border.customBorderColorWithoutFormat ||
        !gpl.graphicsPipelineLibrary || props.graphicsPipelineLibraryFastLinking ||
        !props.graphicsPipelineLibraryIndependentInterpolationDecoration) return 1;
    uint32_t family_count = 0;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &family_count, NULL);
    VkQueueFamilyProperties *families = calloc(family_count, sizeof(*families));
    if (!families) return 1;
    vkGetPhysicalDeviceQueueFamilyProperties(physical, &family_count, families);
    uint32_t family = 0;
    while (family < family_count && !(families[family].queueFlags & VK_QUEUE_GRAPHICS_BIT)) ++family;
    free(families);
    if (family == family_count) return 1;
    const char *extensions[] = { VK_KHR_PIPELINE_LIBRARY_EXTENSION_NAME, VK_EXT_GRAPHICS_PIPELINE_LIBRARY_EXTENSION_NAME, VK_EXT_CUSTOM_BORDER_COLOR_EXTENSION_NAME };
    float priority = 1;
    VkDeviceQueueCreateInfo qci = { .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex = family, .queueCount = 1, .pQueuePriorities = &priority };
    VkDeviceCreateInfo dci = { .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .pNext = &gpl,
        .queueCreateInfoCount = 1, .pQueueCreateInfos = &qci,
        .enabledExtensionCount = 3, .ppEnabledExtensionNames = extensions };
    VkPhysicalDeviceFeatures enabled = { .sampleRateShading = features.features.sampleRateShading };
    dci.pEnabledFeatures = &enabled;
    VkDevice device; CHECK(vkCreateDevice(physical, &dci, NULL, &device));
    late_device = device;
    gpl_color_control(physical, device, family, argv[1], argv[2]);
    printf("MSC_LEAN_GRAPHICS_OK:mode=%s library-inputs-destroyed-before-draw pixels=48\n", argv[3]);
    vkDestroyDevice(device, NULL);
    vkDestroyInstance(instance, NULL);
    return 0;
}
