#include <vulkan/vulkan.h>
#include <libproc.h>
#include <pthread.h>
#include <stdint.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define WORDS 256u
#define GUARDS 16u
#define REQUIRE(x) do { if (!(x)) { fprintf(stderr,"failed %s at %u\n",#x,__LINE__); exit(2); } } while (0)
#define VK_CHECK(x) do { VkResult result=(x); if(result!=VK_SUCCESS) { \
   fprintf(stderr,"%s=%d at %u\n",#x,result,__LINE__); exit(2); } } while (0)
struct gate {
   pthread_mutex_t mutex;
   pthread_cond_t condition;
   unsigned count, phase, target;
};
static void gate_wait(struct gate *gate)
{
   pthread_mutex_lock(&gate->mutex);
   unsigned phase=gate->phase;
   if(++gate->count==gate->target) {
      gate->count=0;gate->phase++;pthread_cond_broadcast(&gate->condition);
   } else while(phase==gate->phase) pthread_cond_wait(&gate->condition,&gate->mutex);
   pthread_mutex_unlock(&gate->mutex);
}
struct context {
   VkDevice device;
   VkPhysicalDevice physical;
   VkQueue queue;
   unsigned family;
   VkShaderModule module;
   VkDescriptorSetLayout set_layout;
   VkPipelineLayout layout;
   struct gate gate;
   pthread_mutex_t queue_mutex;
   bool strict_failure, teardown_after_failure, same_key_retry;
};
struct worker { struct context *context; unsigned index, checked, mismatches, rejected; };
static uint32_t memory_type(struct context *c,uint32_t bits)
{
   VkPhysicalDeviceMemoryProperties props;vkGetPhysicalDeviceMemoryProperties(c->physical,&props);
   for(uint32_t i=0;i<props.memoryTypeCount;i++)
      if((bits&(1u<<i))&&(props.memoryTypes[i].propertyFlags&
         (VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT|VK_MEMORY_PROPERTY_HOST_COHERENT_BIT))==
         (VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT|VK_MEMORY_PROPERTY_HOST_COHERENT_BIT))return i;
   REQUIRE(0);return 0;
}
static void *run_worker(void *data)
{
   struct worker *worker=data;struct context *c=worker->context;
   VkBufferCreateInfo bci={.sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
      .size=4*(WORDS+GUARDS),.usage=VK_BUFFER_USAGE_STORAGE_BUFFER_BIT};
   VkBuffer buffer;VK_CHECK(vkCreateBuffer(c->device,&bci,NULL,&buffer));
   VkMemoryRequirements req;vkGetBufferMemoryRequirements(c->device,buffer,&req);
   VkMemoryAllocateInfo mai={.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
      .allocationSize=req.size,.memoryTypeIndex=memory_type(c,req.memoryTypeBits)};
   VkDeviceMemory memory;VK_CHECK(vkAllocateMemory(c->device,&mai,NULL,&memory));
   VK_CHECK(vkBindBufferMemory(c->device,buffer,memory,0));
   uint32_t *mapped;VK_CHECK(vkMapMemory(c->device,memory,0,VK_WHOLE_SIZE,0,(void**)&mapped));
   VkDescriptorPoolSize pool_size={VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,1};
   VkDescriptorPoolCreateInfo dpci={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
      .maxSets=1,.poolSizeCount=1,.pPoolSizes=&pool_size};
   VkDescriptorPool pool;VK_CHECK(vkCreateDescriptorPool(c->device,&dpci,NULL,&pool));
   VkDescriptorSetAllocateInfo dsai={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
      .descriptorPool=pool,.descriptorSetCount=1,.pSetLayouts=&c->set_layout};
   VkDescriptorSet set;VK_CHECK(vkAllocateDescriptorSets(c->device,&dsai,&set));
   VkDescriptorBufferInfo buffer_info={buffer,0,WORDS*4};
   VkWriteDescriptorSet write={.sType=VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
      .dstSet=set,.dstBinding=0,.descriptorCount=1,
      .descriptorType=VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,.pBufferInfo=&buffer_info};
   vkUpdateDescriptorSets(c->device,1,&write,0,NULL);
   VkCommandPoolCreateInfo cpci={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
      .flags=VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,.queueFamilyIndex=c->family};
   VkCommandPool commands;VK_CHECK(vkCreateCommandPool(c->device,&cpci,NULL,&commands));
   VkCommandBufferAllocateInfo cbai={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
      .commandPool=commands,.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,.commandBufferCount=1};
   VkCommandBuffer cmd;VK_CHECK(vkAllocateCommandBuffers(c->device,&cbai,&cmd));
   unsigned phases=c->teardown_after_failure?1u:c->same_key_retry?3u:2u;
   for(unsigned phase=0;phase<phases;phase++) {
      unsigned variant=c->same_key_retry&&phase?phase-1:phase;
      uint32_t salt=1009+worker->index*37+variant*101;
      VkSpecializationMapEntry entry={7,0,sizeof(salt)};
      VkSpecializationInfo specialization={1,&entry,sizeof(salt),&salt};
      VkComputePipelineCreateInfo info={.sType=VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
         .layout=c->layout,.stage={.sType=VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
          .stage=VK_SHADER_STAGE_COMPUTE_BIT,.module=c->module,.pName="main",
          .pSpecializationInfo=&specialization}};
      VkPipeline pipeline=VK_NULL_HANDLE;
      VkResult result=vkCreateComputePipelines(c->device,VK_NULL_HANDLE,1,&info,NULL,&pipeline);
      bool reject=phase==0&&c->strict_failure;
      REQUIRE((result==VK_SUCCESS)==!reject);
      if(reject) { REQUIRE(pipeline==VK_NULL_HANDLE);worker->rejected++; }
      else {
         for(unsigned i=0;i<WORDS+GUARDS;i++)mapped[i]=0xcafe0000u+i;
         VK_CHECK(vkResetCommandBuffer(cmd,0));
         VkCommandBufferBeginInfo begin={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
         VK_CHECK(vkBeginCommandBuffer(cmd,&begin));
         VkMemoryBarrier before={.sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,
            .srcAccessMask=VK_ACCESS_HOST_WRITE_BIT,.dstAccessMask=VK_ACCESS_SHADER_WRITE_BIT};
         vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_HOST_BIT,VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
            0,1,&before,0,NULL,0,NULL);
         vkCmdBindPipeline(cmd,VK_PIPELINE_BIND_POINT_COMPUTE,pipeline);
         vkCmdBindDescriptorSets(cmd,VK_PIPELINE_BIND_POINT_COMPUTE,c->layout,0,1,&set,0,NULL);
         uint32_t bias=0x12340000u+worker->index*17+phase;
         vkCmdPushConstants(cmd,c->layout,VK_SHADER_STAGE_COMPUTE_BIT,0,4,&bias);
         vkCmdDispatch(cmd,WORDS/64,1,1);
         VkMemoryBarrier after={.sType=VK_STRUCTURE_TYPE_MEMORY_BARRIER,
            .srcAccessMask=VK_ACCESS_SHADER_WRITE_BIT,.dstAccessMask=VK_ACCESS_HOST_READ_BIT};
         vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,VK_PIPELINE_STAGE_HOST_BIT,
            0,1,&after,0,NULL,0,NULL);
         VK_CHECK(vkEndCommandBuffer(cmd));
         VkFenceCreateInfo fci={.sType=VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};
         VkFence fence;VK_CHECK(vkCreateFence(c->device,&fci,NULL,&fence));
         VkSubmitInfo submit={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,.commandBufferCount=1,.pCommandBuffers=&cmd};
         pthread_mutex_lock(&c->queue_mutex);
         VK_CHECK(vkQueueSubmit(c->queue,1,&submit,fence));
         pthread_mutex_unlock(&c->queue_mutex);
         VK_CHECK(vkWaitForFences(c->device,1,&fence,VK_TRUE,UINT64_C(10000000000)));
         vkDestroyFence(c->device,fence,NULL);
         for(unsigned i=0;i<WORDS+GUARDS;i++) {
            uint32_t expected=i<WORDS?(i*1664525u+salt)^bias:0xcafe0000u+i;
            worker->checked++;
            if(mapped[i]!=expected) {
               if(worker->mismatches<8)fprintf(stderr,"thread=%u phase=%u word=%u actual=%08x expected=%08x\n",
                  worker->index,phase,i,mapped[i],expected);
               worker->mismatches++;
            }
         }
         vkDestroyPipeline(c->device,pipeline,NULL);
      }
      printf("{\"kind\":\"phase\",\"thread\":%u,\"phase\":%u,\"salt\":%u,\"pipeline_result\":%d,\"rejected\":%s,\"checked_words\":%u,\"mismatches\":%u}\n",
         worker->index,phase,salt,result,reject?"true":"false",worker->checked,worker->mismatches);
      if(!phase&&!c->teardown_after_failure) { gate_wait(&c->gate);gate_wait(&c->gate); }
   }
   vkDestroyCommandPool(c->device,commands,NULL);
   vkDestroyDescriptorPool(c->device,pool,NULL);
   vkUnmapMemory(c->device,memory);
   vkDestroyBuffer(c->device,buffer,NULL);vkFreeMemory(c->device,memory,NULL);
   return NULL;
}
int main(int argc,char **argv)
{
   if(argc!=4)return 2;
   setvbuf(stdout,NULL,_IOLBF,0);
   unsigned threads=(unsigned)strtoul(argv[3],NULL,10);REQUIRE(threads>=1&&threads<=16);
   int mode=atoi(argv[2]);REQUIRE(mode>=0&&mode<=4);
   struct context c={.strict_failure=mode==1||mode==2||mode==4,
      .teardown_after_failure=mode==2,.same_key_retry=mode>=3,
      .queue_mutex=PTHREAD_MUTEX_INITIALIZER,
      .gate={PTHREAD_MUTEX_INITIALIZER,PTHREAD_COND_INITIALIZER,0,0,threads+1}};
   VkApplicationInfo app={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,.apiVersion=VK_API_VERSION_1_3};
   const char *portability=VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME;
   VkInstanceCreateInfo ici={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
      .pApplicationInfo=&app,.flags=VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR,
      .enabledExtensionCount=1,.ppEnabledExtensionNames=&portability};
   VkInstance instance;VK_CHECK(vkCreateInstance(&ici,NULL,&instance));
   uint32_t count=1;VK_CHECK(vkEnumeratePhysicalDevices(instance,&count,&c.physical));
   VkPhysicalDeviceDriverProperties driver={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
   VkPhysicalDeviceProperties2 properties={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,.pNext=&driver};
   vkGetPhysicalDeviceProperties2(c.physical,&properties);
   REQUIRE(driver.driverID==VK_DRIVER_ID_MESA_KOSMICKRISP);
   uint32_t queues=0;vkGetPhysicalDeviceQueueFamilyProperties(c.physical,&queues,NULL);
   VkQueueFamilyProperties *families=calloc(queues,sizeof(*families));REQUIRE(families);
   vkGetPhysicalDeviceQueueFamilyProperties(c.physical,&queues,families);
   c.family=queues;
   for(unsigned i=0;i<queues;i++)if(families[i].queueFlags&VK_QUEUE_COMPUTE_BIT){c.family=i;break;}
   free(families);REQUIRE(c.family<queues);
   float priority=1;
   VkDeviceQueueCreateInfo qci={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
      .queueFamilyIndex=c.family,.queueCount=1,.pQueuePriorities=&priority};
   VkPhysicalDeviceFeatures features={.robustBufferAccess=VK_TRUE};
   VkDeviceCreateInfo dci={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
      .queueCreateInfoCount=1,.pQueueCreateInfos=&qci,.pEnabledFeatures=&features};
   VK_CHECK(vkCreateDevice(c.physical,&dci,NULL,&c.device));vkGetDeviceQueue(c.device,c.family,0,&c.queue);
   FILE *file=fopen(argv[1],"rb");REQUIRE(file);
   REQUIRE(fseek(file,0,SEEK_END)==0);long size=ftell(file);rewind(file);REQUIRE(size>0&&size%4==0);
   uint32_t *code=malloc((size_t)size);REQUIRE(code&&fread(code,1,(size_t)size,file)==(size_t)size);fclose(file);
   VkShaderModuleCreateInfo smci={.sType=VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,.codeSize=(size_t)size,.pCode=code};
   VK_CHECK(vkCreateShaderModule(c.device,&smci,NULL,&c.module));free(code);
   VkDescriptorSetLayoutBinding binding={0,VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,1,VK_SHADER_STAGE_COMPUTE_BIT,NULL};
   VkDescriptorSetLayoutCreateInfo slci={.sType=VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
      .bindingCount=1,.pBindings=&binding};
   VK_CHECK(vkCreateDescriptorSetLayout(c.device,&slci,NULL,&c.set_layout));
   VkPushConstantRange push={VK_SHADER_STAGE_COMPUTE_BIT,0,4};
   VkPipelineLayoutCreateInfo plci={.sType=VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
      .setLayoutCount=1,.pSetLayouts=&c.set_layout,.pushConstantRangeCount=1,.pPushConstantRanges=&push};
   VK_CHECK(vkCreatePipelineLayout(c.device,&plci,NULL,&c.layout));
   pthread_t ids[16];struct worker workers[16];
   for(unsigned i=0;i<threads;i++) {
      workers[i]=(struct worker){&c,i,0,0,0};
      REQUIRE(pthread_create(&ids[i],NULL,run_worker,&workers[i])==0);
   }
   if(!c.teardown_after_failure) {
   gate_wait(&c.gate);
   unsetenv("LIMEN_KK_MSC_WORKER_TEST_FAULT");
   unsetenv("LIMEN_KK_MSC_WORKER_TEST_CRASH");
   unsetenv("LIMEN_KK_MSC_WORKER_TEST_PUSH_RANGE");
   unsetenv("LIMEN_KK_MSC_WORKER_TEST_STARTUP_TIMEOUT");
   unsetenv("LIMEN_KK_MSC_WORKER_TEST_TIMEOUT_MS");
   gate_wait(&c.gate);
   }
   unsigned mismatches=0,checked=0,rejected=0;
   for(unsigned i=0;i<threads;i++) {
      REQUIRE(pthread_join(ids[i],NULL)==0);
      mismatches+=workers[i].mismatches;checked+=workers[i].checked;rejected+=workers[i].rejected;
   }
   vkDestroyPipelineLayout(c.device,c.layout,NULL);vkDestroyDescriptorSetLayout(c.device,c.set_layout,NULL);
   vkDestroyShaderModule(c.device,c.module,NULL);vkDestroyDevice(c.device,NULL);vkDestroyInstance(instance,NULL);
   fprintf(stderr,"LIMEN_MSC_RECOVERY last_instance_destroyed=1\n");
   pid_t children[64];int remaining=0;
   for(unsigned i=0;i<3000;i++) {
      remaining=proc_listchildpids(getpid(),children,sizeof(children));
      if(!remaining)break;
      usleep(1000);
   }
   REQUIRE(remaining==0);
   printf("{\"kind\":\"summary\",\"threads\":%u,\"checked_words\":%u,\"rejected\":%u,\"mismatches\":%u,\"children_remaining\":%d,\"output_verified\":%s}\n",
      threads,checked,rejected,mismatches,remaining,checked&&!mismatches?"true":"false");
   return mismatches?1:0;
}
