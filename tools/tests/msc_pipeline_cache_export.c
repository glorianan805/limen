/* Exact-size Vulkan cache export with real MSC and fallback-MSL pipelines.
 * No draw, dispatch or presentation. Reimport must preserve the MSL cache hit.
 * Assisted-by: LLM. SPDX-License-Identifier: MIT */
#define main shader_pipeline_control_main
#include "shader_pipelines.c"
#undef main

static unsigned probes, incomplete, failures;

static void *export_cache(VkDevice device, VkPipelineCache cache, const char *label,
                          size_t *size_out)
{
    size_t size = 0;
    CHECK(vkGetPipelineCacheData(device, cache, &size, NULL));
    if (size < sizeof(VkPipelineCacheHeaderVersionOne) + sizeof(uint32_t)) exit(2);
    unsigned char *exact = malloc(size + 32), *large = malloc(size + 4096);
    if (!exact || !large) exit(2);
    memset(exact, 0xa5, size + 32);
    size_t exact_size = size;
    VkResult result = vkGetPipelineCacheData(device, cache, &exact_size, exact);
    if (result == VK_INCOMPLETE) incomplete++;
    else if (result != VK_SUCCESS) failures++;
    if (exact_size > size) failures++;
    for (size_t i = size; i < size + 32; i++) if (exact[i] != 0xa5) failures++;
    size_t large_size = size + 4096;
    CHECK(vkGetPipelineCacheData(device, cache, &large_size, large));
    if (large_size != size) failures++;
    if (result == VK_SUCCESS && (exact_size != size || memcmp(exact, large, size))) failures++;
    size_t short_size = size - 1;
    VkResult short_result = vkGetPipelineCacheData(device, cache, &short_size, exact);
    if (short_result != VK_INCOMPLETE || short_size >= size) failures++;
    probes++;
    printf("{\"kind\":\"export\",\"label\":\"%s\",\"size\":%zu,\"exact_result\":%d,\"exact_written\":%zu,\"short_result\":%d}\n",
           label, size, result, exact_size, short_result);
    fflush(stdout);
    free(exact);
    *size_out = large_size;
    return large;
}

int main(int argc, char **argv)
{
    if (argc != 4) return 2;
    VkApplicationInfo app = {.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,.apiVersion=VK_API_VERSION_1_3};
    const char *portability = VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
    VkInstanceCreateInfo ici = {.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,.pApplicationInfo=&app,
        .flags=VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,.enabledExtensionCount=1,.ppEnabledExtensionNames=&portability};
    VkInstance instance; CHECK(vkCreateInstance(&ici, NULL, &instance));
    uint32_t count=1; VkPhysicalDevice physical; CHECK(vkEnumeratePhysicalDevices(instance,&count,&physical));
    VkPhysicalDeviceDriverProperties driver={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
    VkPhysicalDeviceProperties2 props={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,.pNext=&driver};
    vkGetPhysicalDeviceProperties2(physical,&props);
    if (count!=1 || driver.driverID!=VK_DRIVER_ID_MESA_KOSMICKRISP) return 2;
    fprintf(stderr,"CACHE_EXPORT_DRIVER id=%u name=%s\n",driver.driverID,driver.driverName);
    VkPhysicalDeviceFeatures supported; vkGetPhysicalDeviceFeatures(physical,&supported);
    if (!supported.geometryShader) return 2;
    uint32_t families=0; vkGetPhysicalDeviceQueueFamilyProperties(physical,&families,NULL);
    VkQueueFamilyProperties *fp=calloc(families,sizeof(*fp)); if(!fp) return 2;
    vkGetPhysicalDeviceQueueFamilyProperties(physical,&families,fp);
    uint32_t family=0; while(family<families && !(fp[family].queueFlags&VK_QUEUE_GRAPHICS_BIT)) family++;
    free(fp); if(family==families) return 2;
    float priority=1;
    VkDeviceQueueCreateInfo qi={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,.queueFamilyIndex=family,.queueCount=1,.pQueuePriorities=&priority};
    VkPhysicalDeviceFeatures features={.geometryShader=VK_TRUE};
    VkDeviceCreateInfo di={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,.queueCreateInfoCount=1,.pQueueCreateInfos=&qi,.pEnabledFeatures=&features};
    VkDevice device; CHECK(vkCreateDevice(physical,&di,NULL,&device));
    VkDescriptorSetLayoutBinding binding={0,VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,1,VK_SHADER_STAGE_COMPUTE_BIT,NULL};
    VkDescriptorSetLayoutCreateInfo slci={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,.bindingCount=1,.pBindings=&binding};
    VkDescriptorSetLayout sl; CHECK(vkCreateDescriptorSetLayout(device,&slci,NULL,&sl));
    VkPipelineLayoutCreateInfo lci={.sType=VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,.setLayoutCount=1,.pSetLayouts=&sl};
    VkPipelineLayout layout; CHECK(vkCreatePipelineLayout(device,&lci,NULL,&layout));
    VkShaderModule compute=module(device,argv[1]),vertex=module(device,argv[2]),geometry=module(device,argv[3]);
    VkSubpassDescription sub={.pipelineBindPoint=VK_PIPELINE_BIND_POINT_GRAPHICS};
    VkRenderPassCreateInfo rpci={.sType=VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,.subpassCount=1,.pSubpasses=&sub};
    VkRenderPass rp; CHECK(vkCreateRenderPass(device,&rpci,NULL,&rp));
    VkPipelineShaderStageCreateInfo stages[2]={
        {.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,.stage=VK_SHADER_STAGE_VERTEX_BIT,.module=vertex,.pName="main"},
        {.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,.stage=VK_SHADER_STAGE_GEOMETRY_BIT,.module=geometry,.pName="main"}};
    VkPipelineVertexInputStateCreateInfo vi={.sType=VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};
    VkPipelineInputAssemblyStateCreateInfo ia={.sType=VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,.topology=VK_PRIMITIVE_TOPOLOGY_POINT_LIST};
    VkPipelineRasterizationStateCreateInfo rs={.sType=VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,.rasterizerDiscardEnable=VK_TRUE,.lineWidth=1};
    VkPipelineCreationFeedback feedback;
    VkPipelineCreationFeedbackCreateInfo fi={.sType=VK_STRUCTURE_TYPE_PIPELINE_CREATION_FEEDBACK_CREATE_INFO,.pPipelineCreationFeedback=&feedback};
    VkGraphicsPipelineCreateInfo gci={.sType=VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,.pNext=&fi,.stageCount=2,.pStages=stages,
        .pVertexInputState=&vi,.pInputAssemblyState=&ia,.pRasterizationState=&rs,.layout=layout,.renderPass=rp};
    VkPipelineCacheCreateInfo cci={.sType=VK_STRUCTURE_TYPE_PIPELINE_CACHE_CREATE_INFO};
    VkPipelineCache cache; CHECK(vkCreatePipelineCache(device,&cci,NULL,&cache));
    size_t bytes; void *data=export_cache(device,cache,"empty",&bytes); free(data);
    VkPipeline msl; CHECK(vkCreateGraphicsPipelines(device,cache,1,&gci,NULL,&msl));
    data=export_cache(device,cache,"msl-only",&bytes); free(data);
    VkPipeline pipelines[16];
    VkSpecializationMapEntry entry={0,0,sizeof(uint32_t)};
    VkSpecializationInfo specialization={.mapEntryCount=1,.pMapEntries=&entry,.dataSize=sizeof(uint32_t)};
    for (uint32_t i=0;i<16;i++) {
        specialization.pData=&i;
        VkComputePipelineCreateInfo ci={.sType=VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,.layout=layout,
            .stage={.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,.stage=VK_SHADER_STAGE_COMPUTE_BIT,.module=compute,.pName="main",.pSpecializationInfo=&specialization}};
        CHECK(vkCreateComputePipelines(device,cache,1,&ci,NULL,&pipelines[i]));
        char label[32]; snprintf(label,sizeof(label),"mixed-%u",i+1);
        data=export_cache(device,cache,label,&bytes); free(data);
    }
    data=export_cache(device,cache,"mixed-final",&bytes);
    cci.initialDataSize=bytes; cci.pInitialData=data;
    VkPipelineCache restored; CHECK(vkCreatePipelineCache(device,&cci,NULL,&restored)); free(data);
    feedback=(VkPipelineCreationFeedback){0};
    VkPipeline restored_msl; CHECK(vkCreateGraphicsPipelines(device,restored,1,&gci,NULL,&restored_msl));
    unsigned msl_hit=!!(feedback.flags&VK_PIPELINE_CREATION_FEEDBACK_APPLICATION_PIPELINE_CACHE_HIT_BIT);
    if (!(feedback.flags&VK_PIPELINE_CREATION_FEEDBACK_VALID_BIT) || !msl_hit) failures++;
    data=export_cache(device,restored,"restored",&bytes); free(data);
    vkDestroyPipeline(device,restored_msl,NULL); vkDestroyPipelineCache(device,restored,NULL);
    for (unsigned i=0;i<16;i++) vkDestroyPipeline(device,pipelines[i],NULL);
    vkDestroyPipeline(device,msl,NULL); vkDestroyPipelineCache(device,cache,NULL);
    vkDestroyRenderPass(device,rp,NULL); vkDestroyShaderModule(device,compute,NULL);
    vkDestroyShaderModule(device,vertex,NULL); vkDestroyShaderModule(device,geometry,NULL);
    vkDestroyPipelineLayout(device,layout,NULL); vkDestroyDescriptorSetLayout(device,sl,NULL);
    vkDestroyDevice(device,NULL); vkDestroyInstance(instance,NULL);
    printf("{\"kind\":\"summary\",\"probes\":%u,\"false_incomplete\":%u,\"other_failures\":%u,\"restored_msl_cache_hit\":%u}\n",
           probes,incomplete,failures,msl_hit);
    return incomplete||failures?1:0;
}
