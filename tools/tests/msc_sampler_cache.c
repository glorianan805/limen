#define main texel_fixture_main
#include "msc_texel_buffers.c"
#undef main

static int submit(VkDevice d,VkQueue q,VkCommandBuffer cmd) {
    CHECK(vkEndCommandBuffer(cmd));
    VkSubmitInfo si={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,.commandBufferCount=1,.pCommandBuffers=&cmd};
    VkFenceCreateInfo fi={.sType=VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
    VkFence fence;CHECK(vkCreateFence(d,&fi,0,&fence));
    CHECK(vkQueueSubmit(q,1,&si,fence));
    CHECK(vkWaitForFences(d,1,&fence,VK_TRUE,5000000000ull));
    vkDestroyFence(d,fence,0);return 0;
}

static unsigned check_output(const char *name,const uint32_t *out,const float *value) {
    unsigned errors=0;uint32_t expected[4];memcpy(expected,value,16);
    for(unsigned j=0;j<4;j++) if(out[j]!=expected[j]) {
        printf("word%u got=%08x expected=%08x\n",j,out[j],expected[j]);errors++;
    }
    for(unsigned j=4;j<64;j++) if(out[j]!=0xcccc0000u+j) errors++;
    printf("arm=%s output=%s guard_checked=60\n",name,errors?"FAIL":"PASS");
    return errors;
}

int main(int argc,char **argv) {
    if(argc!=3 || (strcmp(argv[2],"positive") && strcmp(argv[2],"strict") && strcmp(argv[2],"batch"))) return 2;
    int strict=!strcmp(argv[2],"strict"),batch=!strcmp(argv[2],"batch");
    fprintf(stderr,"command_sequence=%s\n",batch?"same-command-buffer":"reset-between-arms");
    VkApplicationInfo app={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,.apiVersion=VK_API_VERSION_1_3};
    const char *portability=VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
    VkInstanceCreateInfo ici={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,.pApplicationInfo=&app,
        .flags=VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,.enabledExtensionCount=1,.ppEnabledExtensionNames=&portability};
    VkInstance instance;CHECK(vkCreateInstance(&ici,0,&instance));
    uint32_t count=1;VkPhysicalDevice p;CHECK(vkEnumeratePhysicalDevices(instance,&count,&p));
    if(count!=1) return 2;
    VkPhysicalDeviceDriverProperties driver={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
    VkPhysicalDeviceProperties2 props={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,.pNext=&driver};
    vkGetPhysicalDeviceProperties2(p,&props);
    fprintf(stderr,"driverID=%u driverName=%s\n",driver.driverID,driver.driverName);
    if(driver.driverID!=VK_DRIVER_ID_MESA_KOSMICKRISP) return 2;
    VkPhysicalDeviceCustomBorderColorFeaturesEXT border={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_CUSTOM_BORDER_COLOR_FEATURES_EXT};
    VkPhysicalDeviceFeatures2 features={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,.pNext=&border};
    vkGetPhysicalDeviceFeatures2(p,&features);
    if(!border.customBorderColors) return 2;
    features.features=(VkPhysicalDeviceFeatures){0};
    border=(VkPhysicalDeviceCustomBorderColorFeaturesEXT){.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_CUSTOM_BORDER_COLOR_FEATURES_EXT,
        .customBorderColors=VK_TRUE};
    fprintf(stderr,"feature_profile=explicit; customBorderColors=1; all_core_and_other_extension_features=0; sparseBinding=0 minLod=0 samplerFilterMinmax=0\n");
    uint32_t families=0;vkGetPhysicalDeviceQueueFamilyProperties(p,&families,0);
    VkQueueFamilyProperties *fp=calloc(families,sizeof(*fp));
    if(!fp) return 2;vkGetPhysicalDeviceQueueFamilyProperties(p,&families,fp);
    uint32_t family=0;for(;family<families;family++) if(fp[family].queueFlags&VK_QUEUE_COMPUTE_BIT) break;
    free(fp);if(family==families) return 2;
    float priority=1;
    VkDeviceQueueCreateInfo qi={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex=family,.queueCount=1,.pQueuePriorities=&priority};
    const char *extension=VK_EXT_CUSTOM_BORDER_COLOR_EXTENSION_NAME;
    VkDeviceCreateInfo di={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,.pNext=&features,
        .queueCreateInfoCount=1,.pQueueCreateInfos=&qi,.enabledExtensionCount=1,.ppEnabledExtensionNames=&extension};
    VkDevice d;CHECK(vkCreateDevice(p,&di,0,&d));VkQueue q;vkGetDeviceQueue(d,family,0,&q);
    VkBuffer input,output;VkDeviceMemory im,om;
    if(buffer(p,d,16,VK_BUFFER_USAGE_TRANSFER_SRC_BIT,&input,&im) ||
       buffer(p,d,1024,VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,&output,&om)) return 2;
    float *in;uint32_t *out;
    CHECK(vkMapMemory(d,im,0,VK_WHOLE_SIZE,0,(void**)&in));
    CHECK(vkMapMemory(d,om,0,VK_WHOLE_SIZE,0,(void**)&out));
    const float texel[4]={0.25f,0.5f,0.75f,1.0f};memcpy(in,texel,16);
    VkImageCreateInfo ii={.sType=VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,.imageType=VK_IMAGE_TYPE_2D,
        .format=VK_FORMAT_R32G32B32A32_SFLOAT,.extent={1,1,1},.mipLevels=1,.arrayLayers=1,
        .samples=VK_SAMPLE_COUNT_1_BIT,.tiling=VK_IMAGE_TILING_OPTIMAL,
        .usage=VK_IMAGE_USAGE_TRANSFER_DST_BIT|VK_IMAGE_USAGE_SAMPLED_BIT};
    VkImage image;CHECK(vkCreateImage(d,&ii,0,&image));
    VkMemoryRequirements req;vkGetImageMemoryRequirements(d,image,&req);
    VkPhysicalDeviceMemoryProperties mp;vkGetPhysicalDeviceMemoryProperties(p,&mp);
    uint32_t mi=0;for(;mi<mp.memoryTypeCount;mi++) if(req.memoryTypeBits&(1u<<mi)) break;
    if(mi==mp.memoryTypeCount) return 2;
    VkMemoryAllocateInfo ai={.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,.allocationSize=req.size,.memoryTypeIndex=mi};
    VkDeviceMemory image_memory;CHECK(vkAllocateMemory(d,&ai,0,&image_memory));CHECK(vkBindImageMemory(d,image,image_memory,0));
    VkImageViewCreateInfo vi={.sType=VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,.image=image,
        .viewType=VK_IMAGE_VIEW_TYPE_2D,.format=ii.format,.subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1}};
    VkImageView view;CHECK(vkCreateImageView(d,&vi,0,&view));
    VkSamplerCreateInfo sci={.sType=VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO,
        .magFilter=VK_FILTER_NEAREST,.minFilter=VK_FILTER_NEAREST,.mipmapMode=VK_SAMPLER_MIPMAP_MODE_NEAREST,
        .addressModeU=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,.addressModeV=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,
        .addressModeW=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_EDGE,.maxLod=0};
    VkSampler native,custom;CHECK(vkCreateSampler(d,&sci,0,&native));
    const float custom_color[4]={1.0f,0.25f,0.5f,0.75f};
    VkSamplerCustomBorderColorCreateInfoEXT cb={.sType=VK_STRUCTURE_TYPE_SAMPLER_CUSTOM_BORDER_COLOR_CREATE_INFO_EXT,.format=ii.format};
    memcpy(cb.customBorderColor.float32,custom_color,16);
    sci.pNext=&cb;sci.addressModeU=sci.addressModeV=sci.addressModeW=VK_SAMPLER_ADDRESS_MODE_CLAMP_TO_BORDER;
    sci.borderColor=VK_BORDER_COLOR_FLOAT_CUSTOM_EXT;CHECK(vkCreateSampler(d,&sci,0,&custom));
    VkSampler immutable[2][2]={{native,native},{native,custom}};
    VkDescriptorSetLayout layouts[3];VkPipelineLayout pl[3];
    for(unsigned i=0;i<3;i++) {
        VkDescriptorSetLayoutBinding bindings[2]={
            {0,VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,2,VK_SHADER_STAGE_COMPUTE_BIT,i==1?0:immutable[i==2]},
            {1,VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,1,VK_SHADER_STAGE_COMPUTE_BIT,0}};
        VkDescriptorSetLayoutCreateInfo li={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,.bindingCount=2,.pBindings=bindings};
        CHECK(vkCreateDescriptorSetLayout(d,&li,0,&layouts[i]));
        VkPipelineLayoutCreateInfo pi={.sType=VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,.setLayoutCount=1,.pSetLayouts=&layouts[i]};
        CHECK(vkCreatePipelineLayout(d,&pi,0,&pl[i]));
    }
    VkDescriptorPoolSize sizes[2]={{VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,8},{VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,4}};
    VkDescriptorPoolCreateInfo dpi={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,.maxSets=4,.poolSizeCount=2,.pPoolSizes=sizes};
    VkDescriptorPool pool;CHECK(vkCreateDescriptorPool(d,&dpi,0,&pool));
    VkDescriptorSetLayout allocated_layouts[4]={layouts[0],layouts[1],layouts[2],layouts[0]};
    VkDescriptorSetAllocateInfo dsai={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,.descriptorPool=pool,.descriptorSetCount=4,.pSetLayouts=allocated_layouts};
    VkDescriptorSet sets[4];CHECK(vkAllocateDescriptorSets(d,&dsai,sets));
    for(unsigned i=0;i<4;i++) {
        VkDescriptorImageInfo images[2]={{native,view,VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL},
            {i==1 || i==2?custom:native,view,VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL}};
        VkDescriptorBufferInfo oi={output,i*256,256};
        VkWriteDescriptorSet writes[2]={
            {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=sets[i],.dstBinding=0,.descriptorCount=2,
             .descriptorType=VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,.pImageInfo=images},
            {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=sets[i],.dstBinding=1,.descriptorCount=1,
             .descriptorType=VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,.pBufferInfo=&oi}};
        vkUpdateDescriptorSets(d,2,writes,0,0);
    }
    FILE *f=fopen(argv[1],"rb");if(!f) return 2;fseek(f,0,SEEK_END);long n=ftell(f);rewind(f);
    if(n<=0 || n%4) return 2;uint32_t *code=malloc((size_t)n);
    if(!code || fread(code,1,(size_t)n,f)!=(size_t)n) return 2;fclose(f);
    VkShaderModuleCreateInfo smci={.sType=VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,.codeSize=(size_t)n,.pCode=code};
    VkShaderModule shader;CHECK(vkCreateShaderModule(d,&smci,0,&shader));free(code);
    VkPipelineCacheCreateInfo pci={.sType=VK_STRUCTURE_TYPE_PIPELINE_CACHE_CREATE_INFO};
    VkPipelineCache cache;CHECK(vkCreatePipelineCache(d,&pci,0,&cache));
    VkCommandPoolCreateInfo cpi={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,.queueFamilyIndex=family,.flags=VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT};
    VkCommandPool commands;CHECK(vkCreateCommandPool(d,&cpi,0,&commands));
    VkCommandBufferAllocateInfo cai={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,.commandPool=commands,
        .level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,.commandBufferCount=1};
    VkCommandBuffer cmd;CHECK(vkAllocateCommandBuffers(d,&cai,&cmd));
    VkCommandBufferBeginInfo bi={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};CHECK(vkBeginCommandBuffer(cmd,&bi));
    VkImageMemoryBarrier ib={.sType=VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,.dstAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT,
        .oldLayout=VK_IMAGE_LAYOUT_UNDEFINED,.newLayout=VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
        .srcQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED,.dstQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED,
        .image=image,.subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1}};
    vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,VK_PIPELINE_STAGE_TRANSFER_BIT,0,0,0,0,0,1,&ib);
    VkBufferImageCopy copy={.imageSubresource={VK_IMAGE_ASPECT_COLOR_BIT,0,0,1},.imageExtent={1,1,1}};
    vkCmdCopyBufferToImage(cmd,input,image,VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,1,&copy);
    ib.srcAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT;ib.dstAccessMask=VK_ACCESS_SHADER_READ_BIT;
    ib.oldLayout=VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL;ib.newLayout=VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL;
    vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,0,0,0,0,0,1,&ib);
    if(submit(d,q,cmd)) return 2;
    const char *names[]={"native-immutable","mutable-custom-border","immutable-second-custom-border","native-immutable-reentry"};
    unsigned failures=0;
    VkPipeline pending[4]={0};
    if(batch) { CHECK(vkResetCommandBuffer(cmd,0));CHECK(vkBeginCommandBuffer(cmd,&bi)); }
    for(unsigned arm=0;arm<4;arm++) {
        unsigned i=arm==3?0:arm;
        VkComputePipelineCreateInfo ci={.sType=VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,.layout=pl[i],
            .stage={.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,.stage=VK_SHADER_STAGE_COMPUTE_BIT,.module=shader,.pName="main"}};
        VkPipeline pipeline=VK_NULL_HANDLE;VkResult result=vkCreateComputePipelines(d,cache,1,&ci,0,&pipeline);
        printf("arm=%s create=%d\n",names[arm],result);
        if(strict && i) {
            int rejected=result==VK_ERROR_UNKNOWN && pipeline==VK_NULL_HANDLE;
            printf("arm=%s expected_rejection=%d\n",names[arm],rejected);failures+=!rejected;
            if(pipeline) vkDestroyPipeline(d,pipeline,0);
            continue;
        }
        if(result!=VK_SUCCESS || !pipeline) { failures++;continue; }
        uint32_t *arm_out=out+arm*64;
        for(unsigned j=0;j<64;j++) arm_out[j]=0xcccc0000u+j;
        if(!batch) { CHECK(vkResetCommandBuffer(cmd,0));CHECK(vkBeginCommandBuffer(cmd,&bi)); }
        vkCmdBindPipeline(cmd,VK_PIPELINE_BIND_POINT_COMPUTE,pipeline);
        vkCmdBindDescriptorSets(cmd,VK_PIPELINE_BIND_POINT_COMPUTE,pl[i],0,1,&sets[arm],0,0);vkCmdDispatch(cmd,1,1,1);
        VkMemoryBarrier host={.sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,.srcAccessMask=VK_ACCESS_SHADER_WRITE_BIT,.dstAccessMask=VK_ACCESS_HOST_READ_BIT};
        vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_PIPELINE_STAGE_HOST_BIT,0,1,&host,0,0,0,0);
        if(batch) {
            pending[arm]=pipeline;
        } else {
            if(submit(d,q,cmd)) return 2;
            failures+=check_output(names[arm],arm_out,i?custom_color:texel);
            vkDestroyPipeline(d,pipeline,0);
        }
    }
    if(batch) {
        if(submit(d,q,cmd)) return 2;
        for(unsigned arm=0;arm<4;arm++) if(pending[arm]) {
            failures+=check_output(names[arm],out+arm*64,arm==1 || arm==2?custom_color:texel);
            vkDestroyPipeline(d,pending[arm],0);
        }
    }
    vkDestroyCommandPool(d,commands,0);vkDestroyPipelineCache(d,cache,0);vkDestroyShaderModule(d,shader,0);
    vkDestroyDescriptorPool(d,pool,0);
    for(unsigned i=0;i<3;i++) {vkDestroyPipelineLayout(d,pl[i],0);vkDestroyDescriptorSetLayout(d,layouts[i],0);}
    vkDestroySampler(d,custom,0);vkDestroySampler(d,native,0);vkDestroyImageView(d,view,0);
    vkDestroyImage(d,image,0);vkFreeMemory(d,image_memory,0);
    vkUnmapMemory(d,im);vkUnmapMemory(d,om);vkDestroyBuffer(d,input,0);vkDestroyBuffer(d,output,0);
    vkFreeMemory(d,im,0);vkFreeMemory(d,om,0);vkDestroyDevice(d,0);vkDestroyInstance(instance,0);
    printf("failures=%u\n",failures);return failures?1:0;
}
