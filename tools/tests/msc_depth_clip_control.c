/* SPDX-License-Identifier: MIT. Assisted-by: LLM.
 * Reuse the vertex colour/guard oracle with depthClipControl enabled.
 * --negative-one-to-one also selects that viewport convention; otherwise the
 * Vulkan zero-to-one convention stays active on the same feature profile.
 */
#include <vulkan/vulkan.h>
static VkResult clip_device(VkPhysicalDevice, const VkDeviceCreateInfo *,
                           const VkAllocationCallbacks *, VkDevice *);
static VkResult clip_pipelines(VkDevice, VkPipelineCache, uint32_t,
                              const VkGraphicsPipelineCreateInfo *,
                              const VkAllocationCallbacks *, VkPipeline *);
#define vkCreateDevice clip_device
#define vkCreateGraphicsPipelines clip_pipelines
#include "msc_vertex_oracle.inc"
#undef vkCreateDevice
#undef vkCreateGraphicsPipelines

static VkBool32 negative_one_to_one;

static VkResult
clip_device(VkPhysicalDevice physical, const VkDeviceCreateInfo *info,
            const VkAllocationCallbacks *alloc, VkDevice *device)
{
    VkPhysicalDeviceDepthClipControlFeaturesEXT feature = {
        .sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DEPTH_CLIP_CONTROL_FEATURES_EXT,
        .pNext=(void *)info->pNext, .depthClipControl=VK_TRUE};
    const char *extensions[16];
    if (info->enabledExtensionCount >= 16) return VK_ERROR_INITIALIZATION_FAILED;
    memcpy(extensions, info->ppEnabledExtensionNames,
           info->enabledExtensionCount * sizeof(*extensions));
    extensions[info->enabledExtensionCount]=VK_EXT_DEPTH_CLIP_CONTROL_EXTENSION_NAME;
    VkDeviceCreateInfo copy=*info;
    copy.pNext=&feature;
    copy.ppEnabledExtensionNames=extensions;
    copy.enabledExtensionCount++;
    fprintf(stderr,"MSC_CLIP_CONTROL:feature=1 negative_one_to_one=%u\n",negative_one_to_one);
    return vkCreateDevice(physical,&copy,alloc,device);
}

static VkResult
clip_pipelines(VkDevice device, VkPipelineCache cache, uint32_t count,
               const VkGraphicsPipelineCreateInfo *infos,
               const VkAllocationCallbacks *alloc, VkPipeline *pipelines)
{
    if (count != 1) return VK_ERROR_INITIALIZATION_FAILED;
    VkGraphicsPipelineCreateInfo copy=*infos;
    VkPipelineViewportStateCreateInfo viewport;
    VkPipelineViewportDepthClipControlCreateInfoEXT clip = {
        .sType=VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_DEPTH_CLIP_CONTROL_CREATE_INFO_EXT,
        .negativeOneToOne=negative_one_to_one};
    if (copy.pViewportState) {
        viewport=*copy.pViewportState;
        clip.pNext=viewport.pNext;
        viewport.pNext=&clip;
        copy.pViewportState=&viewport;
    }
    return vkCreateGraphicsPipelines(device,cache,count,&copy,alloc,pipelines);
}

int main(int argc, char **argv)
{
    if (argc > 1 && !strcmp(argv[1],"--negative-one-to-one")) {
        negative_one_to_one=VK_TRUE;
        argc--;
        argv++;
    }
    return vertex_oracle_main(argc,argv);
}
