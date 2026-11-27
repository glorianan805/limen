/* Render/readback minLOD semantics with one pipeline and live descriptor values. */
#define main geometry_fixture_main
#include "kosmickrisp_geometry_shader.c"
#undef main
#include <math.h>

#define CHECK(call) do { VkResult r = (call); if (r != VK_SUCCESS) { \
    fprintf(stderr, "%s: %d\n", #call, r); exit(2); } } while (0)

struct view_case { uint32_t base; float min_lod; };
static struct view_case cases[][2] = {
    {{0, 0.0f}, {0, 0.0f}},
    {{0, 0.1f}, {0, 1.1f}},
    {{0, 0.9999f}, {0, 1.0f}},
    {{1, 0.75f}, {1, 2.25f}},
    {{0, 2.5f}, {1, 1.5f}},
    {{1, 1.5f}, {1, 1.5f}},
    {{0, 0.0f}, {0, 0.0f}},
    {{UINT32_MAX, 0.0f}, {0, 1.1f}},
    {{0, 1.1f}, {0, 0.0f}},
};
static bool sampler_clamped, separate, filter_pattern, swap_filter, anisotropic, nonuniform, nonuniform_queries, bias_boundary, varying_footprint, sampler_churn;
static float sampler_minimum[2], sampler_maximum[2] = {3, 3};
static bool query_custom_minmax, query_swap_mip;
static const float query_sampler_bias[2] = {.25f, -.25f};

static bool query_nearest(unsigned sampler)
{
    return (sampler == 0) != query_swap_mip;
}

/* Independent OpImageQueryLod oracle: each shader column has an axis-aligned
 * power-of-two footprint. Vulkan textures.adoc defines the result as
 * (d_l - level_base, lambda'), with sampler clamps before image-view selection.
 * The spec also permits floor(view.minLod); check that alternative explicitly.
 * Query mode avoids half-integer nearest-mip ties and divergent derivatives. */
static float expected_query(struct view_case view, unsigned column,
                            unsigned channel, unsigned sampler, bool integer_minimum)
{
    if (channel >= 2 || view.base == UINT32_MAX)
        return channel == 3 ? 1.f : 0.f;
    float lambda = (float)column - 4.f - view.base + query_sampler_bias[sampler];
    if (channel == 1) return lambda;
    float clamped = fminf(fmaxf(lambda, sampler_minimum[sampler]), sampler_maximum[sampler]);
    float level = view.base + fminf(fmaxf(clamped, 0.f), 3.f-view.base);
    float view_minimum = integer_minimum ? floorf(view.min_lod) : view.min_lod;
    level = fmaxf(level, view_minimum);
    if (query_nearest(sampler)) level = floorf(level+.5f);
    return level-view.base;
}
static const char *phase_names[] = {
    "zero", "fractional", "floor-boundary", "base-mip",
    "live-update", "descriptor-copy", "update-back", "null", "restore",
};

static void make_image(VkPhysicalDevice p, VkDevice d, unsigned width, unsigned height,
                       unsigned levels, VkImageUsageFlags usage, VkImage *image, VkDeviceMemory *memory)
{
    VkImageCreateInfo ci = {.sType=VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO, .imageType=VK_IMAGE_TYPE_2D,
        .format=VK_FORMAT_R32G32B32A32_SFLOAT, .extent={width,height,1}, .mipLevels=levels,
        .arrayLayers=1, .samples=VK_SAMPLE_COUNT_1_BIT, .tiling=VK_IMAGE_TILING_OPTIMAL, .usage=usage};
    CHECK(vkCreateImage(d, &ci, NULL, image));
    VkMemoryRequirements req; vkGetImageMemoryRequirements(d, *image, &req);
    uint32_t type = memory_type(p, req.memoryTypeBits, 0);
    if (type == UINT32_MAX) exit(2);
    VkMemoryAllocateInfo ai = {.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize=req.size, .memoryTypeIndex=type};
    CHECK(vkAllocateMemory(d, &ai, NULL, memory));
    CHECK(vkBindImageMemory(d, *image, *memory, 0));
}

static float pattern_texel(unsigned level, int x, int y, unsigned channel)
{
    int size=8>>level;
    x=x<0?0:x>=size?size-1:x;
    y=y<0?0:y>=size?size-1:y;
    return (level+channel+1)*.125f + (level>=2 && ((x+y)&1) ? .25f : 0);
}

static float sample_level(unsigned level, float u, float v, bool linear, unsigned channel)
{
    int size=8>>level;
    if (!linear) return pattern_texel(level,(int)floorf(u*size),(int)floorf(v*size),channel);
    float x=u*size-.5f,y=v*size-.5f;
    int ix=(int)floorf(x),iy=(int)floorf(y);
    float fx=x-ix,fy=y-iy;
    return (1-fy)*((1-fx)*pattern_texel(level,ix,iy,channel)+fx*pattern_texel(level,ix+1,iy,channel))+
        fy*((1-fx)*pattern_texel(level,ix,iy+1,channel)+fx*pattern_texel(level,ix+1,iy+1,channel));
}

static float expected_pattern(struct view_case view, unsigned op, unsigned channel, unsigned image, unsigned row, unsigned forced_taps)
{
    float u=(op+.5f)*.125f+.03f,v=(row+.5f)*.125f+.07f;
    float lambda=op==1?.5f:op==2?-(float)view.base:op==3?(anisotropic?0.f:2.f)-view.base:op==4?3.f:op==5?-1.f:0.f;
    if (varying_footprint && op==2) {
        float x=op+.5f,y=row+.5f;
        u=x*y*.125f; v=y*.125f;
        lambda=log2f(sqrtf(x*x+1))-view.base;
    }
    if (bias_boundary) {
        if (op==2) {
            lambda=-(float)view.base;
            u=.24f+(op+.5f)/262144.f; v=.38f+(row+.5f)/262144.f;
        } else lambda+=15;
    }
    lambda=fminf(fmaxf(lambda,sampler_minimum[image]),sampler_maximum[image]);
    bool linear=anisotropic || (lambda>0 ? !swap_filter : swap_filter);
    float lod=fminf(fmaxf(view.base+fmaxf(lambda,0),view.min_lod),3);
    unsigned lower=(unsigned)floorf(lod),upper=lower<3?lower+1:lower;
    float weight=lod-lower,result=0;
    unsigned taps=forced_taps?forced_taps:anisotropic && op==3?4:1;
    if (op==3) { u=.24f; v=.38f; }
    for (unsigned i=0;i<taps;i++) {
        float x=u+(taps>1?(-.5f+(i+1.f)/(taps+1.f))*.5f:0);
        result+=(1-weight)*sample_level(lower,x,v,linear,channel)+weight*sample_level(upper,x,v,linear,channel);
    }
    return result/taps;
}

static float expected(struct view_case view, unsigned op, unsigned channel, unsigned image, unsigned row)
{
    if (view.base == UINT32_MAX)
        return (op == 6 || op == 7) && channel == 3 ? 1.0f : 0.0f;
    if (op == 8 || op == 9) return 0.0f;
    if (op == 10) return view.base ? 0.0f : (4.0f + channel) * 0.125f;
    if (op == 11) return 0.0f;
    float clamp = fmaxf(view.min_lod - view.base, 0.0f);
    uint32_t integer = (uint32_t)clamp;
    if (op == 6) {
        if (bias_boundary) return channel==3?1:0;
        if (channel == 0) return sampler_minimum[image];
        if (channel == 1) return -(float)view.base;
        return channel == 3 ? 1 : 0;
    }
    if (op == 7)
        return channel < 2 ? (float)(8u >> view.base) : channel == 2 ? 4.0f-view.base : 1.0f;
    if (filter_pattern && op < 6) return expected_pattern(view, op, channel, image, row, 0);
    if (op == 5) return integer ? 0.0f : (view.base + 1.0f) * 0.125f;
    if (op == 3 || op == 4) {
        unsigned lod = op-3;
        return lod < integer ? 0.0f : (view.base + lod + channel + 1.0f) * 0.125f;
    }
    float lod = fmaxf(fminf(fmaxf(op == 1 ? 0.5f : 0.0f,
        sampler_minimum[image]), sampler_maximum[image]), clamp);
    return (view.base + lod + channel + 1.0f) * 0.125f;
}

int main(int argc, char **argv)
{
    if (argc < 3) return 2;
    bool disabled=false, pushed=false;
    for (int i=3;i<argc;i++) {
        if (!strcmp(argv[i], "--disable-minlod")) disabled=true;
        else if (!strcmp(argv[i], "--push")) pushed=true;
        else if (!strcmp(argv[i], "--sampler-clamp")) sampler_clamped=true;
        else if (!strcmp(argv[i], "--separate")) separate=true;
        else if (!strcmp(argv[i], "--filter-pattern")) filter_pattern=true;
        else if (!strcmp(argv[i], "--swap-filter")) swap_filter=true;
        else if (!strcmp(argv[i], "--anisotropy")) anisotropic=true;
        else if (!strcmp(argv[i], "--nonuniform")) nonuniform=true;
        else if (!strcmp(argv[i], "--nonuniform-queries")) nonuniform_queries=true;
        else if (!strcmp(argv[i], "--bias-boundary")) bias_boundary=true;
        else if (!strcmp(argv[i], "--varying-footprint")) varying_footprint=true;
        else if (!strcmp(argv[i], "--sampler-churn")) sampler_churn=true;
        else if (!strcmp(argv[i], "--query-custom-minmax")) query_custom_minmax=true;
        else if (!strcmp(argv[i], "--query-swap-mip")) query_swap_mip=true;
        else return 2;
    }
    if ((anisotropic && (!filter_pattern || sampler_clamped)) || (swap_filter && !filter_pattern) ||
        (nonuniform_queries && !nonuniform) || (bias_boundary && (!filter_pattern || anisotropic || nonuniform)) ||
        (varying_footprint && (!filter_pattern || anisotropic || nonuniform || bias_boundary || sampler_clamped))) return 2;
    if ((query_swap_mip && !query_custom_minmax) ||
        (query_custom_minmax && (sampler_clamped || filter_pattern || swap_filter || anisotropic ||
         nonuniform || nonuniform_queries || bias_boundary || varying_footprint || sampler_churn))) return 2;
    if (query_custom_minmax) {
        sampler_minimum[0]=.25f; sampler_maximum[0]=1.75f;
        sampler_minimum[1]=.75f; sampler_maximum[1]=2.25f;
        /* Keep both allowed nearest-mip rounding rules identical. */
        for (unsigned phase=0;phase<9;phase++) for (unsigned i=0;i<2;i++) {
            float *minimum=&cases[phase][i].min_lod;
            if (*minimum==1.5f || *minimum==2.5f) *minimum+=.125f;
        }
    }
    if (filter_pattern) sampler_minimum[0]=sampler_maximum[0]=sampler_minimum[1]=sampler_maximum[1]=0;
    if (sampler_clamped) {
        sampler_minimum[0]=sampler_maximum[0]=0.25f;
        sampler_minimum[1]=sampler_maximum[1]=separate?0.75f:0.25f;
    }
    if (filter_pattern)
        for (unsigned phase=0;phase<9;phase++)
            for (unsigned i=0;i<2;i++) {
                float *lod=&cases[phase][i].min_lod;
                if (*lod==.1f) *lod=.125f;
                else if (*lod==1.1f) *lod=1.125f;
            }
    if (bias_boundary) {
        sampler_minimum[0]=sampler_minimum[1]=0;
        sampler_maximum[0]=sampler_maximum[1]=.25f;
    }
    if (varying_footprint) {
        sampler_minimum[0]=sampler_minimum[1]=0;
        sampler_maximum[0]=sampler_maximum[1]=3;
        for (unsigned phase=0;phase<9;phase++) for (unsigned i=0;i<2;i++)
            if (cases[phase][i].base!=UINT32_MAX)
                cases[phase][i].min_lod=fmaxf(cases[phase][i].min_lod,cases[phase][i].base+1.5f);
    }
    if (pushed) phase_names[5]="push-copy-value";
    if (disabled)
        for (unsigned phase=0;phase<9;phase++)
            for (unsigned i=0;i<2;i++) cases[phase][i].min_lod=0;
    if (anisotropic) {
        float contrast=0;
        for (unsigned phase=0;phase<9;phase++) for (unsigned i=0;i<2;i++)
            if (cases[phase][i].base!=UINT32_MAX)
                contrast=fmaxf(contrast,fabsf(expected_pattern(cases[phase][i],3,0,i,i,0)-
                                              expected_pattern(cases[phase][i],3,0,i,i,1)));
        fprintf(stderr,"MSC_MIN_LOD_ORACLE anisotropic_vs_single_tap=%g\n",contrast);
        if (contrast<=.001f) return 2;
    }
    setvbuf(stdout, NULL, _IOLBF, 0);
    const unsigned width=12, height=2, bytes=width*height*16, phases=9;
    const char *portability=VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
    VkApplicationInfo app={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO, .apiVersion=VK_API_VERSION_1_3};
    VkInstanceCreateInfo ici={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo=&app,
        .flags=VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,
        .enabledExtensionCount=1, .ppEnabledExtensionNames=&portability};
    VkInstance instance; CHECK(vkCreateInstance(&ici,NULL,&instance));
    uint32_t count=1; VkPhysicalDevice p; CHECK(vkEnumeratePhysicalDevices(instance,&count,&p));
    VkPhysicalDeviceDriverProperties driver={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
    VkPhysicalDeviceDescriptorIndexingProperties indexing_properties={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DESCRIPTOR_INDEXING_PROPERTIES,.pNext=&driver};
    VkPhysicalDeviceProperties2 properties={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,.pNext=&indexing_properties};
    vkGetPhysicalDeviceProperties2(p,&properties);
    if (driver.driverID != VK_DRIVER_ID_MESA_KOSMICKRISP) return 2;
    VkPhysicalDeviceCustomBorderColorFeaturesEXT custom={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_CUSTOM_BORDER_COLOR_FEATURES_EXT};
    VkPhysicalDeviceVulkan12Features vulkan12={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,.pNext=&custom};
    VkPhysicalDeviceImageViewMinLodFeaturesEXT minlod={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_VIEW_MIN_LOD_FEATURES_EXT,
        .pNext=query_custom_minmax?&vulkan12:NULL};
    VkPhysicalDeviceDescriptorIndexingFeatures indexing={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DESCRIPTOR_INDEXING_FEATURES,.pNext=&minlod};
    VkPhysicalDeviceRobustness2FeaturesEXT robust={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ROBUSTNESS_2_FEATURES_EXT,
        .pNext=query_custom_minmax?(void*)&minlod:(void*)&indexing};
    VkPhysicalDeviceFeatures2 features={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,.pNext=&robust};
    vkGetPhysicalDeviceFeatures2(p,&features);
    if (!minlod.minLod || !robust.robustImageAccess2 || !robust.nullDescriptor) return 2;
    if (query_custom_minmax) {
        if (!custom.customBorderColors || !vulkan12.samplerFilterMinmax) return 2;
        VkFormatProperties format;
        vkGetPhysicalDeviceFormatProperties(p,VK_FORMAT_R32G32B32A32_SFLOAT,&format);
        if (!(format.optimalTilingFeatures & VK_FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_MINMAX_BIT)) return 2;
        custom=(VkPhysicalDeviceCustomBorderColorFeaturesEXT){.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_CUSTOM_BORDER_COLOR_FEATURES_EXT,
            .customBorderColors=VK_TRUE};
        vulkan12=(VkPhysicalDeviceVulkan12Features){.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,
            .pNext=&custom,.samplerFilterMinmax=VK_TRUE};
    }
    minlod.minLod=!disabled;
    robust=(VkPhysicalDeviceRobustness2FeaturesEXT){.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ROBUSTNESS_2_FEATURES_EXT,
        .pNext=query_custom_minmax?(void*)&minlod:(void*)&indexing,.robustImageAccess2=VK_TRUE,.nullDescriptor=VK_TRUE};
    if (nonuniform && !indexing.shaderSampledImageArrayNonUniformIndexing) return 2;
    indexing=(VkPhysicalDeviceDescriptorIndexingFeatures){.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DESCRIPTOR_INDEXING_FEATURES,
        .pNext=&minlod,.shaderSampledImageArrayNonUniformIndexing=nonuniform};
    if (anisotropic && !features.features.samplerAnisotropy) return 2;
    features.features=(VkPhysicalDeviceFeatures){.samplerAnisotropy=anisotropic};
    uint32_t family_count=0; vkGetPhysicalDeviceQueueFamilyProperties(p,&family_count,NULL);
    VkQueueFamilyProperties *families=calloc(family_count,sizeof(*families));
    vkGetPhysicalDeviceQueueFamilyProperties(p,&family_count,families);
    uint32_t family=0;
    while (family<family_count && !(families[family].queueFlags&VK_QUEUE_GRAPHICS_BIT)) family++;
    free(families); if (family==family_count) return 2;
    const char *extensions[4]={VK_EXT_IMAGE_VIEW_MIN_LOD_EXTENSION_NAME,VK_EXT_ROBUSTNESS_2_EXTENSION_NAME};
    unsigned extension_count=2;
    if (pushed) extensions[extension_count++]=VK_KHR_PUSH_DESCRIPTOR_EXTENSION_NAME;
    if (query_custom_minmax) extensions[extension_count++]=VK_EXT_CUSTOM_BORDER_COLOR_EXTENSION_NAME;
    float priority=1;
    VkDeviceQueueCreateInfo qi={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex=family,.queueCount=1,.pQueuePriorities=&priority};
    VkDeviceCreateInfo di={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,.pNext=&features,
        .queueCreateInfoCount=1,.pQueueCreateInfos=&qi,.enabledExtensionCount=extension_count,.ppEnabledExtensionNames=extensions};
    VkDevice d; CHECK(vkCreateDevice(p,&di,NULL,&d));
    if (query_custom_minmax) {
        fprintf(stderr,"MSC_MIN_LOD_QUERY_FEATURES minLod=%u robustImageAccess2=1 nullDescriptor=1 customBorderColors=1 samplerFilterMinmax=1 all_other_features=0\n",!disabled);
        fprintf(stderr,"MSC_MIN_LOD_QUERY_ORACLE lambda_base=column-4-baseMip preferred_or_integer_view_minimum=1 nearest_half_ties=0\n");
        for (unsigned i=0;i<2;i++)
            fprintf(stderr,"MSC_MIN_LOD_QUERY_SAMPLER index=%u reduction=%s mip=%s bias=%g min=%g max=%g\n",
                i,i?"max":"min",query_nearest(i)?"nearest":"linear",query_sampler_bias[i],sampler_minimum[i],sampler_maximum[i]);
    } else
        fprintf(stderr,"MSC_MIN_LOD_FEATURES minLod=%u robustImageAccess2=1 nullDescriptor=1 samplerAnisotropy=%u shaderSampledImageArrayNonUniformIndexing=%u all_other_features=0\n",!disabled,anisotropic,nonuniform);
    fprintf(stderr,"MSC_MIN_LOD_SAMPLERS separate=%u filter_pattern=%u swap_filter=%u anisotropy=%u\n",separate,filter_pattern,swap_filter,anisotropic);
    fprintf(stderr,"MSC_MIN_LOD_PROPERTIES quadDivergentImplicitLod=%u maxSamplerLodBias=%g\n",
        indexing_properties.quadDivergentImplicitLod,properties.properties.limits.maxSamplerLodBias);
    fprintf(stderr,"MSC_MIN_LOD_BINDING mode=%s\n",pushed?"push":"set");
    PFN_vkCmdPushDescriptorSetKHR push_descriptor=(PFN_vkCmdPushDescriptorSetKHR)vkGetDeviceProcAddr(d,"vkCmdPushDescriptorSetKHR");
    if (pushed && !push_descriptor) return 2;
    VkQueue q; vkGetDeviceQueue(d,family,0,&q);
    VkImage input,output; VkDeviceMemory input_memory,output_memory;
    make_image(p,d,8,8,4,VK_IMAGE_USAGE_TRANSFER_DST_BIT|VK_IMAGE_USAGE_SAMPLED_BIT,&input,&input_memory);
    make_image(p,d,width,height,1,VK_IMAGE_USAGE_TRANSFER_SRC_BIT|VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,&output,&output_memory);
    VkImageViewCreateInfo vi={.sType=VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,.image=output,
        .viewType=VK_IMAGE_VIEW_TYPE_2D,.format=VK_FORMAT_R32G32B32A32_SFLOAT,
        .subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1}};
    VkImageView output_view,views[9][2]={{0}}; CHECK(vkCreateImageView(d,&vi,NULL,&output_view));
    VkSamplerCreateInfo sci={.sType=VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,.magFilter=VK_FILTER_NEAREST,
        .minFilter=VK_FILTER_NEAREST,.mipmapMode=VK_SAMPLER_MIPMAP_MODE_LINEAR,
        .addressModeU=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,.addressModeV=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
        .addressModeW=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,.minLod=0,.maxLod=3};
    if (filter_pattern) {
        sci.minFilter=swap_filter?VK_FILTER_NEAREST:VK_FILTER_LINEAR;
        sci.magFilter=swap_filter?VK_FILTER_LINEAR:VK_FILTER_NEAREST;
        if (anisotropic) sci.minFilter=sci.magFilter=VK_FILTER_LINEAR;
    }
    sci.mipLodBias=bias_boundary?15:0;
    sci.anisotropyEnable=anisotropic; sci.maxAnisotropy=4;
    if (sampler_churn) {
        for (unsigned round=0;round<128;round++) {
            VkSampler temporary[64];
            for (unsigned i=0;i<32;i++) {
                VkSamplerCreateInfo churn=sci;
                churn.anisotropyEnable=VK_FALSE;
                churn.mipLodBias=0;
                churn.minLod=((round*32+i)%1024)/1024.f;
                churn.maxLod=churn.minLod+.25f;
                churn.minFilter=(i&1)?VK_FILTER_LINEAR:VK_FILTER_NEAREST;
                churn.magFilter=(i&2)?VK_FILTER_LINEAR:VK_FILTER_NEAREST;
                churn.addressModeU=(i&4)?VK_SAMPLER_ADDRESS_MODE_REPEAT:VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE;
                CHECK(vkCreateSampler(d,&churn,NULL,&temporary[i]));
                CHECK(vkCreateSampler(d,&churn,NULL,&temporary[i+32]));
            }
            for (unsigned i=0;i<32;i++) vkDestroySampler(d,temporary[i],NULL);
            for (unsigned i=64;i>32;i--) vkDestroySampler(d,temporary[i-1],NULL);
        }
    }
    VkSamplerCustomBorderColorCreateInfoEXT custom_color={.sType=VK_STRUCTURE_TYPE_SAMPLER_CUSTOM_BORDER_COLOR_CREATE_INFO_EXT,
        .customBorderColor={.float32={.5f,-3.f,16777216.f,-.75f}},.format=VK_FORMAT_R32G32B32A32_SFLOAT};
    VkSamplerReductionModeCreateInfo reduction={.sType=VK_STRUCTURE_TYPE_SAMPLER_REDUCTION_MODE_CREATE_INFO,
        .pNext=&custom_color};
    if (query_custom_minmax) {
        sci.pNext=&reduction;
        sci.minFilter=sci.magFilter=VK_FILTER_LINEAR;
        sci.addressModeU=sci.addressModeV=sci.addressModeW=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_BORDER;
        sci.borderColor=VK_BORDER_COLOR_FLOAT_CUSTOM_EXT;
    }
    VkSampler samplers[2];
    for (unsigned i=0;i<2;i++) {
        sci.minLod=sampler_minimum[i]; sci.maxLod=sampler_maximum[i];
        if (query_custom_minmax) {
            reduction.reductionMode=i?VK_SAMPLER_REDUCTION_MODE_MAX:VK_SAMPLER_REDUCTION_MODE_MIN;
            sci.mipmapMode=query_nearest(i)?VK_SAMPLER_MIPMAP_MODE_NEAREST:VK_SAMPLER_MIPMAP_MODE_LINEAR;
            sci.mipLodBias=query_sampler_bias[i];
        }
        CHECK(vkCreateSampler(d,&sci,NULL,&samplers[i]));
        if (sampler_churn) {
            VkSampler duplicate; CHECK(vkCreateSampler(d,&sci,NULL,&duplicate));
            vkDestroySampler(d,samplers[i],NULL); samplers[i]=duplicate;
        }
    }
    if (sampler_churn) fprintf(stderr,"MSC_MIN_LOD_SAMPLER_CHURN transient_allocations=8192 duplicate_acquires=4098 final_live_duplicates=2\n");
    VkAttachmentDescription attachment={.format=VK_FORMAT_R32G32B32A32_SFLOAT,.samples=VK_SAMPLE_COUNT_1_BIT,
        .loadOp=VK_ATTACHMENT_LOAD_OP_DONT_CARE,.storeOp=VK_ATTACHMENT_STORE_OP_STORE,
        .initialLayout=VK_IMAGE_LAYOUT_UNDEFINED,.finalLayout=VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL};
    VkAttachmentReference reference={0,VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};
    VkSubpassDescription subpass={.pipelineBindPoint=VK_PIPELINE_BIND_POINT_GRAPHICS,
        .colorAttachmentCount=1,.pColorAttachments=&reference};
    VkSubpassDependency dependency={.srcSubpass=0,.dstSubpass=VK_SUBPASS_EXTERNAL,
        .srcStageMask=VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,.dstStageMask=VK_PIPELINE_STAGE_TRANSFER_BIT,
        .srcAccessMask=VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,.dstAccessMask=VK_ACCESS_TRANSFER_READ_BIT};
    VkRenderPassCreateInfo rpi={.sType=VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,.attachmentCount=1,
        .pAttachments=&attachment,.subpassCount=1,.pSubpasses=&subpass,.dependencyCount=1,.pDependencies=&dependency};
    VkRenderPass rp; CHECK(vkCreateRenderPass(d,&rpi,NULL,&rp));
    VkFramebufferCreateInfo fbi={.sType=VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,.renderPass=rp,
        .attachmentCount=1,.pAttachments=&output_view,.width=width,.height=height,.layers=1};
    VkFramebuffer fb; CHECK(vkCreateFramebuffer(d,&fbi,NULL,&fb));
    VkDescriptorType image_type=separate?VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE:VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER;
    VkDescriptorSetLayoutBinding bindings[2]={{0,image_type,2,VK_SHADER_STAGE_FRAGMENT_BIT,NULL},
        {1,VK_DESCRIPTOR_TYPE_SAMPLER,2,VK_SHADER_STAGE_FRAGMENT_BIT,NULL}};
    VkDescriptorSetLayoutCreateInfo sli={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,.bindingCount=separate?2:1,.pBindings=bindings};
    sli.flags=pushed?VK_DESCRIPTOR_SET_LAYOUT_CREATE_PUSH_DESCRIPTOR_BIT_KHR:0;
    VkDescriptorSetLayout sl; CHECK(vkCreateDescriptorSetLayout(d,&sli,NULL,&sl));
    VkDescriptorPoolSize sizes[2]={{image_type,2},{VK_DESCRIPTOR_TYPE_SAMPLER,2}};
    VkDescriptorPoolCreateInfo dpi={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,.maxSets=1,.poolSizeCount=separate?2:1,.pPoolSizes=sizes};
    VkDescriptorPool pool=VK_NULL_HANDLE;
    if (!pushed) CHECK(vkCreateDescriptorPool(d,&dpi,NULL,&pool));
    VkDescriptorSetAllocateInfo sai={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,.descriptorPool=pool,.descriptorSetCount=1,.pSetLayouts=&sl};
    VkDescriptorSet set=VK_NULL_HANDLE;
    if (!pushed) CHECK(vkAllocateDescriptorSets(d,&sai,&set));
    VkPipelineLayoutCreateInfo pli={.sType=VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,.setLayoutCount=1,.pSetLayouts=&sl};
    VkPipelineLayout layout; CHECK(vkCreatePipelineLayout(d,&pli,NULL,&layout));
    VkShaderModule vs=load_shader(d,argv[1]),fs=load_shader(d,argv[2]); if (!vs || !fs) return 2;
    VkPipelineShaderStageCreateInfo stages[2]={
        {.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,.stage=VK_SHADER_STAGE_VERTEX_BIT,.module=vs,.pName="main"},
        {.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,.stage=VK_SHADER_STAGE_FRAGMENT_BIT,.module=fs,.pName="main"}};
    VkPipelineVertexInputStateCreateInfo vertex={.sType=VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};
    VkPipelineInputAssemblyStateCreateInfo ia={.sType=VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,.topology=VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST};
    VkViewport viewport={0,0,width,height,0,1}; VkRect2D rect={{0,0},{width,height}};
    VkPipelineViewportStateCreateInfo vp={.sType=VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,.viewportCount=1,.pViewports=&viewport,.scissorCount=1,.pScissors=&rect};
    VkPipelineRasterizationStateCreateInfo rs={.sType=VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,.polygonMode=VK_POLYGON_MODE_FILL,.lineWidth=1};
    VkPipelineMultisampleStateCreateInfo ms={.sType=VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,.rasterizationSamples=VK_SAMPLE_COUNT_1_BIT};
    VkPipelineColorBlendAttachmentState blend={.colorWriteMask=15};
    VkPipelineColorBlendStateCreateInfo bs={.sType=VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,.attachmentCount=1,.pAttachments=&blend};
    VkGraphicsPipelineCreateInfo pci={.sType=VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,.stageCount=2,.pStages=stages,
        .pVertexInputState=&vertex,.pInputAssemblyState=&ia,.pViewportState=&vp,.pRasterizationState=&rs,
        .pMultisampleState=&ms,.pColorBlendState=&bs,.layout=layout,.renderPass=rp};
    VkPipeline pipeline; CHECK(vkCreateGraphicsPipelines(d,VK_NULL_HANDLE,1,&pci,NULL,&pipeline));
    VkBufferCreateInfo bci={.sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,.size=bytes+64,.usage=VK_BUFFER_USAGE_TRANSFER_DST_BIT};
    VkBuffer buffer; CHECK(vkCreateBuffer(d,&bci,NULL,&buffer));
    VkMemoryRequirements req; vkGetBufferMemoryRequirements(d,buffer,&req);
    uint32_t type=memory_type(p,req.memoryTypeBits,VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT|VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
    if (type==UINT32_MAX) return 2;
    VkMemoryAllocateInfo ai={.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,.allocationSize=req.size,.memoryTypeIndex=type};
    VkDeviceMemory bm; CHECK(vkAllocateMemory(d,&ai,NULL,&bm)); CHECK(vkBindBufferMemory(d,buffer,bm,0));
    float *pixels; CHECK(vkMapMemory(d,bm,0,VK_WHOLE_SIZE,0,(void**)&pixels));
    VkBuffer upload=VK_NULL_HANDLE; VkDeviceMemory upload_memory=VK_NULL_HANDLE;
    VkBufferImageCopy regions[4]={{0}};
    if (filter_pattern) {
        bci.size=85*16; bci.usage=VK_BUFFER_USAGE_TRANSFER_SRC_BIT;
        CHECK(vkCreateBuffer(d,&bci,NULL,&upload));
        vkGetBufferMemoryRequirements(d,upload,&req);
        ai.allocationSize=req.size; ai.memoryTypeIndex=memory_type(p,req.memoryTypeBits,VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT|VK_MEMORY_PROPERTY_HOST_COHERENT_BIT);
        if (ai.memoryTypeIndex==UINT32_MAX) return 2;
        CHECK(vkAllocateMemory(d,&ai,NULL,&upload_memory));
        CHECK(vkBindBufferMemory(d,upload,upload_memory,0));
        float *texels; CHECK(vkMapMemory(d,upload_memory,0,VK_WHOLE_SIZE,0,(void**)&texels));
        unsigned offset=0;
        for (unsigned level=0;level<4;level++) {
            unsigned dim=8>>level;
            regions[level]=(VkBufferImageCopy){.bufferOffset=offset*16,
                .imageSubresource={VK_IMAGE_ASPECT_COLOR_BIT,level,0,1},.imageExtent={dim,dim,1}};
            for (unsigned y=0;y<dim;y++) for (unsigned x=0;x<dim;x++) for (unsigned c=0;c<4;c++)
                texels[(offset+y*dim+x)*4+c]=pattern_texel(level,x,y,c);
            offset+=dim*dim;
        }
        vkUnmapMemory(d,upload_memory);
    }
    VkCommandPoolCreateInfo cpi={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,.flags=VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,.queueFamilyIndex=family};
    VkCommandPool commands; CHECK(vkCreateCommandPool(d,&cpi,NULL,&commands));
    VkCommandBufferAllocateInfo cai={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,.commandPool=commands,.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,.commandBufferCount=1};
    VkCommandBuffer cmd; CHECK(vkAllocateCommandBuffers(d,&cai,&cmd));
    unsigned total=0,query_total=0;
    VkDescriptorImageInfo images[2];
    VkDescriptorImageInfo sampler_images[2]={{.sampler=samplers[0]},{.sampler=samplers[1]}};
    for (unsigned phase=0;phase<phases;phase++) {
        if (phase==5) {
            VkCopyDescriptorSet copy={.sType=VK_STRUCTURE_TYPE_COPY_DESCRIPTOR_SET,.srcSet=set,.srcArrayElement=1,
                .dstSet=set,.dstArrayElement=0,.descriptorCount=1};
            if (pushed) images[0]=images[1];
            else vkUpdateDescriptorSets(d,0,NULL,1,&copy);
        } else {
            for (unsigned i=0;i<2;i++) {
                VkImageViewMinLodCreateInfoEXT clamp={.sType=VK_STRUCTURE_TYPE_IMAGE_VIEW_MIN_LOD_CREATE_INFO_EXT,.minLod=cases[phase][i].min_lod};
                vi.image=input; vi.pNext=&clamp; vi.subresourceRange.baseMipLevel=cases[phase][i].base;
                vi.subresourceRange.levelCount=4-cases[phase][i].base;
                if (cases[phase][i].base != UINT32_MAX)
                    CHECK(vkCreateImageView(d,&vi,NULL,&views[phase][i]));
                images[i]=(VkDescriptorImageInfo){samplers[i],views[phase][i],VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
            }
            VkWriteDescriptorSet writes[2]={
                {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=set,.descriptorCount=2,.descriptorType=image_type,.pImageInfo=images},
                {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=set,.dstBinding=1,.descriptorCount=2,.descriptorType=VK_DESCRIPTOR_TYPE_SAMPLER,.pImageInfo=sampler_images}};
            if (!pushed) vkUpdateDescriptorSets(d,separate?2:1,writes,0,NULL);
        }
        memset(pixels,0xa5,bytes+64);
        CHECK(vkResetCommandBuffer(cmd,0));
        VkCommandBufferBeginInfo begin={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO}; CHECK(vkBeginCommandBuffer(cmd,&begin));
        if (!phase) {
            VkImageMemoryBarrier transition={.sType=VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
                .dstAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT,.oldLayout=VK_IMAGE_LAYOUT_UNDEFINED,
                .newLayout=VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,.srcQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED,
                .dstQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED,.image=input,.subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,4,0,1}};
            vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,VK_PIPELINE_STAGE_TRANSFER_BIT,0,0,NULL,0,NULL,1,&transition);
            if (filter_pattern) vkCmdCopyBufferToImage(cmd,upload,input,VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,4,regions);
            else for (unsigned level=0;level<4;level++) {
                VkClearColorValue color={.float32={(level+1)*.125f,(level+2)*.125f,(level+3)*.125f,(level+4)*.125f}};
                VkImageSubresourceRange range={VK_IMAGE_ASPECT_COLOR_BIT,level,1,0,1};
                vkCmdClearColorImage(cmd,input,VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,&color,1,&range);
            }
            transition.srcAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT; transition.dstAccessMask=VK_ACCESS_SHADER_READ_BIT;
            transition.oldLayout=VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL; transition.newLayout=VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL;
            vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT,0,0,NULL,0,NULL,1,&transition);
        }
        VkRenderPassBeginInfo rbi={.sType=VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,.renderPass=rp,.framebuffer=fb,.renderArea=rect};
        vkCmdBeginRenderPass(cmd,&rbi,VK_SUBPASS_CONTENTS_INLINE);
        vkCmdBindPipeline(cmd,VK_PIPELINE_BIND_POINT_GRAPHICS,pipeline);
        if (pushed) {
            VkWriteDescriptorSet writes[2]={
                {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.descriptorCount=2,.descriptorType=image_type,.pImageInfo=images},
                {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstBinding=1,.descriptorCount=2,.descriptorType=VK_DESCRIPTOR_TYPE_SAMPLER,.pImageInfo=sampler_images}};
            push_descriptor(cmd,VK_PIPELINE_BIND_POINT_GRAPHICS,layout,0,separate?2:1,writes);
        } else vkCmdBindDescriptorSets(cmd,VK_PIPELINE_BIND_POINT_GRAPHICS,layout,0,1,&set,0,NULL);
        vkCmdDraw(cmd,3,1,0,0); vkCmdEndRenderPass(cmd);
        VkBufferImageCopy image_copy={.imageSubresource={VK_IMAGE_ASPECT_COLOR_BIT,0,0,1},.imageExtent={width,height,1}};
        vkCmdCopyImageToBuffer(cmd,output,VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,buffer,1,&image_copy);
        VkMemoryBarrier host={.sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,.srcAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT,.dstAccessMask=VK_ACCESS_HOST_READ_BIT};
        vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_PIPELINE_STAGE_HOST_BIT,0,1,&host,0,NULL,0,NULL);
        CHECK(vkEndCommandBuffer(cmd));
        VkSubmitInfo submit={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,.commandBufferCount=1,.pCommandBuffers=&cmd};
        VkFenceCreateInfo fi={.sType=VK_STRUCTURE_TYPE_FENCE_CREATE_INFO}; VkFence fence; CHECK(vkCreateFence(d,&fi,NULL,&fence));
        CHECK(vkQueueSubmit(q,1,&submit,fence)); CHECK(vkWaitForFences(d,1,&fence,VK_TRUE,UINT64_C(10000000000)));
        vkDestroyFence(d,fence,NULL);
        unsigned errors=0,query_errors=0,guard_errors=0,allowed_alternatives=0;
        for (unsigned image=0;image<2;image++) for (unsigned op=0;op<width;op++) for (unsigned c=0;c<4;c++) {
            unsigned selected=image^((nonuniform && (nonuniform_queries || (op!=6 && op!=7)))?(op&1):0);
            /* Combined descriptor copy changes the sampler too; separate-image
             * copies leave the independent sampler binding untouched. */
            unsigned sampler=(query_custom_minmax && phase==5 && !separate)?1:selected;
            float got=pixels[(image*width+op)*4+c];
            float want=query_custom_minmax?expected_query(cases[phase][selected],op,c,sampler,false):
                expected(cases[phase][selected],op,c,selected,image);
            bool mismatch=!isfinite(got) || fabsf(got-want)>.001f;
            if (query_custom_minmax && mismatch && isfinite(got) &&
                fabsf(got-expected_query(cases[phase][selected],op,c,sampler,true))<=.001f) {
                mismatch=false; allowed_alternatives++;
            }
            if (mismatch) {
                if (errors<8) fprintf(stderr,"%s image=%u op=%u component=%u got=%g expected=%g\n",phase_names[phase],image,op,c,got,want);
                errors++; query_errors+=query_custom_minmax || op==6 || op==7;
            }
        }
        for (unsigned i=bytes/4;i<(bytes+64)/4;i++) guard_errors+=((uint32_t*)pixels)[i]!=0xa5a5a5a5u;
        printf("{\"phase\":\"%s\",\"mismatches\":%u,\"query_mismatches\":%u,\"guard_mismatches\":%u",phase_names[phase],errors,query_errors,guard_errors);
        if (query_custom_minmax) printf(",\"query_custom_minmax\":true,\"allowed_view_minimum_alternatives\":%u",allowed_alternatives);
        printf(",\"values\":[");
        for (unsigned i=0;i<bytes/4;i++) printf("%s%.9g",i?",":"",pixels[i]);
        puts("]}"); total+=errors+guard_errors; query_total+=query_errors;
    }
    printf("{\"summary\":true,\"phases\":9,\"checked_components\":864,\"guard_words\":144,\"mismatches\":%u,\"query_mismatches\":%u,\"pipelines\":1}\n",total,query_total);
    vkDestroyBuffer(d,upload,NULL); vkFreeMemory(d,upload_memory,NULL);
    vkDestroyCommandPool(d,commands,NULL); vkUnmapMemory(d,bm); vkDestroyBuffer(d,buffer,NULL); vkFreeMemory(d,bm,NULL);
    vkDestroyPipeline(d,pipeline,NULL); vkDestroyShaderModule(d,vs,NULL); vkDestroyShaderModule(d,fs,NULL);
    vkDestroyPipelineLayout(d,layout,NULL); vkDestroyDescriptorPool(d,pool,NULL); vkDestroyDescriptorSetLayout(d,sl,NULL);
    vkDestroyFramebuffer(d,fb,NULL); vkDestroyRenderPass(d,rp,NULL); vkDestroySampler(d,samplers[0],NULL); vkDestroySampler(d,samplers[1],NULL);
    for (unsigned phase=0;phase<phases;phase++) for (unsigned i=0;i<2;i++) if (views[phase][i]) vkDestroyImageView(d,views[phase][i],NULL);
    vkDestroyImageView(d,output_view,NULL); vkDestroyImage(d,input,NULL); vkFreeMemory(d,input_memory,NULL);
    vkDestroyImage(d,output,NULL); vkFreeMemory(d,output_memory,NULL); vkDestroyDevice(d,NULL); vkDestroyInstance(instance,NULL);
    return total ? 1 : 0;
}
