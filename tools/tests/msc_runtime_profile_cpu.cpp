// CPU-only Vulkan query doubles for the generated runtime profile parser.
// This executable never loads a Vulkan loader or creates a GPU device.
// Assisted-by: LLM. SPDX-License-Identifier: MIT
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>
#include <cstdio>
#include <cstring>
#include <string>

static std::string mode;
static unsigned feature_queries;
static void VKAPI_CALL features(VkPhysicalDevice, VkPhysicalDeviceFeatures2 *out) {
    ++feature_queries;
#include "runtime_mock_features.inc"
    if (mode == "missing-core") out->features.robustBufferAccess = VK_FALSE;
    if (mode == "missing-chain") {
        for (auto *p = static_cast<VkBaseOutStructure *>(out->pNext); p; p = p->pNext) {
            if (p->sType == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ROBUSTNESS_2_FEATURES_EXT)
                reinterpret_cast<VkPhysicalDeviceRobustness2FeaturesEXT *>(p)->nullDescriptor = VK_FALSE;
        }
    }
}
static void VKAPI_CALL queues(VkPhysicalDevice, uint32_t *count, VkQueueFamilyProperties *props) {
    if (!props) { *count = 2; return; }
    for (unsigned i = 0; i < *count; ++i) {
        props[i] = {};
        props[i].queueCount = mode == "missing-queue" ? 1 : 8;
        props[i].queueFlags = VK_QUEUE_GRAPHICS_BIT | VK_QUEUE_COMPUTE_BIT;
    }
}
PFN_vkGetPhysicalDeviceFeatures2 vkGetPhysicalDeviceFeatures2 = features;
PFN_vkGetPhysicalDeviceQueueFamilyProperties vkGetPhysicalDeviceQueueFamilyProperties = queues;
#include "limen_runtime_profile.hpp"

int main(int argc, char **argv) {
    if (argc != 3) return 9;
    mode = argv[2];
    LimenRuntimeProfile profile;
    bool loaded = profile.load(argv[1]);
    bool accepted = loaded;
    if (loaded && mode != "parse") {
        std::vector<VkExtensionProperties> extensions;
        for (const char *name : profile.extensions()) {
            VkExtensionProperties prop = {};
            snprintf(prop.extensionName, sizeof(prop.extensionName), "%s", name);
            extensions.push_back(prop);
        }
        if (mode == "missing-extension") extensions.clear();
        accepted = profile.check(VK_NULL_HANDLE, extensions, profile.application_info().apiVersion);
        if (mode == "application") {
            auto app = profile.application_info();
            app.engineVersion += 1;
            accepted = profile.matches_application(&app);
        }
        if (mode == "missing-application") accepted = profile.matches_application(nullptr);
        if (mode == "application-identity") {
            auto app = profile.application_info();
            accepted = profile.matches_application(&app);
        }
        if (mode == "legacy-null-presence") {
            auto app = profile.application_info();
            app.pApplicationName = nullptr;
            app.pEngineName = nullptr;
            accepted = profile.matches_application(&app);
            // A later record cannot silently change the resolved presence.
            app.pEngineName = "";
            accepted = accepted && !profile.matches_application(&app);
        }
    }
    auto application = profile.application_info();
    float priority = loaded && profile.queues().size() > 1 ? profile.queues()[1].pQueuePriorities[1] : -1.0f;
    printf("{\"loaded\":%s,\"accepted\":%s,\"feature_queries\":%u,"
           "\"robust\":%u,\"geometry\":%u,\"null_descriptor\":%s,"
           "\"extensions\":%zu,\"queues\":%zu,\"second_priority\":%.9g,"
           "\"application_api\":%u,\"name_null\":%s,\"engine_null\":%s}\n",
           loaded ? "true" : "false", accepted ? "true" : "false", feature_queries,
           profile.features2.features.robustBufferAccess, profile.features2.features.geometryShader,
           profile.enabled("nullDescriptor") ? "true" : "false", profile.extensions().size(),
           profile.queues().size(), double(priority), application.apiVersion,
           application.pApplicationName ? "false" : "true",
           application.pEngineName ? "false" : "true");
    return accepted ? 0 : 1;
}
