/* Packed RGB32 and native R32 reads with offset, range, size, OOB and memory guards. */
#include <vulkan/vulkan.h>
#ifdef LIMEN_USE_VOLK
#include "volk.h"
#endif
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#define CHECK(x) do { VkResult r=(x); if(r) { fprintf(stderr,"%s: %d\n",#x,r); return 2; } } while(0)
static int buffer(VkPhysicalDevice p,VkDevice d,VkDeviceSize size,VkBufferUsageFlags usage,
                  VkBuffer *b,VkDeviceMemory *m) {
    VkBufferCreateInfo ci={.sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,.size=size,.usage=usage};
    CHECK(vkCreateBuffer(d,&ci,0,b));
    VkMemoryRequirements req;vkGetBufferMemoryRequirements(d,*b,&req);
    VkPhysicalDeviceMemoryProperties props;vkGetPhysicalDeviceMemoryProperties(p,&props);
    uint32_t i=0;
    for(;i<props.memoryTypeCount;i++) if((req.memoryTypeBits&(1u<<i)) &&
        (props.memoryTypes[i].propertyFlags&6)==6) break;
    if(i==props.memoryTypeCount) return 2;
    VkMemoryAllocateInfo ai={.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize=req.size,.memoryTypeIndex=i};
    CHECK(vkAllocateMemory(d,&ai,0,m));CHECK(vkBindBufferMemory(d,*b,*m,0));return 0;
}
int main(int argc,char **argv) {
    if(argc!=3) return 2;
    unsigned kind=(unsigned)strtoul(argv[2],0,10);if(kind>2) return 2;
    unsigned control=getenv("TEST_R32_CONTROL") && atoi(getenv("TEST_R32_CONTROL"));
    unsigned split=getenv("TEST_SPLIT_SET") && atoi(getenv("TEST_SPLIT_SET"));
    unsigned storage=getenv("TEST_STORAGE") && atoi(getenv("TEST_STORAGE"));
    unsigned sparse_profile=getenv("TEST_SPARSE_FEATURE") && atoi(getenv("TEST_SPARSE_FEATURE"));
    if(storage && !control) return 2;
    VkDescriptorType descriptor=storage?VK_DESCRIPTOR_TYPE_STORAGE_TEXEL_BUFFER:VK_DESCRIPTOR_TYPE_UNIFORM_TEXEL_BUFFER;
    VkFormat format=kind==0?VK_FORMAT_R32G32B32_SFLOAT:
        kind==1?VK_FORMAT_R32G32B32_UINT:VK_FORMAT_R32G32B32_SINT;
    if(control) format=kind==0?VK_FORMAT_R32_SFLOAT:kind==1?VK_FORMAT_R32_UINT:VK_FORMAT_R32_SINT;
    VkApplicationInfo app={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,.apiVersion=VK_API_VERSION_1_3};
    const char *portability=VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
    VkInstanceCreateInfo ici={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,.pApplicationInfo=&app,
        .flags=VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,.enabledExtensionCount=1,.ppEnabledExtensionNames=&portability};
    VkInstance instance;CHECK(vkCreateInstance(&ici,0,&instance));
    uint32_t count=1;VkPhysicalDevice p;CHECK(vkEnumeratePhysicalDevices(instance,&count,&p));
    VkFormatProperties fp;vkGetPhysicalDeviceFormatProperties(p,format,&fp);
    printf("format=%u bufferFeatures=0x%x linear=0x%x optimal=0x%x\n",format,
        fp.bufferFeatures,fp.linearTilingFeatures,fp.optimalTilingFeatures);
    if(!(fp.bufferFeatures&(storage?VK_FORMAT_FEATURE_STORAGE_TEXEL_BUFFER_BIT:VK_FORMAT_FEATURE_UNIFORM_TEXEL_BUFFER_BIT))) {
        puts("FAIL: RGB32 uniform texel buffer unsupported");vkDestroyInstance(instance,0);return 1;
    }
    if(!control && (fp.linearTilingFeatures || fp.optimalTilingFeatures ||
       (fp.bufferFeatures&VK_FORMAT_FEATURE_STORAGE_TEXEL_BUFFER_BIT))) return 1;
    VkPhysicalDeviceDriverProperties driver={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
    VkPhysicalDeviceTexelBufferAlignmentPropertiesEXT alignment={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TEXEL_BUFFER_ALIGNMENT_PROPERTIES_EXT,.pNext=&driver};
    VkPhysicalDeviceProperties2 props={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,.pNext=&alignment};
    vkGetPhysicalDeviceProperties2(p,&props);
    fprintf(stderr,"driverID=%u driverName=%s\n",driver.driverID,driver.driverName);
    if(driver.driverID!=VK_DRIVER_ID_MESA_KOSMICKRISP ||
       !(storage?alignment.storageTexelBufferOffsetSingleTexelAlignment:alignment.uniformTexelBufferOffsetSingleTexelAlignment)) return 2;
    VkDeviceSize offset=12;
    VkPhysicalDeviceRobustness2FeaturesEXT robust={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ROBUSTNESS_2_FEATURES_EXT};
    VkPhysicalDeviceTexelBufferAlignmentFeaturesEXT texel={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TEXEL_BUFFER_ALIGNMENT_FEATURES_EXT,.pNext=&robust};
    VkPhysicalDeviceFeatures2 features={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,.pNext=&texel};
    vkGetPhysicalDeviceFeatures2(p,&features);
    if(!robust.robustBufferAccess2 || !texel.texelBufferAlignment || !features.features.robustBufferAccess ||
       (sparse_profile && !features.features.sparseBinding)) return 2;
    memset(&features.features,0,sizeof(features.features));
    features.features.robustBufferAccess=VK_TRUE;
    features.features.sparseBinding=sparse_profile;
    robust=(VkPhysicalDeviceRobustness2FeaturesEXT){.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ROBUSTNESS_2_FEATURES_EXT,.robustBufferAccess2=VK_TRUE};
    texel=(VkPhysicalDeviceTexelBufferAlignmentFeaturesEXT){.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TEXEL_BUFFER_ALIGNMENT_FEATURES_EXT,.pNext=&robust,.texelBufferAlignment=VK_TRUE};
    fprintf(stderr,"feature_profile=explicit; robustBufferAccess=1 robustBufferAccess2=1 texelBufferAlignment=1 sparseBinding=%u; all_other_features=0\n",sparse_profile);
    const char *extensions[]={VK_EXT_ROBUSTNESS_2_EXTENSION_NAME,VK_EXT_TEXEL_BUFFER_ALIGNMENT_EXTENSION_NAME};
    float priority=1;
    VkDeviceQueueCreateInfo qi={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex=0,.queueCount=1,.pQueuePriorities=&priority};
    VkDeviceCreateInfo di={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,.pNext=&features,
        .queueCreateInfoCount=1,.pQueueCreateInfos=&qi,.enabledExtensionCount=2,.ppEnabledExtensionNames=extensions};
    VkDevice d;CHECK(vkCreateDevice(p,&di,0,&d));VkQueue q;vkGetDeviceQueue(d,0,0,&q);
    VkBuffer input,output;VkDeviceMemory im,om;
    if(buffer(p,d,offset+60,storage?VK_BUFFER_USAGE_STORAGE_TEXEL_BUFFER_BIT:VK_BUFFER_USAGE_UNIFORM_TEXEL_BUFFER_BIT,&input,&im) ||
       buffer(p,d,256,VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,&output,&om)) return 2;
    uint32_t *in,*out;
    CHECK(vkMapMemory(d,im,0,VK_WHOLE_SIZE,0,(void**)&in));
    CHECK(vkMapMemory(d,om,0,VK_WHOLE_SIZE,0,(void**)&out));
    memset(in,0xa5,(size_t)offset+60);
    for(unsigned arm=0;arm<2;arm++) for(unsigned i=0;i<15;i++) {
        uint32_t bits=kind==1?0x10203040u+i+arm*99:(uint32_t)(-100+(int)i+(int)arm*99);
        if(kind==0) { float value=1.25f+(float)i+(float)arm*99;memcpy(&bits,&value,4); }
        in[(arm?offset/4:0)+i]=bits;
    }
    uint32_t input_snapshot[18];memcpy(input_snapshot,in,sizeof(input_snapshot));
    FILE *f=fopen(argv[1],"rb");if(!f) return 2;
    fseek(f,0,SEEK_END);long n=ftell(f);rewind(f);if(n<=0 || n%4) return 2;
    uint32_t *code=malloc((size_t)n);if(!code || fread(code,1,(size_t)n,f)!=(size_t)n) return 2;fclose(f);
    VkShaderModuleCreateInfo sci={.sType=VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,.codeSize=(size_t)n,.pCode=code};
    VkShaderModule shader;CHECK(vkCreateShaderModule(d,&sci,0,&shader));free(code);
    VkDescriptorSetLayoutBinding bindings[2]={
        {0,descriptor,1,VK_SHADER_STAGE_COMPUTE_BIT,0},
        {1,VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,1,VK_SHADER_STAGE_COMPUTE_BIT,0}};
    VkDescriptorSetLayoutCreateInfo sli={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,.bindingCount=split?1:2,.pBindings=bindings};
    VkDescriptorSetLayout sl[2];CHECK(vkCreateDescriptorSetLayout(d,&sli,0,&sl[0]));
    if(split) { bindings[1].binding=0;sli.pBindings=&bindings[1];CHECK(vkCreateDescriptorSetLayout(d,&sli,0,&sl[1])); }
    VkPipelineLayoutCreateInfo pli={.sType=VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,.setLayoutCount=split?2:1,.pSetLayouts=sl};
    VkPipelineLayout layout;CHECK(vkCreatePipelineLayout(d,&pli,0,&layout));
    VkComputePipelineCreateInfo cpi={.sType=VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,.layout=layout,
        .stage={.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,.stage=VK_SHADER_STAGE_COMPUTE_BIT,.module=shader,.pName="main"}};
    VkPipeline pipeline;CHECK(vkCreateComputePipelines(d,0,1,&cpi,0,&pipeline));
    VkDescriptorPoolSize sizes[2]={{descriptor,1},{VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,1}};
    VkDescriptorPoolCreateInfo dpi={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,.maxSets=2,.poolSizeCount=2,.pPoolSizes=sizes};
    VkDescriptorPool pool;CHECK(vkCreateDescriptorPool(d,&dpi,0,&pool));
    VkDescriptorSetAllocateInfo sai={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,.descriptorPool=pool,.descriptorSetCount=split?2:1,.pSetLayouts=sl};
    VkDescriptorSet set[2];CHECK(vkAllocateDescriptorSets(d,&sai,set));
    VkCommandPoolCreateInfo pci={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,.flags=VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT};
    VkCommandPool commands;CHECK(vkCreateCommandPool(d,&pci,0,&commands));
    VkCommandBufferAllocateInfo cai={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,.commandPool=commands,.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,.commandBufferCount=1};
    VkCommandBuffer cmd;CHECK(vkAllocateCommandBuffers(d,&cai,&cmd));
    unsigned failures=0;
    for(unsigned arm=0;arm<2;arm++) for(unsigned whole=0;whole<2;whole++) {
        VkDeviceSize start=arm?offset:0;
        /* WHOLE_SIZE at the nonzero offset proves the trailing element count. */
        if(whole && !arm) continue;
        VkBufferViewCreateInfo vi={.sType=VK_STRUCTURE_TYPE_BUFFER_VIEW_CREATE_INFO,.buffer=input,
            .format=format,.offset=start,.range=whole?VK_WHOLE_SIZE:(control?16:48)};
        VkBufferView view;CHECK(vkCreateBufferView(d,&vi,0,&view));
        VkDescriptorBufferInfo oi={output,0,256};
        VkWriteDescriptorSet writes[2]={
            {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=set[0],.dstBinding=0,.descriptorCount=1,.descriptorType=descriptor,.pTexelBufferView=&view},
            {.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,.dstSet=set[split?1:0],.dstBinding=split?0:1,.descriptorCount=1,.descriptorType=VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,.pBufferInfo=&oi}};
        vkUpdateDescriptorSets(d,2,writes,0,0);for(unsigned i=0;i<64;i++) out[i]=0xcccc0000u+i;
        CHECK(vkResetCommandBuffer(cmd,0));VkCommandBufferBeginInfo bi={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
        CHECK(vkBeginCommandBuffer(cmd,&bi));vkCmdBindPipeline(cmd,VK_PIPELINE_BIND_POINT_COMPUTE,pipeline);
        vkCmdBindDescriptorSets(cmd,VK_PIPELINE_BIND_POINT_COMPUTE,layout,0,split?2:1,set,0,0);vkCmdDispatch(cmd,1,1,1);
        VkMemoryBarrier host={.sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,.srcAccessMask=VK_ACCESS_SHADER_WRITE_BIT,.dstAccessMask=VK_ACCESS_HOST_READ_BIT};
        vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_PIPELINE_STAGE_HOST_BIT,0,1,&host,0,0,0,0);
        CHECK(vkEndCommandBuffer(cmd));VkSubmitInfo si={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,.commandBufferCount=1,.pCommandBuffers=&cmd};
        VkFenceCreateInfo fi={.sType=VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};VkFence fence;CHECK(vkCreateFence(d,&fi,0,&fence));
        CHECK(vkQueueSubmit(q,1,&si,fence));CHECK(vkWaitForFences(d,1,&fence,VK_TRUE,5000000000ull));vkDestroyFence(d,fence,0);
        unsigned errors=0;
        const int positions[]={-1,0,1,2,3,4,5,0x7fffffff};
        unsigned elements=whole?(control?15u:5u):4u;
        for(unsigned i=0;i<32;i++) {
            int index=positions[i/4];unsigned component=i%4;
            uint32_t expected=component==3?(kind==0?0x3f800000u:1u):0;
            if(component<3 && index>=0 && (unsigned)index<elements) {
                if(control) expected=component==0?input_snapshot[start/4+(unsigned)index]:0;
                else expected=input_snapshot[start/4+(unsigned)index*3+component];
            }
            if(out[i]!=expected) { printf("word%u got=%08x expected=%08x\n",i,out[i],expected);errors++; }
        }
        if(out[32]!=elements) { printf("size got=%u expected=%u\n",out[32],elements);errors++; }
        for(unsigned i=33;i<64;i++) if(out[i]!=0xcccc0000u+i) errors++;
        for(unsigned i=0;i<18;i++) if(in[i]!=input_snapshot[i]) errors++;
        printf("offset=%llu whole=%u size=%u %s\n",(unsigned long long)start,whole,out[32],errors?"FAIL":"PASS");
        failures+=errors;vkDestroyBufferView(d,view,0);
    }
    vkDestroyCommandPool(d,commands,0);vkDestroyDescriptorPool(d,pool,0);vkDestroyPipeline(d,pipeline,0);
    vkDestroyPipelineLayout(d,layout,0);vkDestroyDescriptorSetLayout(d,sl[0],0);
    if(split) vkDestroyDescriptorSetLayout(d,sl[1],0);vkDestroyShaderModule(d,shader,0);
    vkUnmapMemory(d,im);vkUnmapMemory(d,om);vkDestroyBuffer(d,input,0);vkDestroyBuffer(d,output,0);
    vkFreeMemory(d,im,0);vkFreeMemory(d,om,0);vkDestroyDevice(d,0);vkDestroyInstance(instance,0);
    return failures?1:0;
}
