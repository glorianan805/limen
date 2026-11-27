/* SPDX-License-Identifier: MIT. Assisted-by: LLM. CPU-only request controls. */
#include <vulkan/vulkan.h>
#include "limen_host_compilation_policy.h"
#include <assert.h>

static int scenario;

static void VKAPI_CALL unused_entrypoint(void) {}

static VkBool32 VKAPI_CALL
debug_message(VkDebugUtilsMessageSeverityFlagBitsEXT severity,
              VkDebugUtilsMessageTypeFlagsEXT types,
              const VkDebugUtilsMessengerCallbackDataEXT *data, void *user)
{
   (void)severity; (void)types; (void)data; (void)user;
   return VK_FALSE;
}

static PFN_vkVoidFunction VKAPI_CALL
get_proc(VkInstance instance, const char *name)
{
   assert(instance == VK_NULL_HANDLE);
   assert(!strcmp(name, "vkGetMoltenVKConfigurationMVK"));
   return scenario == 1 ? NULL : unused_entrypoint;
}

static VkResult VKAPI_CALL
extensions(const char *layer, uint32_t *count, VkExtensionProperties *properties)
{
   assert(!layer);
   if (scenario == 2) return VK_ERROR_OUT_OF_HOST_MEMORY;
   if (!properties) {
      *count = scenario == 3 ? 4097 : 1;
      return VK_SUCCESS;
   }
   assert(*count == 1);
   if (scenario == 4) return VK_INCOMPLETE;
   memset(properties, 0, sizeof(*properties));
   strcpy(properties[0].extensionName, scenario == 5 ? "VK_NOT_layer_settings" :
          VK_EXT_LAYER_SETTINGS_EXTENSION_NAME);
   return VK_SUCCESS;
}

int main(int argc, char **argv)
{
   assert(argc == 2);
   scenario = atoi(argv[1]);
   if (!limen_apply_host_compilation_policy("cpu-mvk")) return 10;
   VkDebugUtilsMessengerCreateInfoEXT previous = {
      .sType = VK_STRUCTURE_TYPE_DEBUG_UTILS_MESSENGER_CREATE_INFO_EXT,
      .messageSeverity = VK_DEBUG_UTILS_MESSAGE_SEVERITY_WARNING_BIT_EXT,
      .messageType = VK_DEBUG_UTILS_MESSAGE_TYPE_GENERAL_BIT_EXT,
      .pfnUserCallback = debug_message,
   };
   const char *names[2] = { VK_EXT_DEBUG_UTILS_EXTENSION_NAME, NULL };
   VkInstanceCreateInfo info = {
      .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
      .pNext = &previous,
      .enabledExtensionCount = 1,
      .ppEnabledExtensionNames = names,
   };
   if (scenario == 6) previous.sType = VK_STRUCTURE_TYPE_LAYER_SETTINGS_CREATE_INFO_EXT;
   if (scenario == 7) names[0] = VK_EXT_LAYER_SETTINGS_EXTENSION_NAME;
   const uint32_t capacity = scenario == 8 ? 1 : 2;
   struct limen_mvk_compilation_settings storage;
   memset(&storage, 0, sizeof(storage));
   VkResult result = limen_prepare_mvk_compilation_settings(
      get_proc, extensions, &info, names, capacity, &storage);
   printf("result=%d\n", result);
   if (result != VK_SUCCESS) {
      assert(info.pNext == &previous && info.enabledExtensionCount == 1);
      return 0;
   }
   if (scenario == 1) {
      assert(info.pNext == &previous && info.enabledExtensionCount == 1);
      puts("unchanged=1");
      return 0;
   }
   assert(info.pNext == &storage.create_info);
   assert(storage.create_info.pNext == &previous);
   assert(storage.create_info.sType == VK_STRUCTURE_TYPE_LAYER_SETTINGS_CREATE_INFO_EXT);
   assert(storage.create_info.settingCount == 1);
   assert(storage.create_info.pSettings == &storage.setting);
   assert(!strcmp(storage.setting.pLayerName, "MoltenVK"));
   assert(!strcmp(storage.setting.pSettingName,
                  "MVK_CONFIG_SHOULD_MAXIMIZE_CONCURRENT_COMPILATION"));
   assert(storage.setting.type == VK_LAYER_SETTING_TYPE_BOOL32_EXT);
   assert(storage.setting.valueCount == 1 && storage.setting.pValues == &storage.maximize);
   assert(storage.maximize == VK_FALSE || storage.maximize == VK_TRUE);
   assert(!strcmp(names[info.enabledExtensionCount - 1], VK_EXT_LAYER_SETTINGS_EXTENSION_NAME));
   printf("requested=%u\nextensions=%u\n", storage.maximize, info.enabledExtensionCount);
   return 0;
}
