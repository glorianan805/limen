#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>

#include <dlfcn.h>
#include <inttypes.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define BUFFER_BYTES 4096u
#define WORD_COUNT (BUFFER_BYTES / sizeof(uint32_t))

#define CHECK_VK(call)                                                         \
   do {                                                                        \
      VkResult check_result = (call);                                          \
      if (check_result != VK_SUCCESS) {                                        \
         fprintf(stderr, "%s failed: %d\n", #call, check_result);             \
         goto fail;                                                            \
      }                                                                        \
   } while (0)

#define LOAD_INSTANCE(name)                                                    \
   name = (PFN_##name)get_instance(instance, #name);                           \
   if (!name) {                                                                \
      fprintf(stderr, "missing Vulkan function %s\n", #name);                 \
      goto fail;                                                               \
   }

#define LOAD_DEVICE(name)                                                      \
   name = (PFN_##name)get_device(device, #name);                               \
   if (!name) {                                                                \
      fprintf(stderr, "missing Vulkan function %s\n", #name);                 \
      goto fail;                                                               \
   }

static uint32_t
find_memory_type(const VkPhysicalDeviceMemoryProperties *props,
                 uint32_t type_bits, VkMemoryPropertyFlags required,
                 VkMemoryPropertyFlags forbidden)
{
   for (uint32_t i = 0; i < props->memoryTypeCount; i++) {
      const VkMemoryPropertyFlags flags = props->memoryTypes[i].propertyFlags;
      if ((type_bits & (1u << i)) && (flags & required) == required &&
          !(flags & forbidden))
         return i;
   }
   return UINT32_MAX;
}

static bool
has_device_extension(PFN_vkEnumerateDeviceExtensionProperties enumerate,
                     VkPhysicalDevice physical,
                     const char *name)
{
   uint32_t count = 0;
   if (enumerate(physical, NULL, &count, NULL) != VK_SUCCESS || !count)
      return false;

   VkExtensionProperties *extensions = calloc(count, sizeof(*extensions));
   if (!extensions)
      return false;

   bool found = false;
   if (enumerate(physical, NULL, &count, extensions) == VK_SUCCESS) {
      for (uint32_t i = 0; i < count; i++) {
         if (!strcmp(extensions[i].extensionName, name)) {
            found = true;
            break;
         }
      }
   }
   free(extensions);
   return found;
}

static void
fill_pattern(uint32_t *words)
{
   for (uint32_t i = 0; i < WORD_COUNT; i++)
      words[i] = (i * UINT32_C(1664525) + UINT32_C(1013904223)) ^
                 UINT32_C(0x5a96c3e1);
}

static uint64_t
hash_bytes(const uint8_t *bytes, size_t count)
{
   uint64_t hash = UINT64_C(14695981039346656037);
   for (size_t i = 0; i < count; i++) {
      hash ^= bytes[i];
      hash *= UINT64_C(1099511628211);
   }
   return hash;
}

int
main(void)
{
   void *loader = NULL;
   PFN_vkGetInstanceProcAddr get_instance = NULL;
   PFN_vkGetDeviceProcAddr get_device = NULL;
   PFN_vkCreateInstance create_instance = NULL;
   PFN_vkDestroyInstance vkDestroyInstance = NULL;
   PFN_vkEnumeratePhysicalDevices vkEnumeratePhysicalDevices = NULL;
   PFN_vkEnumerateDeviceExtensionProperties
      vkEnumerateDeviceExtensionProperties = NULL;
   PFN_vkGetPhysicalDeviceProperties vkGetPhysicalDeviceProperties = NULL;
   PFN_vkGetPhysicalDeviceQueueFamilyProperties
      vkGetPhysicalDeviceQueueFamilyProperties = NULL;
   PFN_vkGetPhysicalDeviceMemoryProperties
      vkGetPhysicalDeviceMemoryProperties = NULL;
   PFN_vkCreateDevice vkCreateDevice = NULL;
   PFN_vkGetDeviceProcAddr vkGetDeviceProcAddr = NULL;
   PFN_vkDestroyDevice vkDestroyDevice = NULL;
   PFN_vkGetDeviceQueue vkGetDeviceQueue = NULL;
   PFN_vkCreateBuffer vkCreateBuffer = NULL;
   PFN_vkDestroyBuffer vkDestroyBuffer = NULL;
   PFN_vkGetBufferMemoryRequirements vkGetBufferMemoryRequirements = NULL;
   PFN_vkAllocateMemory vkAllocateMemory = NULL;
   PFN_vkFreeMemory vkFreeMemory = NULL;
   PFN_vkBindBufferMemory vkBindBufferMemory = NULL;
   PFN_vkMapMemory vkMapMemory = NULL;
   PFN_vkUnmapMemory vkUnmapMemory = NULL;
   PFN_vkFlushMappedMemoryRanges vkFlushMappedMemoryRanges = NULL;
   PFN_vkInvalidateMappedMemoryRanges vkInvalidateMappedMemoryRanges = NULL;
   PFN_vkCreateCommandPool vkCreateCommandPool = NULL;
   PFN_vkDestroyCommandPool vkDestroyCommandPool = NULL;
   PFN_vkAllocateCommandBuffers vkAllocateCommandBuffers = NULL;
   PFN_vkBeginCommandBuffer vkBeginCommandBuffer = NULL;
   PFN_vkCmdCopyBuffer vkCmdCopyBuffer = NULL;
   PFN_vkCmdPipelineBarrier vkCmdPipelineBarrier = NULL;
   PFN_vkEndCommandBuffer vkEndCommandBuffer = NULL;
   PFN_vkQueueSubmit vkQueueSubmit = NULL;
   PFN_vkQueueWaitIdle vkQueueWaitIdle = NULL;

   VkInstance instance = VK_NULL_HANDLE;
   VkPhysicalDevice physical = VK_NULL_HANDLE;
   VkDevice device = VK_NULL_HANDLE;
   VkBuffer upload = VK_NULL_HANDLE;
   VkBuffer device_buffer = VK_NULL_HANDLE;
   VkBuffer readback = VK_NULL_HANDLE;
   VkDeviceMemory upload_memory = VK_NULL_HANDLE;
   VkDeviceMemory device_memory = VK_NULL_HANDLE;
   VkDeviceMemory readback_memory = VK_NULL_HANDLE;
   VkCommandPool command_pool = VK_NULL_HANDLE;
   void *upload_map = NULL;
   void *readback_map = NULL;
   int status = 1;

   loader = dlopen("libvulkan.so.1", RTLD_NOW | RTLD_LOCAL);
   if (!loader) {
      fprintf(stderr, "cannot load libvulkan.so.1: %s\n", dlerror());
      return 1;
   }
   void *symbol = dlsym(loader, "vkGetInstanceProcAddr");
   memcpy(&get_instance, &symbol, sizeof(symbol));
   if (!get_instance)
      goto fail;
   create_instance =
      (PFN_vkCreateInstance)get_instance(VK_NULL_HANDLE, "vkCreateInstance");
   if (!create_instance)
      goto fail;

   const VkApplicationInfo app_info = {
      .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
      .pApplicationName = "limen-venus-shared-blob-smoke",
      .applicationVersion = VK_MAKE_VERSION(1, 0, 0),
      .pEngineName = "limen",
      .engineVersion = VK_MAKE_VERSION(1, 0, 0),
      .apiVersion = VK_API_VERSION_1_1,
   };
   const VkInstanceCreateInfo instance_info = {
      .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
      .pApplicationInfo = &app_info,
   };
   CHECK_VK(create_instance(&instance_info, NULL, &instance));

   LOAD_INSTANCE(vkDestroyInstance);
   LOAD_INSTANCE(vkEnumeratePhysicalDevices);
   LOAD_INSTANCE(vkEnumerateDeviceExtensionProperties);
   LOAD_INSTANCE(vkGetPhysicalDeviceProperties);
   LOAD_INSTANCE(vkGetPhysicalDeviceQueueFamilyProperties);
   LOAD_INSTANCE(vkGetPhysicalDeviceMemoryProperties);
   LOAD_INSTANCE(vkCreateDevice);
   LOAD_INSTANCE(vkGetDeviceProcAddr);
   get_device = vkGetDeviceProcAddr;

   uint32_t physical_count = 1;
   CHECK_VK(vkEnumeratePhysicalDevices(instance, &physical_count, &physical));
   if (!physical_count)
      goto fail;

   if (!has_device_extension(vkEnumerateDeviceExtensionProperties, physical,
                             VK_KHR_EXTERNAL_MEMORY_FD_EXTENSION_NAME) ||
       !has_device_extension(vkEnumerateDeviceExtensionProperties, physical,
                             VK_EXT_EXTERNAL_MEMORY_DMA_BUF_EXTENSION_NAME)) {
      fprintf(stderr, "required external-memory fd/dma-buf extensions unavailable\n");
      goto fail;
   }

   VkPhysicalDeviceProperties physical_props;
   vkGetPhysicalDeviceProperties(physical, &physical_props);
   printf("LIMEN_VENUS_SHARED_BLOB_DEVICE:%s\n", physical_props.deviceName);

   uint32_t queue_count = 0;
   vkGetPhysicalDeviceQueueFamilyProperties(physical, &queue_count, NULL);
   VkQueueFamilyProperties *queues = calloc(queue_count, sizeof(*queues));
   if (!queues)
      goto fail;
   vkGetPhysicalDeviceQueueFamilyProperties(physical, &queue_count, queues);
   uint32_t queue_family = UINT32_MAX;
   for (uint32_t i = 0; i < queue_count; i++) {
      if (queues[i].queueFlags & VK_QUEUE_TRANSFER_BIT) {
         queue_family = i;
         break;
      }
   }
   free(queues);
   if (queue_family == UINT32_MAX)
      goto fail;

   const float priority = 1.0f;
   const VkDeviceQueueCreateInfo queue_info = {
      .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
      .queueFamilyIndex = queue_family,
      .queueCount = 1,
      .pQueuePriorities = &priority,
   };
   const char *device_extensions[] = {
      VK_KHR_EXTERNAL_MEMORY_FD_EXTENSION_NAME,
      VK_EXT_EXTERNAL_MEMORY_DMA_BUF_EXTENSION_NAME,
   };
   const VkDeviceCreateInfo device_info = {
      .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
      .queueCreateInfoCount = 1,
      .pQueueCreateInfos = &queue_info,
      .enabledExtensionCount =
         (uint32_t)(sizeof(device_extensions) / sizeof(device_extensions[0])),
      .ppEnabledExtensionNames = device_extensions,
   };
   CHECK_VK(vkCreateDevice(physical, &device_info, NULL, &device));

   LOAD_DEVICE(vkDestroyDevice);
   LOAD_DEVICE(vkGetDeviceQueue);
   LOAD_DEVICE(vkCreateBuffer);
   LOAD_DEVICE(vkDestroyBuffer);
   LOAD_DEVICE(vkGetBufferMemoryRequirements);
   LOAD_DEVICE(vkAllocateMemory);
   LOAD_DEVICE(vkFreeMemory);
   LOAD_DEVICE(vkBindBufferMemory);
   LOAD_DEVICE(vkMapMemory);
   LOAD_DEVICE(vkUnmapMemory);
   LOAD_DEVICE(vkFlushMappedMemoryRanges);
   LOAD_DEVICE(vkInvalidateMappedMemoryRanges);
   LOAD_DEVICE(vkCreateCommandPool);
   LOAD_DEVICE(vkDestroyCommandPool);
   LOAD_DEVICE(vkAllocateCommandBuffers);
   LOAD_DEVICE(vkBeginCommandBuffer);
   LOAD_DEVICE(vkCmdCopyBuffer);
   LOAD_DEVICE(vkCmdPipelineBarrier);
   LOAD_DEVICE(vkEndCommandBuffer);
   LOAD_DEVICE(vkQueueSubmit);
   LOAD_DEVICE(vkQueueWaitIdle);

   VkQueue queue = VK_NULL_HANDLE;
   vkGetDeviceQueue(device, queue_family, 0, &queue);

   const VkBufferCreateInfo upload_info = {
      .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
      .size = BUFFER_BYTES,
      .usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
      .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
   };
   const VkExternalMemoryBufferCreateInfo external_buffer_info = {
      .sType = VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_BUFFER_CREATE_INFO,
      .handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
   };
   const VkBufferCreateInfo device_buffer_info = {
      .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
      .pNext = &external_buffer_info,
      .size = BUFFER_BYTES,
      .usage = VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT,
      .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
   };
   const VkBufferCreateInfo readback_info = {
      .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
      .size = BUFFER_BYTES,
      .usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT,
      .sharingMode = VK_SHARING_MODE_EXCLUSIVE,
   };
   CHECK_VK(vkCreateBuffer(device, &upload_info, NULL, &upload));
   CHECK_VK(vkCreateBuffer(device, &device_buffer_info, NULL, &device_buffer));
   CHECK_VK(vkCreateBuffer(device, &readback_info, NULL, &readback));

   VkMemoryRequirements upload_req, device_req, readback_req;
   vkGetBufferMemoryRequirements(device, upload, &upload_req);
   vkGetBufferMemoryRequirements(device, device_buffer, &device_req);
   vkGetBufferMemoryRequirements(device, readback, &readback_req);

   VkPhysicalDeviceMemoryProperties mem_props;
   vkGetPhysicalDeviceMemoryProperties(physical, &mem_props);
   uint32_t upload_type = find_memory_type(
      &mem_props, upload_req.memoryTypeBits, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT, 0);
   uint32_t readback_type = find_memory_type(
      &mem_props, readback_req.memoryTypeBits, VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT, 0);
   uint32_t device_type = find_memory_type(
      &mem_props, device_req.memoryTypeBits, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
      VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT);
   if (upload_type == UINT32_MAX || readback_type == UINT32_MAX ||
       device_type == UINT32_MAX) {
      fprintf(stderr,
              "required memory types unavailable: upload=%u device=%u readback=%u\n",
              upload_type, device_type, readback_type);
      goto fail;
   }

   const VkMemoryPropertyFlags upload_flags = mem_props.memoryTypes[upload_type].propertyFlags;
   const VkMemoryPropertyFlags device_flags = mem_props.memoryTypes[device_type].propertyFlags;
   const VkMemoryPropertyFlags readback_flags = mem_props.memoryTypes[readback_type].propertyFlags;
   printf("LIMEN_VENUS_SHARED_BLOB_MEMORY:upload=%u/0x%x device=%u/0x%x readback=%u/0x%x\n",
          upload_type, upload_flags, device_type, device_flags, readback_type,
          readback_flags);

   const VkMemoryAllocateInfo upload_alloc = {
      .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
      .allocationSize = upload_req.size,
      .memoryTypeIndex = upload_type,
   };
   const VkExportMemoryAllocateInfo export_info = {
      .sType = VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO,
      .handleTypes = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
   };
   const VkMemoryAllocateInfo device_alloc = {
      .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
      .pNext = &export_info,
      .allocationSize = device_req.size,
      .memoryTypeIndex = device_type,
   };
   const VkMemoryAllocateInfo readback_alloc = {
      .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
      .allocationSize = readback_req.size,
      .memoryTypeIndex = readback_type,
   };
   CHECK_VK(vkAllocateMemory(device, &upload_alloc, NULL, &upload_memory));
   printf("LIMEN_VENUS_SHARED_BLOB_DEVICE_ALLOCATE_BEGIN:type=%u bytes=%" PRIu64 "\n",
          device_type, (uint64_t)device_req.size);
   CHECK_VK(vkAllocateMemory(device, &device_alloc, NULL, &device_memory));
   printf("LIMEN_VENUS_SHARED_BLOB_DEVICE_ALLOCATE_OK\n");
   CHECK_VK(vkAllocateMemory(device, &readback_alloc, NULL, &readback_memory));

   CHECK_VK(vkBindBufferMemory(device, upload, upload_memory, 0));
   CHECK_VK(vkBindBufferMemory(device, device_buffer, device_memory, 0));
   CHECK_VK(vkBindBufferMemory(device, readback, readback_memory, 0));

   CHECK_VK(vkMapMemory(device, upload_memory, 0, BUFFER_BYTES, 0, &upload_map));
   fill_pattern(upload_map);
   if (!(upload_flags & VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)) {
      const VkMappedMemoryRange range = {
         .sType = VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE,
         .memory = upload_memory,
         .offset = 0,
         .size = VK_WHOLE_SIZE,
      };
      CHECK_VK(vkFlushMappedMemoryRanges(device, 1, &range));
   }

   CHECK_VK(vkMapMemory(device, readback_memory, 0, BUFFER_BYTES, 0, &readback_map));
   memset(readback_map, 0, BUFFER_BYTES);
   if (!(readback_flags & VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)) {
      const VkMappedMemoryRange range = {
         .sType = VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE,
         .memory = readback_memory,
         .offset = 0,
         .size = VK_WHOLE_SIZE,
      };
      CHECK_VK(vkFlushMappedMemoryRanges(device, 1, &range));
   }

   const VkCommandPoolCreateInfo pool_info = {
      .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
      .queueFamilyIndex = queue_family,
   };
   CHECK_VK(vkCreateCommandPool(device, &pool_info, NULL, &command_pool));
   const VkCommandBufferAllocateInfo cmd_alloc = {
      .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
      .commandPool = command_pool,
      .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
      .commandBufferCount = 1,
   };
   VkCommandBuffer cmd = VK_NULL_HANDLE;
   CHECK_VK(vkAllocateCommandBuffers(device, &cmd_alloc, &cmd));
   const VkCommandBufferBeginInfo begin = {
      .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
      .flags = VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
   };
   CHECK_VK(vkBeginCommandBuffer(cmd, &begin));
   const VkBufferCopy copy = {.size = BUFFER_BYTES};
   vkCmdCopyBuffer(cmd, upload, device_buffer, 1, &copy);
   const VkBufferMemoryBarrier barrier = {
      .sType = VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER,
      .srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
      .dstAccessMask = VK_ACCESS_TRANSFER_READ_BIT,
      .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
      .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
      .buffer = device_buffer,
      .offset = 0,
      .size = VK_WHOLE_SIZE,
   };
   vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TRANSFER_BIT,
                        VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, NULL, 1, &barrier,
                        0, NULL);
   vkCmdCopyBuffer(cmd, device_buffer, readback, 1, &copy);
   CHECK_VK(vkEndCommandBuffer(cmd));
   const VkSubmitInfo submit = {
      .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
      .commandBufferCount = 1,
      .pCommandBuffers = &cmd,
   };
   CHECK_VK(vkQueueSubmit(queue, 1, &submit, VK_NULL_HANDLE));
   CHECK_VK(vkQueueWaitIdle(queue));

   if (!(readback_flags & VK_MEMORY_PROPERTY_HOST_COHERENT_BIT)) {
      const VkMappedMemoryRange range = {
         .sType = VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE,
         .memory = readback_memory,
         .offset = 0,
         .size = VK_WHOLE_SIZE,
      };
      CHECK_VK(vkInvalidateMappedMemoryRanges(device, 1, &range));
   }

   uint32_t expected[WORD_COUNT];
   fill_pattern(expected);
   if (memcmp(readback_map, expected, BUFFER_BYTES) != 0) {
      const uint32_t *actual = readback_map;
      for (uint32_t i = 0; i < WORD_COUNT; i++) {
         if (actual[i] != expected[i]) {
            fprintf(stderr, "word %u: got 0x%08x expected 0x%08x\n", i,
                    actual[i], expected[i]);
            break;
         }
      }
      goto fail;
   }
   printf("LIMEN_VENUS_SHARED_BLOB_OK:bytes=%u fnv64=%016" PRIx64 "\n",
          BUFFER_BYTES, hash_bytes(readback_map, BUFFER_BYTES));
   status = 0;

fail:
   if (device != VK_NULL_HANDLE) {
      if (readback_map && vkUnmapMemory)
         vkUnmapMemory(device, readback_memory);
      if (upload_map && vkUnmapMemory)
         vkUnmapMemory(device, upload_memory);
      if (command_pool && vkDestroyCommandPool)
         vkDestroyCommandPool(device, command_pool, NULL);
      if (readback && vkDestroyBuffer)
         vkDestroyBuffer(device, readback, NULL);
      if (device_buffer && vkDestroyBuffer)
         vkDestroyBuffer(device, device_buffer, NULL);
      if (upload && vkDestroyBuffer)
         vkDestroyBuffer(device, upload, NULL);
      if (readback_memory && vkFreeMemory)
         vkFreeMemory(device, readback_memory, NULL);
      if (device_memory && vkFreeMemory)
         vkFreeMemory(device, device_memory, NULL);
      if (upload_memory && vkFreeMemory)
         vkFreeMemory(device, upload_memory, NULL);
      if (vkDestroyDevice)
         vkDestroyDevice(device, NULL);
   }
   if (instance && vkDestroyInstance)
      vkDestroyInstance(instance, NULL);
   if (loader)
      dlclose(loader);
   return status;
}
