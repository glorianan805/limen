#ifndef LIMEN_MSC_TEST_FEATURES_H
#define LIMEN_MSC_TEST_FEATURES_H
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <vulkan/vulkan.h>

static inline void
limen_msc_test_features(VkPhysicalDeviceFeatures2 *features,
                        VkPhysicalDeviceVulkan11Features *f11,
                        VkPhysicalDeviceVulkan12Features *f12,
                        VkPhysicalDeviceVulkan13Features *f13)
{
   const char *value = getenv("LIMEN_TEST_MINIMAL_FEATURES");
   bool minimal = value && !strcmp(value, "1");
   if (minimal) {
      VkPhysicalDeviceFeatures available = features->features;
      VkPhysicalDeviceVulkan12Features available12 = *f12;
      features->features = (VkPhysicalDeviceFeatures){
         .robustBufferAccess = available.robustBufferAccess,
         .shaderStorageBufferArrayDynamicIndexing = available.shaderStorageBufferArrayDynamicIndexing,
      };
      *f13 = (VkPhysicalDeviceVulkan13Features){.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES};
      *f12 = (VkPhysicalDeviceVulkan12Features){
         .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES, .pNext = f13,
         .descriptorBindingPartiallyBound = available12.descriptorBindingPartiallyBound,
         .runtimeDescriptorArray = available12.runtimeDescriptorArray,
         .bufferDeviceAddress = available12.bufferDeviceAddress,
      };
      *f11 = (VkPhysicalDeviceVulkan11Features){
         .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES, .pNext = f12,
      };
   }
   fprintf(stderr, "LIMEN_MSC_TEST_FEATURES profile=%s robustBufferAccess=%u "
           "shaderStorageBufferArrayDynamicIndexing=%u descriptorBindingPartiallyBound=%u "
           "runtimeDescriptorArray=%u bufferDeviceAddress=%u sparseBinding=%u\n",
           minimal ? "minimal-buffer-output" : "all-available",
           features->features.robustBufferAccess, features->features.shaderStorageBufferArrayDynamicIndexing,
           f12->descriptorBindingPartiallyBound, f12->runtimeDescriptorArray,
           f12->bufferDeviceAddress, features->features.sparseBinding);

   /* Enumerate every enabled VkBool32 in the exact device feature chain. */
   fprintf(stderr, "LIMEN_MSC_TEST_FEATURE_BITS group=core");
   fprintf(stderr, " robustBufferAccess=%u", features->features.robustBufferAccess);
   fprintf(stderr, " fullDrawIndexUint32=%u", features->features.fullDrawIndexUint32);
   fprintf(stderr, " imageCubeArray=%u", features->features.imageCubeArray);
   fprintf(stderr, " independentBlend=%u", features->features.independentBlend);
   fprintf(stderr, " geometryShader=%u", features->features.geometryShader);
   fprintf(stderr, " tessellationShader=%u", features->features.tessellationShader);
   fprintf(stderr, " sampleRateShading=%u", features->features.sampleRateShading);
   fprintf(stderr, " dualSrcBlend=%u", features->features.dualSrcBlend);
   fprintf(stderr, " logicOp=%u", features->features.logicOp);
   fprintf(stderr, " multiDrawIndirect=%u", features->features.multiDrawIndirect);
   fprintf(stderr, " drawIndirectFirstInstance=%u", features->features.drawIndirectFirstInstance);
   fprintf(stderr, " depthClamp=%u", features->features.depthClamp);
   fprintf(stderr, " depthBiasClamp=%u", features->features.depthBiasClamp);
   fprintf(stderr, " fillModeNonSolid=%u", features->features.fillModeNonSolid);
   fprintf(stderr, " depthBounds=%u", features->features.depthBounds);
   fprintf(stderr, " wideLines=%u", features->features.wideLines);
   fprintf(stderr, " largePoints=%u", features->features.largePoints);
   fprintf(stderr, " alphaToOne=%u", features->features.alphaToOne);
   fprintf(stderr, " multiViewport=%u", features->features.multiViewport);
   fprintf(stderr, " samplerAnisotropy=%u", features->features.samplerAnisotropy);
   fprintf(stderr, " textureCompressionETC2=%u", features->features.textureCompressionETC2);
   fprintf(stderr, " textureCompressionASTC_LDR=%u", features->features.textureCompressionASTC_LDR);
   fprintf(stderr, " textureCompressionBC=%u", features->features.textureCompressionBC);
   fprintf(stderr, " occlusionQueryPrecise=%u", features->features.occlusionQueryPrecise);
   fprintf(stderr, " pipelineStatisticsQuery=%u", features->features.pipelineStatisticsQuery);
   fprintf(stderr, " vertexPipelineStoresAndAtomics=%u", features->features.vertexPipelineStoresAndAtomics);
   fprintf(stderr, " fragmentStoresAndAtomics=%u", features->features.fragmentStoresAndAtomics);
   fprintf(stderr, " shaderTessellationAndGeometryPointSize=%u", features->features.shaderTessellationAndGeometryPointSize);
   fprintf(stderr, " shaderImageGatherExtended=%u", features->features.shaderImageGatherExtended);
   fprintf(stderr, " shaderStorageImageExtendedFormats=%u", features->features.shaderStorageImageExtendedFormats);
   fprintf(stderr, " shaderStorageImageMultisample=%u", features->features.shaderStorageImageMultisample);
   fprintf(stderr, " shaderStorageImageReadWithoutFormat=%u", features->features.shaderStorageImageReadWithoutFormat);
   fprintf(stderr, " shaderStorageImageWriteWithoutFormat=%u", features->features.shaderStorageImageWriteWithoutFormat);
   fprintf(stderr, " shaderUniformBufferArrayDynamicIndexing=%u", features->features.shaderUniformBufferArrayDynamicIndexing);
   fprintf(stderr, " shaderSampledImageArrayDynamicIndexing=%u", features->features.shaderSampledImageArrayDynamicIndexing);
   fprintf(stderr, " shaderStorageBufferArrayDynamicIndexing=%u", features->features.shaderStorageBufferArrayDynamicIndexing);
   fprintf(stderr, " shaderStorageImageArrayDynamicIndexing=%u", features->features.shaderStorageImageArrayDynamicIndexing);
   fprintf(stderr, " shaderClipDistance=%u", features->features.shaderClipDistance);
   fprintf(stderr, " shaderCullDistance=%u", features->features.shaderCullDistance);
   fprintf(stderr, " shaderFloat64=%u", features->features.shaderFloat64);
   fprintf(stderr, " shaderInt64=%u", features->features.shaderInt64);
   fprintf(stderr, " shaderInt16=%u", features->features.shaderInt16);
   fprintf(stderr, " shaderResourceResidency=%u", features->features.shaderResourceResidency);
   fprintf(stderr, " shaderResourceMinLod=%u", features->features.shaderResourceMinLod);
   fprintf(stderr, " sparseBinding=%u", features->features.sparseBinding);
   fprintf(stderr, " sparseResidencyBuffer=%u", features->features.sparseResidencyBuffer);
   fprintf(stderr, " sparseResidencyImage2D=%u", features->features.sparseResidencyImage2D);
   fprintf(stderr, " sparseResidencyImage3D=%u", features->features.sparseResidencyImage3D);
   fprintf(stderr, " sparseResidency2Samples=%u", features->features.sparseResidency2Samples);
   fprintf(stderr, " sparseResidency4Samples=%u", features->features.sparseResidency4Samples);
   fprintf(stderr, " sparseResidency8Samples=%u", features->features.sparseResidency8Samples);
   fprintf(stderr, " sparseResidency16Samples=%u", features->features.sparseResidency16Samples);
   fprintf(stderr, " sparseResidencyAliased=%u", features->features.sparseResidencyAliased);
   fprintf(stderr, " variableMultisampleRate=%u", features->features.variableMultisampleRate);
   fprintf(stderr, " inheritedQueries=%u", features->features.inheritedQueries);
   fputc('\n', stderr);
   fprintf(stderr, "LIMEN_MSC_TEST_FEATURE_BITS group=vulkan11");
   fprintf(stderr, " storageBuffer16BitAccess=%u", f11->storageBuffer16BitAccess);
   fprintf(stderr, " uniformAndStorageBuffer16BitAccess=%u", f11->uniformAndStorageBuffer16BitAccess);
   fprintf(stderr, " storagePushConstant16=%u", f11->storagePushConstant16);
   fprintf(stderr, " storageInputOutput16=%u", f11->storageInputOutput16);
   fprintf(stderr, " multiview=%u", f11->multiview);
   fprintf(stderr, " multiviewGeometryShader=%u", f11->multiviewGeometryShader);
   fprintf(stderr, " multiviewTessellationShader=%u", f11->multiviewTessellationShader);
   fprintf(stderr, " variablePointersStorageBuffer=%u", f11->variablePointersStorageBuffer);
   fprintf(stderr, " variablePointers=%u", f11->variablePointers);
   fprintf(stderr, " protectedMemory=%u", f11->protectedMemory);
   fprintf(stderr, " samplerYcbcrConversion=%u", f11->samplerYcbcrConversion);
   fprintf(stderr, " shaderDrawParameters=%u", f11->shaderDrawParameters);
   fputc('\n', stderr);
   fprintf(stderr, "LIMEN_MSC_TEST_FEATURE_BITS group=vulkan12");
   fprintf(stderr, " samplerMirrorClampToEdge=%u", f12->samplerMirrorClampToEdge);
   fprintf(stderr, " drawIndirectCount=%u", f12->drawIndirectCount);
   fprintf(stderr, " storageBuffer8BitAccess=%u", f12->storageBuffer8BitAccess);
   fprintf(stderr, " uniformAndStorageBuffer8BitAccess=%u", f12->uniformAndStorageBuffer8BitAccess);
   fprintf(stderr, " storagePushConstant8=%u", f12->storagePushConstant8);
   fprintf(stderr, " shaderBufferInt64Atomics=%u", f12->shaderBufferInt64Atomics);
   fprintf(stderr, " shaderSharedInt64Atomics=%u", f12->shaderSharedInt64Atomics);
   fprintf(stderr, " shaderFloat16=%u", f12->shaderFloat16);
   fprintf(stderr, " shaderInt8=%u", f12->shaderInt8);
   fprintf(stderr, " descriptorIndexing=%u", f12->descriptorIndexing);
   fprintf(stderr, " shaderInputAttachmentArrayDynamicIndexing=%u", f12->shaderInputAttachmentArrayDynamicIndexing);
   fprintf(stderr, " shaderUniformTexelBufferArrayDynamicIndexing=%u", f12->shaderUniformTexelBufferArrayDynamicIndexing);
   fprintf(stderr, " shaderStorageTexelBufferArrayDynamicIndexing=%u", f12->shaderStorageTexelBufferArrayDynamicIndexing);
   fprintf(stderr, " shaderUniformBufferArrayNonUniformIndexing=%u", f12->shaderUniformBufferArrayNonUniformIndexing);
   fprintf(stderr, " shaderSampledImageArrayNonUniformIndexing=%u", f12->shaderSampledImageArrayNonUniformIndexing);
   fprintf(stderr, " shaderStorageBufferArrayNonUniformIndexing=%u", f12->shaderStorageBufferArrayNonUniformIndexing);
   fprintf(stderr, " shaderStorageImageArrayNonUniformIndexing=%u", f12->shaderStorageImageArrayNonUniformIndexing);
   fprintf(stderr, " shaderInputAttachmentArrayNonUniformIndexing=%u", f12->shaderInputAttachmentArrayNonUniformIndexing);
   fprintf(stderr, " shaderUniformTexelBufferArrayNonUniformIndexing=%u", f12->shaderUniformTexelBufferArrayNonUniformIndexing);
   fprintf(stderr, " shaderStorageTexelBufferArrayNonUniformIndexing=%u", f12->shaderStorageTexelBufferArrayNonUniformIndexing);
   fprintf(stderr, " descriptorBindingUniformBufferUpdateAfterBind=%u", f12->descriptorBindingUniformBufferUpdateAfterBind);
   fprintf(stderr, " descriptorBindingSampledImageUpdateAfterBind=%u", f12->descriptorBindingSampledImageUpdateAfterBind);
   fprintf(stderr, " descriptorBindingStorageImageUpdateAfterBind=%u", f12->descriptorBindingStorageImageUpdateAfterBind);
   fprintf(stderr, " descriptorBindingStorageBufferUpdateAfterBind=%u", f12->descriptorBindingStorageBufferUpdateAfterBind);
   fprintf(stderr, " descriptorBindingUniformTexelBufferUpdateAfterBind=%u", f12->descriptorBindingUniformTexelBufferUpdateAfterBind);
   fprintf(stderr, " descriptorBindingStorageTexelBufferUpdateAfterBind=%u", f12->descriptorBindingStorageTexelBufferUpdateAfterBind);
   fprintf(stderr, " descriptorBindingUpdateUnusedWhilePending=%u", f12->descriptorBindingUpdateUnusedWhilePending);
   fprintf(stderr, " descriptorBindingPartiallyBound=%u", f12->descriptorBindingPartiallyBound);
   fprintf(stderr, " descriptorBindingVariableDescriptorCount=%u", f12->descriptorBindingVariableDescriptorCount);
   fprintf(stderr, " runtimeDescriptorArray=%u", f12->runtimeDescriptorArray);
   fprintf(stderr, " samplerFilterMinmax=%u", f12->samplerFilterMinmax);
   fprintf(stderr, " scalarBlockLayout=%u", f12->scalarBlockLayout);
   fprintf(stderr, " imagelessFramebuffer=%u", f12->imagelessFramebuffer);
   fprintf(stderr, " uniformBufferStandardLayout=%u", f12->uniformBufferStandardLayout);
   fprintf(stderr, " shaderSubgroupExtendedTypes=%u", f12->shaderSubgroupExtendedTypes);
   fprintf(stderr, " separateDepthStencilLayouts=%u", f12->separateDepthStencilLayouts);
   fprintf(stderr, " hostQueryReset=%u", f12->hostQueryReset);
   fprintf(stderr, " timelineSemaphore=%u", f12->timelineSemaphore);
   fprintf(stderr, " bufferDeviceAddress=%u", f12->bufferDeviceAddress);
   fprintf(stderr, " bufferDeviceAddressCaptureReplay=%u", f12->bufferDeviceAddressCaptureReplay);
   fprintf(stderr, " bufferDeviceAddressMultiDevice=%u", f12->bufferDeviceAddressMultiDevice);
   fprintf(stderr, " vulkanMemoryModel=%u", f12->vulkanMemoryModel);
   fprintf(stderr, " vulkanMemoryModelDeviceScope=%u", f12->vulkanMemoryModelDeviceScope);
   fprintf(stderr, " vulkanMemoryModelAvailabilityVisibilityChains=%u", f12->vulkanMemoryModelAvailabilityVisibilityChains);
   fprintf(stderr, " shaderOutputViewportIndex=%u", f12->shaderOutputViewportIndex);
   fprintf(stderr, " shaderOutputLayer=%u", f12->shaderOutputLayer);
   fprintf(stderr, " subgroupBroadcastDynamicId=%u", f12->subgroupBroadcastDynamicId);
   fputc('\n', stderr);
   fprintf(stderr, "LIMEN_MSC_TEST_FEATURE_BITS group=vulkan13");
   fprintf(stderr, " robustImageAccess=%u", f13->robustImageAccess);
   fprintf(stderr, " inlineUniformBlock=%u", f13->inlineUniformBlock);
   fprintf(stderr, " descriptorBindingInlineUniformBlockUpdateAfterBind=%u", f13->descriptorBindingInlineUniformBlockUpdateAfterBind);
   fprintf(stderr, " pipelineCreationCacheControl=%u", f13->pipelineCreationCacheControl);
   fprintf(stderr, " privateData=%u", f13->privateData);
   fprintf(stderr, " shaderDemoteToHelperInvocation=%u", f13->shaderDemoteToHelperInvocation);
   fprintf(stderr, " shaderTerminateInvocation=%u", f13->shaderTerminateInvocation);
   fprintf(stderr, " subgroupSizeControl=%u", f13->subgroupSizeControl);
   fprintf(stderr, " computeFullSubgroups=%u", f13->computeFullSubgroups);
   fprintf(stderr, " synchronization2=%u", f13->synchronization2);
   fprintf(stderr, " textureCompressionASTC_HDR=%u", f13->textureCompressionASTC_HDR);
   fprintf(stderr, " shaderZeroInitializeWorkgroupMemory=%u", f13->shaderZeroInitializeWorkgroupMemory);
   fprintf(stderr, " dynamicRendering=%u", f13->dynamicRendering);
   fprintf(stderr, " shaderIntegerDotProduct=%u", f13->shaderIntegerDotProduct);
   fprintf(stderr, " maintenance4=%u", f13->maintenance4);
   fputc('\n', stderr);
}
#endif
