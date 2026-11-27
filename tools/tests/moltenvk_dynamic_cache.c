/* PR 2861: identical shader, shared cache, static then dynamic UBO layout.
 * Check actual GPU results at two dynamic offsets; never reuse a shader that
 * omitted dynamic-offset addressing just because the static layout came first.
 */
#include <vulkan/vulkan.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#define CHECK(call) do { VkResult r=(call); if(r!=VK_SUCCESS) { \
    fprintf(stderr,"%s: %d\n",#call,r); return 2; } } while(0)

static int buffer(VkPhysicalDevice p, VkDevice d, VkDeviceSize size,
                  VkBufferUsageFlags usage, VkBuffer *b, VkDeviceMemory *m) {
    VkBufferCreateInfo ci={.sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,.size=size,.usage=usage};
    CHECK(vkCreateBuffer(d,&ci,NULL,b));
    VkMemoryRequirements req; vkGetBufferMemoryRequirements(d,*b,&req);
    VkPhysicalDeviceMemoryProperties props;vkGetPhysicalDeviceMemoryProperties(p,&props);
    uint32_t i=0;
    for(;i<props.memoryTypeCount;i++)
        if((req.memoryTypeBits&(1u<<i)) &&
           (props.memoryTypes[i].propertyFlags&6)==6) break;
    if(i==props.memoryTypeCount) return 2;
    VkMemoryAllocateInfo ai={.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        .allocationSize=req.size,.memoryTypeIndex=i};
    CHECK(vkAllocateMemory(d,&ai,NULL,m)); CHECK(vkBindBufferMemory(d,*b,*m,0)); return 0;
}

int main(int argc,char **argv) {
    if(argc!=2) return 2;
    FILE *f=fopen(argv[1],"rb"); if(!f) return 2;
    fseek(f,0,SEEK_END); long length=ftell(f); rewind(f);
    if(length<=0 || length%4) return 2;
    uint32_t *words=malloc((size_t)length);
    if(!words || fread(words,1,(size_t)length,f)!=(size_t)length) return 2;
    fclose(f);
    /* This native fixture links the ICD directly, rather than a Vulkan loader. */
    VkInstanceCreateInfo ici={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO};
    VkInstance instance;CHECK(vkCreateInstance(&ici,NULL,&instance));
    uint32_t count=1;VkPhysicalDevice physical;
    CHECK(vkEnumeratePhysicalDevices(instance,&count,&physical));
    VkPhysicalDeviceProperties props;vkGetPhysicalDeviceProperties(physical,&props);
    uint32_t offset=(uint32_t)props.limits.minUniformBufferOffsetAlignment;
    if(offset<16) offset=16;
    float priority=1;
    VkDeviceQueueCreateInfo qi={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex=0,.queueCount=1,.pQueuePriorities=&priority};
    VkDeviceCreateInfo di={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
        .queueCreateInfoCount=1,.pQueueCreateInfos=&qi};
    VkDevice device;CHECK(vkCreateDevice(physical,&di,NULL,&device));
    VkQueue queue;vkGetDeviceQueue(device,0,0,&queue);
    VkBuffer input,output;VkDeviceMemory im,om;
    if(buffer(physical,device,offset*3,VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT,&input,&im) ||
       buffer(physical,device,16,VK_BUFFER_USAGE_STORAGE_BUFFER_BIT,&output,&om)) return 2;
    uint8_t *in;uint32_t *out;
    CHECK(vkMapMemory(device,im,0,VK_WHOLE_SIZE,0,(void**)&in));
    CHECK(vkMapMemory(device,om,0,VK_WHOLE_SIZE,0,(void**)&out));
    uint32_t values[3]={17,91,203};
    for(unsigned i=0;i<3;i++) memcpy(in+i*offset,&values[i],4);
    VkShaderModuleCreateInfo sci={.sType=VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
        .codeSize=(size_t)length,.pCode=words};
    VkShaderModule shader;CHECK(vkCreateShaderModule(device,&sci,NULL,&shader));free(words);
    VkPipelineCacheCreateInfo cci={.sType=VK_STRUCTURE_TYPE_PIPELINE_CACHE_CREATE_INFO};
    VkPipelineCache cache;CHECK(vkCreatePipelineCache(device,&cci,NULL,&cache));
    VkCommandPoolCreateInfo pci={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
        .flags=VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,.queueFamilyIndex=0};
    VkCommandPool commands;CHECK(vkCreateCommandPool(device,&pci,NULL,&commands));
    VkCommandBufferAllocateInfo cai={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
        .commandPool=commands,.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,.commandBufferCount=1};
    VkCommandBuffer cmd;CHECK(vkAllocateCommandBuffers(device,&cai,&cmd));
    for(unsigned dynamic=0;dynamic<2;dynamic++) {
        VkDescriptorType type=dynamic?VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER_DYNAMIC:VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER;
        VkDescriptorSetLayoutBinding bindings[2]={
            {.binding=0,.descriptorType=type,.descriptorCount=1,.stageFlags=VK_SHADER_STAGE_COMPUTE_BIT},
            {.binding=1,.descriptorType=VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,.descriptorCount=1,.stageFlags=VK_SHADER_STAGE_COMPUTE_BIT}};
        VkDescriptorSetLayoutCreateInfo sli={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
            .bindingCount=2,.pBindings=bindings};
        VkDescriptorSetLayout sl;CHECK(vkCreateDescriptorSetLayout(device,&sli,NULL,&sl));
        VkPipelineLayoutCreateInfo pli={.sType=VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
            .setLayoutCount=1,.pSetLayouts=&sl};
        VkPipelineLayout layout;CHECK(vkCreatePipelineLayout(device,&pli,NULL,&layout));
        VkComputePipelineCreateInfo cp={.sType=VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,.layout=layout,
            .stage={.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,.stage=VK_SHADER_STAGE_COMPUTE_BIT,.module=shader,.pName="main"}};
        VkPipeline pipeline;CHECK(vkCreateComputePipelines(device,cache,1,&cp,NULL,&pipeline));
        VkDescriptorPoolSize sizes[2]={{type,1},{VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,1}};
        VkDescriptorPoolCreateInfo dpi={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
            .maxSets=1,.poolSizeCount=2,.pPoolSizes=sizes};
        VkDescriptorPool pool;CHECK(vkCreateDescriptorPool(device,&dpi,NULL,&pool));
        VkDescriptorSetAllocateInfo sai={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
            .descriptorPool=pool,.descriptorSetCount=1,.pSetLayouts=&sl};
        VkDescriptorSet set;CHECK(vkAllocateDescriptorSets(device,&sai,&set));
        VkDescriptorBufferInfo infos[2]={{input,0,16},{output,0,16}};
        VkWriteDescriptorSet writes[2];memset(writes,0,sizeof(writes));
        for(unsigned i=0;i<2;i++) writes[i]=(VkWriteDescriptorSet){.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
            .dstSet=set,.dstBinding=i,.descriptorCount=1,.descriptorType=bindings[i].descriptorType,.pBufferInfo=&infos[i]};
        vkUpdateDescriptorSets(device,2,writes,0,NULL);
        for(unsigned index=dynamic?1:0;index<(dynamic?3:1);index++) {
            *out=0;CHECK(vkResetCommandBuffer(cmd,0));
            VkCommandBufferBeginInfo bi={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
            CHECK(vkBeginCommandBuffer(cmd,&bi));vkCmdBindPipeline(cmd,VK_PIPELINE_BIND_POINT_COMPUTE,pipeline);
            uint32_t dyn=index*offset;
            vkCmdBindDescriptorSets(cmd,VK_PIPELINE_BIND_POINT_COMPUTE,layout,0,1,&set,dynamic,dynamic?&dyn:NULL);
            vkCmdDispatch(cmd,1,1,1);
            VkMemoryBarrier host={.sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,
                .srcAccessMask=VK_ACCESS_SHADER_WRITE_BIT,.dstAccessMask=VK_ACCESS_HOST_READ_BIT};
            vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_PIPELINE_STAGE_HOST_BIT,
                0,1,&host,0,NULL,0,NULL);
            CHECK(vkEndCommandBuffer(cmd));
            VkSubmitInfo si={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,.commandBufferCount=1,.pCommandBuffers=&cmd};
            CHECK(vkQueueSubmit(queue,1,&si,VK_NULL_HANDLE));CHECK(vkQueueWaitIdle(queue));
            printf("dynamic=%u offset=%u result=%u expected=%u\n",dynamic,dyn,*out,values[index]);
            if(*out!=values[index]) return 1;
        }
        vkDestroyDescriptorPool(device,pool,NULL);vkDestroyPipeline(device,pipeline,NULL);
        vkDestroyPipelineLayout(device,layout,NULL);vkDestroyDescriptorSetLayout(device,sl,NULL);
    }
    vkDestroyCommandPool(device,commands,NULL);vkDestroyPipelineCache(device,cache,NULL);
    vkDestroyShaderModule(device,shader,NULL);
    vkUnmapMemory(device,im);vkUnmapMemory(device,om);
    vkDestroyBuffer(device,input,NULL);vkDestroyBuffer(device,output,NULL);
    vkFreeMemory(device,im,NULL);vkFreeMemory(device,om,NULL);
    vkDestroyDevice(device,NULL);vkDestroyInstance(instance,NULL);
    puts("PASS: shared-cache static/dynamic UBO layouts and distinct dynamic offsets");return 0;
}
