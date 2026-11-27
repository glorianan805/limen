/* SPDX-License-Identifier: MIT. Assisted-by: LLM. */
#ifndef LIMEN_HOST_COMPILATION_POLICY_H
#define LIMEN_HOST_COMPILATION_POLICY_H

#include "limen_compilation_policy.h"

/* Per-app preparation must not enable a backend API disabled by the host
 * catalogue. Keep its original ceiling when a context applies policy twice.
 * Pipeline futures still schedule synchronous Metal calls on their workers. */
static bool
limen_apply_host_compilation_policy(const char *name)
{
   static int metal_async_allowed = -1;
   if (metal_async_allowed < 0) {
      const char *mode = getenv("LIMEN_KK_METAL_ASYNC");
      metal_async_allowed = mode && !strcmp(mode, "1");
   }
   if (!limen_apply_compilation_policy(name)) return false;
   /* A damage-tracking compositor never redraws a skipped region, so the
    * desktop stays black until something repaints it. Always draw there. */
   static const char *desktop[] = {"labwc", "Xwayland"};
   for (unsigned i = 0; i < sizeof(desktop)/sizeof(desktop[0]); i++)
      if (name && !strcmp(name, desktop[i])) {
         setenv("LIMEN_KK_DRAW_SKIP", "off", 1);
         fprintf(stderr, "LIMEN_COMPILATION_POLICY:application=%s draw_skip=off reason=desktop\n", name);
      }
   if (!metal_async_allowed) setenv("LIMEN_KK_METAL_ASYNC", "0", 1);
   const char *effective = getenv("LIMEN_KK_METAL_ASYNC");
   fprintf(stderr, "LIMEN_COMPILATION_BACKEND:metal_async=%s ceiling=%d\n",
           effective ? effective : "0", metal_async_allowed);
   return true;
}

#ifdef VK_EXT_layer_settings
/* MoltenVK can cache its environment during driver enumeration, before the
 * application's policy arrives. Instance settings override that cached value.
 * Storage belongs to the caller and must live through vkCreateInstance. */
struct limen_mvk_compilation_settings {
   VkBool32 maximize;
   VkLayerSettingEXT setting;
   VkLayerSettingsCreateInfoEXT create_info;
};

static VkResult
limen_prepare_mvk_compilation_settings(
   PFN_vkGetInstanceProcAddr get_proc,
   PFN_vkEnumerateInstanceExtensionProperties enumerate_extensions,
   VkInstanceCreateInfo *create_info, const char **extension_names,
   uint32_t extension_capacity, struct limen_mvk_compilation_settings *storage)
{
   /* Probe the selected driver's private entrypoint, not another installed
    * driver or an inherited lane hint. Other Vulkan drivers are unchanged. */
   if (!get_proc || !enumerate_extensions)
      return VK_ERROR_INITIALIZATION_FAILED;
   if (!get_proc(VK_NULL_HANDLE, "vkGetMoltenVKConfigurationMVK"))
      return VK_SUCCESS;

   const char *mode = getenv("LIMEN_KK_MAXIMIZE_COMPILATION");
   if (!mode) mode = getenv("MVK_CONFIG_SHOULD_MAXIMIZE_CONCURRENT_COMPILATION");
   if (!mode) mode = "0"; /* MoltenVK's own default outside Limen's catalogue. */
   if (strcmp(mode, "0") && strcmp(mode, "1"))
      return VK_ERROR_INITIALIZATION_FAILED;

   for (const VkBaseInStructure *next = create_info->pNext; next; next = next->pNext)
      if (next->sType == VK_STRUCTURE_TYPE_LAYER_SETTINGS_CREATE_INFO_EXT)
         return VK_ERROR_INITIALIZATION_FAILED;

   uint32_t count = 0;
   VkResult result = enumerate_extensions(NULL, &count, NULL);
   if (result != VK_SUCCESS)
      return result == VK_INCOMPLETE ? VK_ERROR_INITIALIZATION_FAILED : result;
   if (count > 4096) return VK_ERROR_INITIALIZATION_FAILED;
   const uint32_t allocated = count;
   VkExtensionProperties *properties = count ? calloc(count, sizeof(*properties)) : NULL;
   if (count && !properties) return VK_ERROR_OUT_OF_HOST_MEMORY;
   if (count) result = enumerate_extensions(NULL, &count, properties);
   bool supported = false;
   if (result == VK_SUCCESS && count > allocated)
      result = VK_ERROR_INITIALIZATION_FAILED;
   if (result == VK_SUCCESS) {
      for (uint32_t i = 0; i < count; i++)
         if (!strncmp(properties[i].extensionName, VK_EXT_LAYER_SETTINGS_EXTENSION_NAME,
                      VK_MAX_EXTENSION_NAME_SIZE)) supported = true;
   }
   free(properties);
   if (result != VK_SUCCESS)
      return result == VK_INCOMPLETE ? VK_ERROR_INITIALIZATION_FAILED : result;
   if (!supported) return VK_ERROR_EXTENSION_NOT_PRESENT;

   if (create_info->ppEnabledExtensionNames != extension_names ||
       create_info->enabledExtensionCount > extension_capacity)
      return VK_ERROR_INITIALIZATION_FAILED;
   bool enabled = false;
   for (uint32_t i = 0; i < create_info->enabledExtensionCount; i++)
      if (!strcmp(extension_names[i], VK_EXT_LAYER_SETTINGS_EXTENSION_NAME)) enabled = true;
   if (!enabled && create_info->enabledExtensionCount == extension_capacity)
      return VK_ERROR_INITIALIZATION_FAILED;

   storage->maximize = !strcmp(mode, "1");
   storage->setting = (VkLayerSettingEXT){
      .pLayerName = "MoltenVK",
      .pSettingName = "MVK_CONFIG_SHOULD_MAXIMIZE_CONCURRENT_COMPILATION",
      .type = VK_LAYER_SETTING_TYPE_BOOL32_EXT,
      .valueCount = 1,
      .pValues = &storage->maximize,
   };
   storage->create_info = (VkLayerSettingsCreateInfoEXT){
      .sType = VK_STRUCTURE_TYPE_LAYER_SETTINGS_CREATE_INFO_EXT,
      .pNext = create_info->pNext,
      .settingCount = 1,
      .pSettings = &storage->setting,
   };
   if (!enabled)
      extension_names[create_info->enabledExtensionCount++] = VK_EXT_LAYER_SETTINGS_EXTENSION_NAME;
   create_info->pNext = &storage->create_info;
   fprintf(stderr, "LIMEN_COMPILATION_BACKEND:driver=moltenvk requested_maximize_compilation=%u source=instance-settings\n",
           storage->maximize);
   return VK_SUCCESS;
}
#endif
#endif
