/* Active vertex-input robustness and null rebinding output gate.
 * Uses explicit minimal feature profiles and expected pixels. Assisted-by: LLM.
 */
#define main geometry_fixture_main
#include "kosmickrisp_geometry_shader.c"
#undef main
#include <time.h>

static unsigned link_repeats = 1;
static bool gpl_separated = false;
static uint64_t monotonic_ns(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts)) abort();
    return (uint64_t)ts.tv_sec * UINT64_C(1000000000) + ts.tv_nsec;
}
static uint64_t thread_cpu_ns(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_THREAD_CPUTIME_ID, &ts)) abort();
    return (uint64_t)ts.tv_sec * UINT64_C(1000000000) + ts.tv_nsec;
}
#define CHECK(call) do { VkResult r=(call); if (r!=VK_SUCCESS) { \
 fprintf(stderr,"%s: %d\n",#call,r); exit(1); } } while (0)

static VkResult make_pipeline(VkDevice d, VkPipelineCache cache,
                              const VkGraphicsPipelineCreateInfo *base,
                              bool gpl, VkPipeline *pipeline) {
    VkGraphicsPipelineCreateInfo ci=*base;
    if (!gpl) return vkCreateGraphicsPipelines(d,cache,1,&ci,NULL,pipeline);
    const VkGraphicsPipelineLibraryFlagsEXT part_flags[4]={
        VK_GRAPHICS_PIPELINE_LIBRARY_VERTEX_INPUT_INTERFACE_BIT_EXT,
        VK_GRAPHICS_PIPELINE_LIBRARY_PRE_RASTERIZATION_SHADERS_BIT_EXT,
        VK_GRAPHICS_PIPELINE_LIBRARY_FRAGMENT_SHADER_BIT_EXT,
        VK_GRAPHICS_PIPELINE_LIBRARY_FRAGMENT_OUTPUT_INTERFACE_BIT_EXT};
    VkPipeline libraries[4]={VK_NULL_HANDLE,VK_NULL_HANDLE,VK_NULL_HANDLE,VK_NULL_HANDLE};
    const unsigned library_count=gpl_separated?4:1;
    VkResult result=VK_SUCCESS;
    for(unsigned part=0;part<library_count;part++) {
        ci=*base;
        VkGraphicsPipelineLibraryCreateInfoEXT parts={
            .sType=VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_LIBRARY_CREATE_INFO_EXT,.pNext=ci.pNext,
            .flags=gpl_separated?part_flags[part]:
                part_flags[0]|part_flags[1]|part_flags[2]|part_flags[3]};
        ci.pNext=&parts; ci.flags=VK_PIPELINE_CREATE_LIBRARY_BIT_KHR;
        if(gpl_separated) {
            ci.stageCount=(part==1||part==2)?1:0;
            ci.pStages=part==1?&base->pStages[0]:part==2?&base->pStages[1]:NULL;
        }
        fprintf(stderr,"MSC_VERTEX_GPL_LIBRARY_BEGIN part=%u flags=%u\n",part,parts.flags);
        uint64_t library_begin=monotonic_ns();
        result=vkCreateGraphicsPipelines(d,cache,1,&ci,NULL,&libraries[part]);
        fprintf(stderr,"MSC_VERTEX_GPL_LIBRARY_END part=%u result=%d ns=%llu\n",part,result,
            (unsigned long long)(monotonic_ns()-library_begin));
        if(result!=VK_SUCCESS)goto cleanup_libraries;
    }
    VkPipelineLibraryCreateInfoKHR link={.sType=VK_STRUCTURE_TYPE_PIPELINE_LIBRARY_CREATE_INFO_KHR,
        .libraryCount=library_count,.pLibraries=libraries};
    VkGraphicsPipelineCreateInfo final={.sType=VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
        .pNext=&link,.layout=ci.layout,.renderPass=ci.renderPass,.subpass=ci.subpass,
        .basePipelineIndex=-1};
    for(unsigned repeat=0;repeat<link_repeats;repeat++) {
        fprintf(stderr,"MSC_VERTEX_GPL_LINK_BEGIN repeat=%u\n",repeat);
        uint64_t link_begin=monotonic_ns();
        result=vkCreateGraphicsPipelines(d,cache,1,&final,NULL,pipeline);
        fprintf(stderr,"MSC_VERTEX_GPL_LINK_END repeat=%u result=%d ns=%llu\n",repeat,result,
            (unsigned long long)(monotonic_ns()-link_begin));
        if(result!=VK_SUCCESS)break;
        if(repeat+1<link_repeats)vkDestroyPipeline(d,*pipeline,NULL);
    }
cleanup_libraries:
    for(unsigned part=0;part<library_count;part++)
        if(libraries[part])vkDestroyPipeline(d,libraries[part],NULL);
    return result;
}

int main(int argc,char **argv) {
    if (argc<4 || argc>18) {
        fprintf(stderr,"usage: %s vertex.spv fragment.spv valid|range|null|override|disabled [--expect-cache-rejection] [--no-input] [--gpl | --gpl-separated] [--zero-stride] [--signed16] [--logical-tail=8|16 | --unaligned=8|16 | --large-offset=2|4] [--link-repeats=N] [--create-only | --record-only --draw-repeats=N [--vary-binding]]\n",argv[0]);
        return 2;
    }
    bool range=!strcmp(argv[3],"range"), null_binding=!strcmp(argv[3],"null");
    bool override=!strcmp(argv[3],"override"), disabled=!strcmp(argv[3],"disabled");
    if (strcmp(argv[3],"valid") && !range && !null_binding && !override && !disabled) return 2;
    bool expect_rejection=false,no_input=false,gpl=false,zero_stride=false;
    bool create_only=false,record_only=false,vary_binding=false,signed16=false;
    unsigned logical_tail_bits=0,unaligned_bits=0,large_offset_gib=0;
    unsigned draw_repeats=10000;
    for (int i=4;i<argc;i++) {
        if (!strcmp(argv[i],"--expect-cache-rejection")) expect_rejection=true;
        else if (!strcmp(argv[i],"--no-input")) no_input=true;
        else if (!strcmp(argv[i],"--gpl")) gpl=true;
        else if (!strcmp(argv[i],"--gpl-separated")) {gpl=true;gpl_separated=true;}
        else if (!strcmp(argv[i],"--zero-stride")) zero_stride=true;
        else if (!strcmp(argv[i],"--signed16")) signed16=true;
        else if (!strcmp(argv[i],"--logical-tail=8")) logical_tail_bits=8;
        else if (!strcmp(argv[i],"--logical-tail=16")) logical_tail_bits=16;
        else if (!strcmp(argv[i],"--unaligned=8")) unaligned_bits=8;
        else if (!strcmp(argv[i],"--unaligned=16")) unaligned_bits=16;
        else if (!strcmp(argv[i],"--large-offset=2")) large_offset_gib=2;
        else if (!strcmp(argv[i],"--large-offset=4")) large_offset_gib=4;
        else if (!strcmp(argv[i],"--create-only")) create_only=true;
        else if (!strcmp(argv[i],"--record-only")) record_only=true;
        else if (!strcmp(argv[i],"--vary-binding")) vary_binding=true;
        else if (!strncmp(argv[i],"--draw-repeats=",15)) {
            char *end=NULL;unsigned long value=strtoul(argv[i]+15,&end,10);
            if(!end||*end||!value||value>100000)return 2;
            draw_repeats=value;
        }
        else if (!strncmp(argv[i],"--link-repeats=",15)) {
            char *end=NULL;unsigned long value=strtoul(argv[i]+15,&end,10);
            if(!end||*end||!value||value>1000)return 2;
            link_repeats=value;
        }
        else return 2;
    }
    if (expect_rejection && !override) return 2;
    if ((signed16 && (no_input || record_only)) ||
        (create_only && record_only) || (vary_binding && !record_only) ||
        (link_repeats>1 && !gpl) || (record_only && strcmp(argv[3],"valid"))) return 2;
    if (((logical_tail_bits!=0)+(unaligned_bits!=0)+(large_offset_gib!=0)>1) ||
        ((logical_tail_bits || unaligned_bits || large_offset_gib) &&
         (signed16 || no_input || record_only || create_only || override || disabled || gpl || zero_stride))) return 2;
    unsigned component_bytes=(logical_tail_bits+unaligned_bits)/8;
    if(component_bytes)zero_stride=true;
    VkDeviceSize large_offset=(VkDeviceSize)large_offset_gib<<30;
    VkDeviceSize vertex_size=128;
    if(large_offset)vertex_size=large_offset+65536;
    if(logical_tail_bits)vertex_size=4+component_bytes;
    /* Align to the component but cross a word boundary, ending at the logical tail. */
    if(unaligned_bits)vertex_size=5*component_bytes;
    uint32_t first_vertex=(uint32_t)(large_offset/16);
    unsigned mismatches=0;
    const uint32_t width=64,height=16,tile=16;
    VkApplicationInfo app={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,.apiVersion=VK_API_VERSION_1_3};
    const char *portability_extension=VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
    bool portability=has_instance_extension(portability_extension);
    VkInstanceCreateInfo ici={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,.pApplicationInfo=&app,
        .flags=portability?VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR:0,
        .enabledExtensionCount=portability?1:0,.ppEnabledExtensionNames=&portability_extension};
    VkInstance instance; CHECK(vkCreateInstance(&ici,NULL,&instance));
    uint32_t count=1; VkPhysicalDevice physical;
    CHECK(vkEnumeratePhysicalDevices(instance,&count,&physical)); if(count!=1)return 1;
    VkPhysicalDeviceDriverProperties driver={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
    VkPhysicalDeviceMaintenance4Properties maintenance4={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MAINTENANCE_4_PROPERTIES,.pNext=&driver};
    VkPhysicalDeviceProperties2 props={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,.pNext=&maintenance4};
    vkGetPhysicalDeviceProperties2(physical,&props);
    if(driver.driverID!=VK_DRIVER_ID_MESA_KOSMICKRISP)return 1;
    VkPhysicalDeviceGraphicsPipelineLibraryFeaturesEXT qgpl={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_GRAPHICS_PIPELINE_LIBRARY_FEATURES_EXT};
    VkPhysicalDevicePipelineRobustnessFeaturesEXT qpr={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PIPELINE_ROBUSTNESS_FEATURES_EXT,.pNext=&qgpl};
    VkPhysicalDeviceRobustness2FeaturesEXT qr2={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ROBUSTNESS_2_FEATURES_EXT,.pNext=&qpr};
    VkPhysicalDeviceFeatures2 qfeatures={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,.pNext=&qr2};
    vkGetPhysicalDeviceFeatures2(physical,&qfeatures);
    bool robust=range||disabled, pipeline_robustness=override||disabled;
    if(large_offset && (!qfeatures.features.sparseBinding || !qfeatures.features.sparseResidencyBuffer ||
       maintenance4.maxBufferSize<vertex_size || props.properties.limits.sparseAddressSpaceSize<vertex_size)){
        printf("{\"unsupported\":\"large sparse vertex buffer features or size limit\"}\n");return 77;
    }
    if ((robust && (!qfeatures.features.robustBufferAccess||!qr2.robustBufferAccess2)) ||
        (override && !qr2.robustBufferAccess2) || (null_binding && !qr2.nullDescriptor) ||
        (pipeline_robustness && !qpr.pipelineRobustness) || (gpl&&!qgpl.graphicsPipelineLibrary)) return 1;
    uint32_t n=0; vkGetPhysicalDeviceQueueFamilyProperties(physical,&n,NULL);
    VkQueueFamilyProperties *families=calloc(n,sizeof(*families));vkGetPhysicalDeviceQueueFamilyProperties(physical,&n,families);
    VkQueueFlags required_queue=VK_QUEUE_GRAPHICS_BIT|(large_offset?VK_QUEUE_SPARSE_BINDING_BIT:0);
    uint32_t family=0;while(family<n && (families[family].queueFlags&required_queue)!=required_queue)family++;
    free(families);if(family==n)return 1;
    float priority=1;VkDeviceQueueCreateInfo qci={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,.queueFamilyIndex=family,.queueCount=1,.pQueuePriorities=&priority};
    VkPhysicalDeviceFeatures enabled={.robustBufferAccess=robust,
        .sparseBinding=large_offset!=0,.sparseResidencyBuffer=large_offset!=0};
    VkPhysicalDeviceRobustness2FeaturesEXT r2={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ROBUSTNESS_2_FEATURES_EXT,
        .robustBufferAccess2=robust,.nullDescriptor=null_binding};
    VkPhysicalDevicePipelineRobustnessFeaturesEXT pr={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PIPELINE_ROBUSTNESS_FEATURES_EXT,.pipelineRobustness=pipeline_robustness};
    VkPhysicalDeviceGraphicsPipelineLibraryFeaturesEXT gp={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_GRAPHICS_PIPELINE_LIBRARY_FEATURES_EXT,.graphicsPipelineLibrary=gpl};
    const char *extensions[4];uint32_t extension_count=0;void *chain=NULL;
    if(robust||null_binding){extensions[extension_count++]=VK_EXT_ROBUSTNESS_2_EXTENSION_NAME;r2.pNext=chain;chain=&r2;}
    if(pipeline_robustness){extensions[extension_count++]=VK_EXT_PIPELINE_ROBUSTNESS_EXTENSION_NAME;pr.pNext=chain;chain=&pr;}
    if(gpl){extensions[extension_count++]=VK_EXT_GRAPHICS_PIPELINE_LIBRARY_EXTENSION_NAME;extensions[extension_count++]=VK_KHR_PIPELINE_LIBRARY_EXTENSION_NAME;gp.pNext=chain;chain=&gp;}
    VkDeviceCreateInfo dci={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,.pNext=chain,.queueCreateInfoCount=1,.pQueueCreateInfos=&qci,
        .pEnabledFeatures=&enabled,.enabledExtensionCount=extension_count,.ppEnabledExtensionNames=extensions};
    VkDevice d;CHECK(vkCreateDevice(physical,&dci,NULL,&d));
    fprintf(stderr,"MSC_VERTEX_PROFILE robustBufferAccess=%u robustBufferAccess2=%u nullDescriptor=%u pipelineRobustness=%u graphicsPipelineLibrary=%u no_input=%u\n",
        robust,robust,null_binding,pipeline_robustness,gpl,no_input);
    fprintf(stderr,"MSC_VERTEX_INPUT signed16_format=%u shader_input_bits=32\n",signed16);
    if(logical_tail_bits || large_offset)fprintf(stderr,"MSC_VERTEX_EDGE logical_tail_bits=%u virtual_bytes=%llu first_vertex=%u sparseBinding=%u sparseResidencyBuffer=%u other_core_features_except_profile=0\n",
        logical_tail_bits,(unsigned long long)vertex_size,first_vertex,large_offset!=0,large_offset!=0);
    if(component_bytes || large_offset)fprintf(stderr,"MSC_VERTEX_LIMITS maxBufferSize=%llu sparseAddressSpaceSize=%llu residencyNonResidentStrict=%u\n",
        (unsigned long long)maintenance4.maxBufferSize,(unsigned long long)props.properties.limits.sparseAddressSpaceSize,
        props.properties.sparseProperties.residencyNonResidentStrict);
    VkQueue q;vkGetDeviceQueue(d,family,0,&q);
    VkImageCreateInfo imci={.sType=VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,.imageType=VK_IMAGE_TYPE_2D,.format=VK_FORMAT_R8G8B8A8_UNORM,
        .extent={width,height,1},.mipLevels=1,.arrayLayers=1,.samples=VK_SAMPLE_COUNT_1_BIT,.tiling=VK_IMAGE_TILING_OPTIMAL,
        .usage=VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT|VK_IMAGE_USAGE_TRANSFER_SRC_BIT};
    VkImage image;CHECK(vkCreateImage(d,&imci,NULL,&image));
    VkMemoryRequirements req;vkGetImageMemoryRequirements(d,image,&req);
    uint32_t type=memory_type(physical,req.memoryTypeBits,VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);if(type==UINT32_MAX)return 1;
    VkMemoryAllocateInfo mai={.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,.allocationSize=req.size,.memoryTypeIndex=type};
    VkDeviceMemory image_memory;CHECK(vkAllocateMemory(d,&mai,NULL,&image_memory));CHECK(vkBindImageMemory(d,image,image_memory,0));
    VkImageViewCreateInfo vci={.sType=VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,.image=image,.viewType=VK_IMAGE_VIEW_TYPE_2D,.format=imci.format,
        .subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1}};
    VkImageView view;CHECK(vkCreateImageView(d,&vci,NULL,&view));
    VkAttachmentDescription attachment={.format=imci.format,.samples=VK_SAMPLE_COUNT_1_BIT,.loadOp=VK_ATTACHMENT_LOAD_OP_CLEAR,.storeOp=VK_ATTACHMENT_STORE_OP_STORE,
        .stencilLoadOp=VK_ATTACHMENT_LOAD_OP_DONT_CARE,.stencilStoreOp=VK_ATTACHMENT_STORE_OP_DONT_CARE,.initialLayout=VK_IMAGE_LAYOUT_UNDEFINED,.finalLayout=VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL};
    VkAttachmentReference color={0,VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};
    VkSubpassDescription subpass={.pipelineBindPoint=VK_PIPELINE_BIND_POINT_GRAPHICS,.colorAttachmentCount=1,.pColorAttachments=&color};
    VkSubpassDependency dep={.srcSubpass=0,.dstSubpass=VK_SUBPASS_EXTERNAL,.srcStageMask=VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
        .dstStageMask=VK_PIPELINE_STAGE_TRANSFER_BIT,.srcAccessMask=VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,.dstAccessMask=VK_ACCESS_TRANSFER_READ_BIT};
    VkRenderPassCreateInfo rpci={.sType=VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,.attachmentCount=1,.pAttachments=&attachment,.subpassCount=1,.pSubpasses=&subpass,.dependencyCount=1,.pDependencies=&dep};
    VkRenderPass rp;CHECK(vkCreateRenderPass(d,&rpci,NULL,&rp));
    VkFramebufferCreateInfo fbci={.sType=VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,.renderPass=rp,.attachmentCount=1,.pAttachments=&view,.width=width,.height=height,.layers=1};
    VkFramebuffer fb;CHECK(vkCreateFramebuffer(d,&fbci,NULL,&fb));
    VkPipelineLayoutCreateInfo plci={.sType=VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO};VkPipelineLayout pl;CHECK(vkCreatePipelineLayout(d,&plci,NULL,&pl));
    VkPipelineCacheCreateInfo pcci={.sType=VK_STRUCTURE_TYPE_PIPELINE_CACHE_CREATE_INFO};VkPipelineCache cache;CHECK(vkCreatePipelineCache(d,&pcci,NULL,&cache));
    VkShaderModule shaders[2]={load_shader(d,argv[1]),load_shader(d,argv[2])};if(!shaders[0]||!shaders[1])return 1;
    VkPipelineShaderStageCreateInfo stages[2]={
        {.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,.stage=VK_SHADER_STAGE_VERTEX_BIT,.module=shaders[0],.pName="main"},
        {.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,.stage=VK_SHADER_STAGE_FRAGMENT_BIT,.module=shaders[1],.pName="main"}};
    VkVertexInputBindingDescription binding={0,zero_stride?0:16,VK_VERTEX_INPUT_RATE_VERTEX};
    fprintf(stderr,"MSC_VERTEX_STRIDE bytes=%u\n",binding.stride);
    VkVertexInputAttributeDescription attribute={0,0,
        logical_tail_bits==8?VK_FORMAT_R8_UNORM:logical_tail_bits==16?VK_FORMAT_R16_UNORM:
        signed16?VK_FORMAT_R16G16B16A16_SINT:VK_FORMAT_R32G32B32A32_SFLOAT,logical_tail_bits?4:16};
    if(unaligned_bits){
        attribute.format=unaligned_bits==8?VK_FORMAT_R8G8B8A8_UNORM:VK_FORMAT_R16G16B16A16_UNORM;
        attribute.offset=component_bytes;
    }
    VkFormatProperties vertex_format;vkGetPhysicalDeviceFormatProperties(physical,attribute.format,&vertex_format);
    if(!(vertex_format.bufferFeatures&VK_FORMAT_FEATURE_VERTEX_BUFFER_BIT))return 77;
    VkPipelineVertexInputStateCreateInfo vi={.sType=VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,.vertexBindingDescriptionCount=1,.pVertexBindingDescriptions=&binding,.vertexAttributeDescriptionCount=1,.pVertexAttributeDescriptions=&attribute};
    VkPipelineInputAssemblyStateCreateInfo ia={.sType=VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,.topology=VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST};
    VkViewport viewport={0,0,width,height,0,1};VkRect2D rect={{0,0},{width,height}};
    VkPipelineViewportStateCreateInfo vp={.sType=VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,.viewportCount=1,.pViewports=&viewport,.scissorCount=1,.pScissors=&rect};
    VkPipelineRasterizationStateCreateInfo rs={.sType=VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,.polygonMode=VK_POLYGON_MODE_FILL,.lineWidth=1};
    VkPipelineMultisampleStateCreateInfo ms={.sType=VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,.rasterizationSamples=VK_SAMPLE_COUNT_1_BIT};
    VkPipelineColorBlendAttachmentState ba={.colorWriteMask=15};VkPipelineColorBlendStateCreateInfo bs={.sType=VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,.attachmentCount=1,.pAttachments=&ba};
    VkDynamicState dynamic=VK_DYNAMIC_STATE_SCISSOR;VkPipelineDynamicStateCreateInfo ds={.sType=VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO,.dynamicStateCount=1,.pDynamicStates=&dynamic};
    VkPipelineRobustnessCreateInfoEXT robustness={.sType=VK_STRUCTURE_TYPE_PIPELINE_ROBUSTNESS_CREATE_INFO_EXT,
        .vertexInputs=VK_PIPELINE_ROBUSTNESS_BUFFER_BEHAVIOR_DISABLED_EXT};
    VkGraphicsPipelineCreateInfo pci={.sType=VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,.pNext=pipeline_robustness?&robustness:NULL,
        .stageCount=2,.pStages=stages,.pVertexInputState=&vi,.pInputAssemblyState=&ia,.pViewportState=&vp,.pRasterizationState=&rs,
        .pMultisampleState=&ms,.pColorBlendState=&bs,.pDynamicState=&ds,.layout=pl,.renderPass=rp,.basePipelineIndex=-1};
    VkPipeline pipelines[3]={VK_NULL_HANDLE,VK_NULL_HANDLE,VK_NULL_HANDLE};
    fprintf(stderr,"MSC_VERTEX_PIPELINE first=begin effective_vertex_override=%s\n",pipeline_robustness?"disabled":"device_default");
    CHECK(make_pipeline(d,cache,&pci,gpl,&pipelines[0]));
    VkResult rejected_result=VK_SUCCESS;
    if(override){
        robustness.vertexInputs=VK_PIPELINE_ROBUSTNESS_BUFFER_BEHAVIOR_ROBUST_BUFFER_ACCESS_2_EXT;
        fprintf(stderr,"MSC_VERTEX_PIPELINE robust_override=begin\n");
        rejected_result=make_pipeline(d,cache,&pci,gpl,&pipelines[1]);
        fprintf(stderr,"MSC_VERTEX_PIPELINE robust_override=result:%d\n",rejected_result);
        if((rejected_result!=VK_SUCCESS)!=expect_rejection)return 1;
        robustness.vertexInputs=VK_PIPELINE_ROBUSTNESS_BUFFER_BEHAVIOR_DISABLED_EXT;
        fprintf(stderr,"MSC_VERTEX_PIPELINE eligible_reentry=begin\n");
        CHECK(make_pipeline(d,cache,&pci,gpl,&pipelines[2]));
    }
    if(create_only) {
        printf("{\"mode\":\"create-only\",\"output_verified\":false,\"profile\":\"%s\",\"gpl\":%s,\"separate_libraries\":%s,\"link_repeats\":%u}\n",
            argv[3],gpl?"true":"false",gpl_separated?"true":"false",link_repeats);
        goto cleanup_pipelines;
    }
    VkBuffer buffers[2],staging=VK_NULL_HANDLE;VkDeviceMemory buffer_memory[2],staging_memory=VK_NULL_HANDLE;
    VkDeviceSize allocation_size[2];
    for(uint32_t i=0;i<2;i++){
        bool sparse_vertex=large_offset && i==0;
        VkBufferCreateInfo bci={.sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,.size=i?width*height*4:vertex_size,
            .usage=i?VK_BUFFER_USAGE_TRANSFER_DST_BIT:VK_BUFFER_USAGE_VERTEX_BUFFER_BIT|(sparse_vertex?VK_BUFFER_USAGE_TRANSFER_DST_BIT:0),
            .flags=sparse_vertex?VK_BUFFER_CREATE_SPARSE_BINDING_BIT|VK_BUFFER_CREATE_SPARSE_RESIDENCY_BIT:0};
        CHECK(vkCreateBuffer(d,&bci,NULL,&buffers[i]));vkGetBufferMemoryRequirements(d,buffers[i],&req);
        if(sparse_vertex && req.alignment!=65536)return 77;
        type=memory_type(physical,req.memoryTypeBits,sparse_vertex?VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT:VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT);if(type==UINT32_MAX)return 1;
        allocation_size[i]=sparse_vertex?65536:req.size;
        mai=(VkMemoryAllocateInfo){.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,.allocationSize=allocation_size[i],.memoryTypeIndex=type};
        CHECK(vkAllocateMemory(d,&mai,NULL,&buffer_memory[i]));
        if(!sparse_vertex)CHECK(vkBindBufferMemory(d,buffers[i],buffer_memory[i],0));
    }
    if(large_offset){
        VkSparseMemoryBind page={.resourceOffset=large_offset,.size=65536,.memory=buffer_memory[0]};
        VkSparseBufferMemoryBindInfo binding_info={buffers[0],1,&page};
        VkBindSparseInfo sparse_info={.sType=VK_STRUCTURE_TYPE_BIND_SPARSE_INFO,.bufferBindCount=1,.pBufferBinds=&binding_info};
        VkFenceCreateInfo fence_info={.sType=VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};VkFence binding_fence;
        CHECK(vkCreateFence(d,&fence_info,NULL,&binding_fence));
        CHECK(vkQueueBindSparse(q,1,&sparse_info,binding_fence));
        CHECK(vkWaitForFences(d,1,&binding_fence,VK_TRUE,UINT64_C(10000000000)));
        vkDestroyFence(d,binding_fence,NULL);
        VkBufferCreateInfo staging_info={.sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,.size=128,.usage=VK_BUFFER_USAGE_TRANSFER_SRC_BIT};
        CHECK(vkCreateBuffer(d,&staging_info,NULL,&staging));vkGetBufferMemoryRequirements(d,staging,&req);
        type=memory_type(physical,req.memoryTypeBits,VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT);if(type==UINT32_MAX)return 1;
        mai=(VkMemoryAllocateInfo){.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,.allocationSize=req.size,.memoryTypeIndex=type};
        CHECK(vkAllocateMemory(d,&mai,NULL,&staging_memory));CHECK(vkBindBufferMemory(d,staging,staging_memory,0));
    }
    VkDeviceMemory upload_memory=large_offset?staging_memory:buffer_memory[0];
    float *vertices;CHECK(vkMapMemory(d,upload_memory,0,VK_WHOLE_SIZE,0,(void**)&vertices));
    if(logical_tail_bits){
        memset(vertices,0xe7,(size_t)allocation_size[0]);
        if(logical_tail_bits==8)((uint8_t*)vertices)[4]=64;
        else{uint16_t value=32768;memcpy((uint8_t*)vertices+4,&value,sizeof(value));}
    }else if(unaligned_bits){
        const uint8_t rgba[4]={64,128,191,255};
        memset(vertices,0xe7,(size_t)allocation_size[0]);
        if(unaligned_bits==8){
            memcpy((uint8_t*)vertices+component_bytes,rgba,sizeof(rgba));
        }else{
            uint16_t wide[4];
            for(unsigned c=0;c<4;c++)wide[c]=rgba[c]*257u;
            memcpy((uint8_t*)vertices+component_bytes,wide,sizeof(wide));
        }
    }else{
      for(uint32_t i=0;i<32;i++)vertices[i]=0.875f;
      for(uint32_t v=0;v<3;v++){
        if(signed16){
            const int16_t color[4]={-16384,-8192,0,16384};
            memcpy(vertices+8+4*v,color,sizeof(color));
        }else{
            vertices[8+4*v]=0.25f;vertices[9+4*v]=0.5f;vertices[10+4*v]=0.75f;vertices[11+4*v]=1.0f;
        }
      }
    }
    VkMappedMemoryRange mapped={.sType=VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE,.memory=upload_memory,.size=VK_WHOLE_SIZE};
    CHECK(vkFlushMappedMemoryRanges(d,1,&mapped));vkUnmapMemory(d,upload_memory);
    VkCommandPoolCreateInfo cpci={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,.queueFamilyIndex=family};VkCommandPool pool;CHECK(vkCreateCommandPool(d,&cpci,NULL,&pool));
    VkCommandBufferAllocateInfo cbai={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,.commandPool=pool,.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,.commandBufferCount=1};
    VkCommandBuffer cmd;CHECK(vkAllocateCommandBuffers(d,&cbai,&cmd));
    VkCommandBufferBeginInfo begin={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};CHECK(vkBeginCommandBuffer(cmd,&begin));
    if(large_offset){
        VkBufferCopy upload={.dstOffset=large_offset,.size=128};vkCmdCopyBuffer(cmd,staging,buffers[0],1,&upload);
        VkMemoryBarrier dependency={.sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,.srcAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT,
            .dstAccessMask=VK_ACCESS_VERTEX_ATTRIBUTE_READ_BIT|VK_ACCESS_SHADER_READ_BIT};
        vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_PIPELINE_STAGE_VERTEX_INPUT_BIT|VK_PIPELINE_STAGE_VERTEX_SHADER_BIT,
            0,1,&dependency,0,NULL,0,NULL);
    }
    VkClearValue clear={.color={.float32={17.0f/255,51.0f/255,85.0f/255,1}}};
    VkRenderPassBeginInfo rpbi={.sType=VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,.renderPass=rp,.framebuffer=fb,.renderArea=rect,.clearValueCount=1,.pClearValues=&clear};
    vkCmdBeginRenderPass(cmd,&rpbi,VK_SUBPASS_CONTENTS_INLINE);
    uint64_t recording_ns=0,recording_cpu_ns=0;
    if(record_only){
        VkRect2D scissor={{0,0},{tile,height}};
        vkCmdSetScissor(cmd,0,1,&scissor);
        vkCmdBindPipeline(cmd,VK_PIPELINE_BIND_POINT_GRAPHICS,pipelines[0]);
        uint64_t begin_ns=monotonic_ns();
        uint64_t begin_cpu_ns=thread_cpu_ns();
        for(unsigned i=0;i<draw_repeats;i++){
            VkDeviceSize offset=16,size=(vary_binding && (i&1))?48:64;
            vkCmdBindVertexBuffers2(cmd,0,1,&buffers[0],&offset,&size,NULL);
            vkCmdDraw(cmd,3,1,0,0);
        }
        recording_cpu_ns=thread_cpu_ns()-begin_cpu_ns;
        recording_ns=monotonic_ns()-begin_ns;
    } else for(uint32_t i=0;i<3;i++){
        if(i==1 && override && expect_rejection)continue;
        VkPipeline pipeline=override?pipelines[i]:pipelines[0];
        VkRect2D scissor={{(int32_t)(i*tile),0},{tile,height}};vkCmdSetScissor(cmd,0,1,&scissor);
        vkCmdBindPipeline(cmd,VK_PIPELINE_BIND_POINT_GRAPHICS,pipeline);
        VkBuffer vertex=(i==1 && null_binding)?VK_NULL_HANDLE:buffers[0];
        VkDeviceSize offset=vertex?16:0,size=(i==1 && (range||override))?16:64;
        if(component_bytes){
            offset=vertex && i==1 && range?component_bytes:0;
            size=VK_WHOLE_SIZE;
        }else if(large_offset){
            size=i==1 && range?large_offset+16:vertex_size-16;
        }
        if(component_bytes || large_offset)fprintf(stderr,"MSC_VERTEX_DRAW region=%u null=%u offset=%llu size=%llu first_vertex=%u attribute_offset=%u\n",
            i,vertex==VK_NULL_HANDLE,(unsigned long long)offset,(unsigned long long)size,first_vertex,attribute.offset);
        vkCmdBindVertexBuffers2(cmd,0,1,&vertex,&offset,vertex?&size:NULL,NULL);
        vkCmdDraw(cmd,3,1,first_vertex,0);
    }
    vkCmdEndRenderPass(cmd);
    if(!record_only){
    VkBufferImageCopy copy={.imageSubresource={VK_IMAGE_ASPECT_COLOR_BIT,0,0,1},.imageExtent={width,height,1}};
    vkCmdCopyImageToBuffer(cmd,image,VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,buffers[1],1,&copy);
    VkMemoryBarrier barrier={.sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,.srcAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT,.dstAccessMask=VK_ACCESS_HOST_READ_BIT};
    vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_PIPELINE_STAGE_HOST_BIT,0,1,&barrier,0,NULL,0,NULL);
    }
    CHECK(vkEndCommandBuffer(cmd));
    VkFence fence=VK_NULL_HANDLE;
    if(record_only){
        printf("{\"mode\":\"record-only\",\"output_verified\":false,\"draws\":%u,\"binding_changes\":%s,\"recording_ns\":%llu,\"ns_per_draw\":%.3f,\"recording_cpu_ns\":%llu,\"cpu_ns_per_draw\":%.3f}\n",
            draw_repeats,vary_binding?"true":"false",(unsigned long long)recording_ns,
            (double)recording_ns/draw_repeats,(unsigned long long)recording_cpu_ns,
            (double)recording_cpu_ns/draw_repeats);
        goto cleanup_commands;
    }
    VkSubmitInfo submit={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,.commandBufferCount=1,.pCommandBuffers=&cmd};
    VkFenceCreateInfo fci={.sType=VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};CHECK(vkCreateFence(d,&fci,NULL,&fence));
    CHECK(vkQueueSubmit(q,1,&submit,fence));CHECK(vkWaitForFences(d,1,&fence,VK_TRUE,UINT64_C(10000000000)));
    unsigned char *pixels;CHECK(vkMapMemory(d,buffer_memory[1],0,VK_WHOLE_SIZE,0,(void**)&pixels));
    mapped.memory=buffer_memory[1];CHECK(vkInvalidateMappedMemoryRanges(d,1,&mapped));
    for(uint32_t y=0;y<height;y++)for(uint32_t x=0;x<width;x++){
        unsigned region=x/tile;int expected[4]={64,128,191,255};
        if(logical_tail_bits){expected[0]=logical_tail_bits==8?64:128;expected[1]=0;expected[2]=0;}
        if(signed16){expected[0]=0;expected[1]=64;expected[2]=128;expected[3]=255;}
        if(region==3 || (region==1 && override && expect_rejection)){expected[0]=17;expected[1]=51;expected[2]=85;expected[3]=255;}
        else if(region==1 && (range||null_binding||override) && !no_input){
            for(int c=0;c<4;c++)expected[c]=signed16?128:0;
            if(logical_tail_bits)expected[3]=255;
        }
        for(unsigned c=0;c<4;c++)if(abs((int)pixels[(y*width+x)*4+c]-expected[c])>1){
            if(mismatches<8)fprintf(stderr,"pixel(%u,%u) channel%u: %u != %d\n",x,y,c,pixels[(y*width+x)*4+c],expected[c]);mismatches++;
        }
    }
    printf("{\"profile\":\"%s\",\"no_input\":%s,\"gpl\":%s,\"pixels_checked\":%u,\"channel_mismatches\":%u,\"robust_override_result\":%d,\"enabled_features\":{\"robustBufferAccess\":%u,\"robustBufferAccess2\":%u,\"nullDescriptor\":%u,\"pipelineRobustness\":%u,\"graphicsPipelineLibrary\":%u,\"storageInputOutput16\":%u,\"shaderInt16\":%u,\"sparseBinding\":%u,\"sparseResidencyBuffer\":%u},\"signed16\":%s,\"edge\":{\"logical_tail_bits\":%u,\"unaligned_bits\":%u,\"large_offset_gib\":%u,\"vertex_buffer_size\":%llu,\"vertex_backing_bytes\":%llu,\"first_vertex\":%u,\"padded_tail_poison\":%u}}\n",
        argv[3],no_input?"true":"false",gpl?"true":"false",width*height,mismatches,rejected_result,robust,robust,null_binding,pipeline_robustness,gpl,0,0,large_offset!=0,large_offset!=0,signed16?"true":"false",
        logical_tail_bits,unaligned_bits,large_offset_gib,(unsigned long long)vertex_size,(unsigned long long)allocation_size[0],first_vertex,component_bytes?0xe7:0);
    vkUnmapMemory(d,buffer_memory[1]);
cleanup_commands:
    if(fence)vkDestroyFence(d,fence,NULL);
    vkDestroyCommandPool(d,pool,NULL);
    if(staging)vkDestroyBuffer(d,staging,NULL);
    if(staging_memory)vkFreeMemory(d,staging_memory,NULL);
    for(uint32_t i=0;i<2;i++){vkDestroyBuffer(d,buffers[i],NULL);vkFreeMemory(d,buffer_memory[i],NULL);}
cleanup_pipelines:
    for(uint32_t i=0;i<2;i++)vkDestroyShaderModule(d,shaders[i],NULL);
    for(uint32_t i=0;i<3;i++)if(pipelines[i])vkDestroyPipeline(d,pipelines[i],NULL);
    vkDestroyPipelineCache(d,cache,NULL);vkDestroyPipelineLayout(d,pl,NULL);vkDestroyFramebuffer(d,fb,NULL);vkDestroyRenderPass(d,rp,NULL);
    vkDestroyImageView(d,view,NULL);vkDestroyImage(d,image,NULL);vkFreeMemory(d,image_memory,NULL);vkDestroyDevice(d,NULL);vkDestroyInstance(instance,NULL);
    return mismatches!=0;
}
