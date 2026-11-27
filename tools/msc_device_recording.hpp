// Opt-in device-bound Fossilize capture. Local Limen patch only.
// Assisted-by: LLM. SPDX-License-Identifier: MIT
#pragma once
#include "fossilize.hpp"
#include "vulkan/vulkan.h"
namespace Fossilize {
class LimenDeviceRecording {
public:
    static bool requested();
    LimenDeviceRecording(VkDevice device, PFN_vkGetDeviceProcAddr next,
                         const VkApplicationInfo *app, const void *features, bool allowed);
    ~LimenDeviceRecording();
    StateRecorder *recorder();
    void finish();
private:
    struct Impl;
    Impl *impl;
};
}
