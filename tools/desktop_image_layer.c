/* SPDX-License-Identifier: MIT
 * Diagnostic Vulkan layer for the allocation diagnostics allocation probe. No API mutation.
 * Build against pinned Vulkan-Headers; load explicitly, never ship in runtime.
 * Records attempted images too: failed allocations are part of the result.
 */
#include <vulkan/vk_layer.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <pthread.h>
#include <inttypes.h>

typedef struct {
    VkInstance handle;
    PFN_vkGetInstanceProcAddr gipa;
} Instance;
typedef struct {
    VkDevice handle;
    PFN_vkGetDeviceProcAddr gdpa;
    VkPhysicalDeviceMemoryProperties memory;
} Device;
static Instance instances[64];
static Device devices[64];
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static void *key(void *h) { return h ? *(void **)h : NULL; }
static Instance instance(VkInstance h) {
    Instance result = {0};
    pthread_mutex_lock(&lock);
    for (unsigned i = 0; i < 64; i++)
        if (instances[i].handle && key(instances[i].handle) == key(h)) result = instances[i];
    pthread_mutex_unlock(&lock);
    if (!result.handle) abort();
    return result;
}
static Device device(VkDevice h) {
    Device result = {0};
    pthread_mutex_lock(&lock);
    for (unsigned i = 0; i < 64; i++)
        if (devices[i].handle && key(devices[i].handle) == key(h)) result = devices[i];
    pthread_mutex_unlock(&lock);
    if (!result.handle) abort();
    return result;
}
VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetInstanceProcAddr(VkInstance, const char *);
VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetDeviceProcAddr(VkDevice, const char *);

static VKAPI_ATTR VkResult VKAPI_CALL create_instance(const VkInstanceCreateInfo *info,
        const VkAllocationCallbacks *allocator, VkInstance *out) {
    VkLayerInstanceCreateInfo *chain = (void *)info->pNext;
    while (chain && (chain->sType != VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO ||
                    chain->function != VK_LAYER_LINK_INFO)) chain = (void *)chain->pNext;
    if (!chain) return VK_ERROR_INITIALIZATION_FAILED;
    PFN_vkGetInstanceProcAddr next = chain->u.pLayerInfo->pfnNextGetInstanceProcAddr;
    PFN_vkCreateInstance create = (void *)next(NULL, "vkCreateInstance");
    chain->u.pLayerInfo = chain->u.pLayerInfo->pNext;
    VkResult result = create(info, allocator, out);
    if (result == VK_SUCCESS) {
        pthread_mutex_lock(&lock);
        unsigned i; for (i = 0; i < 64 && instances[i].handle; i++);
        if (i == 64) abort();
        instances[i] = (Instance){*out, next};
        pthread_mutex_unlock(&lock);
        fprintf(stderr, "DESKTOP_IMAGE_TRACE pid=%d instance=%p app=%s\n", getpid(), (void *)*out,
                info->pApplicationInfo && info->pApplicationInfo->pApplicationName ?
                info->pApplicationInfo->pApplicationName : "unknown");
    }
    return result;
}
static VKAPI_ATTR void VKAPI_CALL destroy_instance(VkInstance h, const VkAllocationCallbacks *a) {
    Instance ctx = instance(h);
    ((PFN_vkDestroyInstance)ctx.gipa(h, "vkDestroyInstance"))(h,a);
    pthread_mutex_lock(&lock);
    for (unsigned i = 0; i < 64; i++) if (instances[i].handle == h) instances[i].handle = NULL;
    pthread_mutex_unlock(&lock);
}
static VKAPI_ATTR VkResult VKAPI_CALL create_device(VkPhysicalDevice physical,
        const VkDeviceCreateInfo *info, const VkAllocationCallbacks *a, VkDevice *out) {
    VkLayerDeviceCreateInfo *chain = (void *)info->pNext;
    while (chain && (chain->sType != VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO ||
                    chain->function != VK_LAYER_LINK_INFO)) chain = (void *)chain->pNext;
    if (!chain) return VK_ERROR_INITIALIZATION_FAILED;
    PFN_vkGetInstanceProcAddr gipa = chain->u.pLayerInfo->pfnNextGetInstanceProcAddr;
    PFN_vkGetDeviceProcAddr gdpa = chain->u.pLayerInfo->pfnNextGetDeviceProcAddr;
    Instance ctx = instance((VkInstance)physical);
    PFN_vkCreateDevice create = (void *)gipa(ctx.handle,"vkCreateDevice");
    chain->u.pLayerInfo = chain->u.pLayerInfo->pNext;
    VkResult result = create(physical,info,a,out);
    if (result == VK_SUCCESS) {
        Device dev = {*out, gdpa, {0}};
        ((PFN_vkGetPhysicalDeviceMemoryProperties)gipa(ctx.handle,"vkGetPhysicalDeviceMemoryProperties"))(physical,&dev.memory);
        pthread_mutex_lock(&lock);
        unsigned i; for (i = 0; i < 64 && devices[i].handle; i++);
        if (i == 64) abort();
        devices[i] = dev;
        pthread_mutex_unlock(&lock);
    }
    return result;
}
static VKAPI_ATTR void VKAPI_CALL destroy_device(VkDevice h, const VkAllocationCallbacks *a) {
    Device d = device(h);
    ((PFN_vkDestroyDevice)d.gdpa(h,"vkDestroyDevice"))(h,a);
    pthread_mutex_lock(&lock);
    for (unsigned i=0;i<64;i++) if (devices[i].handle==h) devices[i].handle=NULL;
    pthread_mutex_unlock(&lock);
}
static VKAPI_ATTR void VKAPI_CALL format_properties2(VkPhysicalDevice h,
        VkFormat format, VkFormatProperties2 *out) {
    Instance ctx = instance((VkInstance)h);
    ((PFN_vkGetPhysicalDeviceFormatProperties2)ctx.gipa(ctx.handle,
        "vkGetPhysicalDeviceFormatProperties2"))(h, format, out);
    flockfile(stderr);
    fprintf(stderr, "DESKTOP_MODIFIER_TRACE pid=%d format=%d linear=0x%x optimal=0x%x",
        getpid(), format, out->formatProperties.linearTilingFeatures,
        out->formatProperties.optimalTilingFeatures);
    for (VkBaseOutStructure *p = out->pNext; p; p = p->pNext) {
        if (p->sType != VK_STRUCTURE_TYPE_DRM_FORMAT_MODIFIER_PROPERTIES_LIST_EXT) continue;
        VkDrmFormatModifierPropertiesListEXT *mods = (void *)p;
        if (!mods->pDrmFormatModifierProperties) continue;
        for (uint32_t i = 0; i < mods->drmFormatModifierCount; i++) {
            VkDrmFormatModifierPropertiesEXT *m = &mods->pDrmFormatModifierProperties[i];
            fprintf(stderr, " modifier=0x%" PRIx64 " features=0x%x planes=%u",
                m->drmFormatModifier, m->drmFormatModifierTilingFeatures,
                m->drmFormatModifierPlaneCount);
        }
    }
    fputc('\n', stderr);
    funlockfile(stderr);
}
static VKAPI_ATTR VkResult VKAPI_CALL image_format2(VkPhysicalDevice h,
        const VkPhysicalDeviceImageFormatInfo2 *info,VkImageFormatProperties2 *out) {
    Instance ctx=instance((VkInstance)h);
    VkResult r=((PFN_vkGetPhysicalDeviceImageFormatProperties2)ctx.gipa(ctx.handle,"vkGetPhysicalDeviceImageFormatProperties2"))(h,info,out);
    {
        flockfile(stderr);
        fprintf(stderr,"DESKTOP_FORMAT_TRACE pid=%d format=%d tiling=%d usage=0x%x flags=0x%x result=%d",getpid(),info->format,info->tiling,info->usage,info->flags,r);
        for(const VkBaseInStructure *p=info->pNext;p;p=p->pNext)
            if(p->sType==VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_DRM_FORMAT_MODIFIER_INFO_EXT)
                fprintf(stderr," modifier=0x%" PRIx64,((const VkPhysicalDeviceImageDrmFormatModifierInfoEXT *)p)->drmFormatModifier);
        fputc('\n',stderr); funlockfile(stderr);
    }
    return r;
}
static VKAPI_ATTR VkResult VKAPI_CALL create_image(VkDevice h, const VkImageCreateInfo *info,
        const VkAllocationCallbacks *a, VkImage *out) {
    Device d=device(h);
    VkResult r=((PFN_vkCreateImage)d.gdpa(h,"vkCreateImage"))(h,info,a,out);
    flockfile(stderr);
    fprintf(stderr,"DESKTOP_IMAGE_TRACE pid=%d device=%p image=0x%" PRIx64 " result=%d format=%d extent=%ux%ux%u tiling=%d usage=0x%x layers=%u levels=%u samples=%u flags=0x%x",
        getpid(),(void *)h,r==VK_SUCCESS?(uint64_t)*out:0,r,info->format,
        info->extent.width,info->extent.height,info->extent.depth,info->tiling,info->usage,
        info->arrayLayers,info->mipLevels,info->samples,info->flags);
    for (const VkBaseInStructure *p=info->pNext;p;p=p->pNext) {
        fprintf(stderr," pnext=%d",p->sType);
        if(p->sType==VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_EXPLICIT_CREATE_INFO_EXT) {
            const VkImageDrmFormatModifierExplicitCreateInfoEXT *m=(void *)p;
            fprintf(stderr," modifier=0x%" PRIx64,m->drmFormatModifier);
            for(uint32_t i=0;i<m->drmFormatModifierPlaneCount;i++)
                fprintf(stderr," plane%u_offset=%" PRIu64 " plane%u_stride=%" PRIu64,i,m->pPlaneLayouts[i].offset,i,m->pPlaneLayouts[i].rowPitch);
        }
        if(p->sType==VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_LIST_CREATE_INFO_EXT) {
            const VkImageDrmFormatModifierListCreateInfoEXT *m=(void *)p;
            for(uint32_t i=0;i<m->drmFormatModifierCount;i++) fprintf(stderr," modifier_candidate=0x%" PRIx64,m->pDrmFormatModifiers[i]);
        }
    }
    if(r==VK_SUCCESS) {
        VkMemoryRequirements req;
        ((PFN_vkGetImageMemoryRequirements)d.gdpa(h,"vkGetImageMemoryRequirements"))(h,*out,&req);
        fprintf(stderr," memory_bits=0x%x bytes=%" PRIu64,req.memoryTypeBits,req.size);
        if(info->tiling==VK_IMAGE_TILING_LINEAR) {
            VkImageSubresource sub={VK_IMAGE_ASPECT_COLOR_BIT,0,0}; VkSubresourceLayout layout;
            ((PFN_vkGetImageSubresourceLayout)d.gdpa(h,"vkGetImageSubresourceLayout"))(h,*out,&sub,&layout);
            fprintf(stderr," stride=%" PRIu64 " offset=%" PRIu64,layout.rowPitch,layout.offset);
        }
        if (info->tiling == VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT) {
            VkImageSubresource sub = {VK_IMAGE_ASPECT_MEMORY_PLANE_0_BIT_EXT, 0, 0};
            VkSubresourceLayout layout;
            ((PFN_vkGetImageSubresourceLayout)d.gdpa(h,"vkGetImageSubresourceLayout"))(h,*out,&sub,&layout);
            fprintf(stderr," queried_plane0_stride=%" PRIu64 " queried_plane0_offset=%" PRIu64,
                    layout.rowPitch, layout.offset);
        }
    }
    fputc('\n',stderr); funlockfile(stderr);
    return r;
}
static VKAPI_ATTR VkResult VKAPI_CALL allocate_memory(VkDevice h,const VkMemoryAllocateInfo *i,
        const VkAllocationCallbacks *a,VkDeviceMemory *out) {
    Device d=device(h); VkResult r=((PFN_vkAllocateMemory)d.gdpa(h,"vkAllocateMemory"))(h,i,a,out);
    fprintf(stderr,"DESKTOP_IMAGE_TRACE pid=%d memory=0x%" PRIx64 " result=%d type=%u properties=0x%x bytes=%" PRIu64 "\n",
        getpid(),r==VK_SUCCESS?(uint64_t)*out:0,r,i->memoryTypeIndex,
        i->memoryTypeIndex<d.memory.memoryTypeCount?d.memory.memoryTypes[i->memoryTypeIndex].propertyFlags:0,i->allocationSize);
    return r;
}
static VKAPI_ATTR VkResult VKAPI_CALL create_view(VkDevice h,const VkImageViewCreateInfo *i,
        const VkAllocationCallbacks *a,VkImageView *out) {
    Device d=device(h);
    fprintf(stderr,"DESKTOP_IMAGE_TRACE pid=%d view_attempt_image=0x%" PRIx64 " view_type=%d format=%d base_layer=%u layers=%u usage_inherited=1\n",getpid(),(uint64_t)i->image,i->viewType,i->format,i->subresourceRange.baseArrayLayer,i->subresourceRange.layerCount);
    VkResult r=((PFN_vkCreateImageView)d.gdpa(h,"vkCreateImageView"))(h,i,a,out);
    fprintf(stderr,"DESKTOP_IMAGE_TRACE pid=%d view_result=%d image=0x%" PRIx64 " view=0x%" PRIx64 " format=%d\n",getpid(),r,(uint64_t)i->image,r==VK_SUCCESS?(uint64_t)*out:0,i->format);
    return r;
}
static VKAPI_ATTR VkResult VKAPI_CALL bind_image(VkDevice h,VkImage image,VkDeviceMemory memory,VkDeviceSize offset) {
    Device d=device(h); VkResult r=((PFN_vkBindImageMemory)d.gdpa(h,"vkBindImageMemory"))(h,image,memory,offset);
    fprintf(stderr,"DESKTOP_IMAGE_TRACE pid=%d bind_image=0x%" PRIx64 " memory=0x%" PRIx64 " offset=%" PRIu64 " result=%d\n",getpid(),(uint64_t)image,(uint64_t)memory,offset,r); return r;
}
static VKAPI_ATTR VkResult VKAPI_CALL bind_images(VkDevice h,uint32_t n,const VkBindImageMemoryInfo *infos) {
    Device d=device(h); VkResult r=((PFN_vkBindImageMemory2)d.gdpa(h,"vkBindImageMemory2"))(h,n,infos);
    for(uint32_t i=0;i<n;i++) fprintf(stderr,"DESKTOP_IMAGE_TRACE pid=%d bind_image=0x%" PRIx64 " memory=0x%" PRIx64 " offset=%" PRIu64 " result=%d\n",getpid(),(uint64_t)infos[i].image,(uint64_t)infos[i].memory,infos[i].memoryOffset,r);
    return r;
}
static VKAPI_ATTR VkResult VKAPI_CALL create_swapchain(VkDevice h,
        const VkSwapchainCreateInfoKHR *info, const VkAllocationCallbacks *a,
        VkSwapchainKHR *out) {
    Device d = device(h);
    VkResult r = ((PFN_vkCreateSwapchainKHR)d.gdpa(h, "vkCreateSwapchainKHR"))(h, info, a, out);
    fprintf(stderr, "DESKTOP_SWAPCHAIN_TRACE pid=%d format=%d colorspace=%d extent=%ux%u flags=0x%x result=%d\n",
        getpid(), info->imageFormat, info->imageColorSpace,
        info->imageExtent.width, info->imageExtent.height, info->flags, r);
    return r;
}
static VKAPI_ATTR void VKAPI_CALL begin_rendering(VkCommandBuffer h, const VkRenderingInfo *info) {
    Device d = device((VkDevice)h);
    PFN_vkCmdBeginRendering next = (void *)d.gdpa(d.handle, "vkCmdBeginRendering");
    if (!next) next = (void *)d.gdpa(d.handle, "vkCmdBeginRenderingKHR");
    for (uint32_t i = 0; i < info->colorAttachmentCount; i++)
        fprintf(stderr, "DESKTOP_RENDER_TRACE pid=%d view=0x%" PRIx64 " extent=%ux%u\n",
            getpid(), (uint64_t)info->pColorAttachments[i].imageView,
            info->renderArea.extent.width, info->renderArea.extent.height);
    next(h, info);
}
static PFN_vkVoidFunction own(const char *name) {
#define ENTRY(n,f) if(!strcmp(name,n)) return (PFN_vkVoidFunction)f
    ENTRY("vkGetInstanceProcAddr",vkGetInstanceProcAddr); ENTRY("vkGetDeviceProcAddr",vkGetDeviceProcAddr);
    ENTRY("vkCreateInstance",create_instance); ENTRY("vkDestroyInstance",destroy_instance);
    ENTRY("vkCreateDevice",create_device); ENTRY("vkDestroyDevice",destroy_device);
    ENTRY("vkCreateImage",create_image); ENTRY("vkAllocateMemory",allocate_memory);
    ENTRY("vkCreateImageView",create_view);
    ENTRY("vkCreateSwapchainKHR",create_swapchain);
    ENTRY("vkCmdBeginRendering",begin_rendering); ENTRY("vkCmdBeginRenderingKHR",begin_rendering);
    ENTRY("vkGetPhysicalDeviceImageFormatProperties2",image_format2); ENTRY("vkGetPhysicalDeviceImageFormatProperties2KHR",image_format2);
    ENTRY("vkGetPhysicalDeviceFormatProperties2",format_properties2); ENTRY("vkGetPhysicalDeviceFormatProperties2KHR",format_properties2);
    ENTRY("vkBindImageMemory",bind_image); ENTRY("vkBindImageMemory2",bind_images); ENTRY("vkBindImageMemory2KHR",bind_images);
    return NULL;
}
VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetInstanceProcAddr(VkInstance h,const char *name) {
    PFN_vkVoidFunction f=own(name); if(f||!h) return f;
    Instance d=instance(h); return d.gipa(h,name);
}
VKAPI_ATTR PFN_vkVoidFunction VKAPI_CALL vkGetDeviceProcAddr(VkDevice h,const char *name) {
    PFN_vkVoidFunction f=own(name); if(f||!h) return f;
    Device d=device(h); return d.gdpa(h,name);
}
VKAPI_ATTR VkResult VKAPI_CALL vkNegotiateLoaderLayerInterfaceVersion(VkNegotiateLayerInterface *i) {
    if(i->loaderLayerInterfaceVersion>2) i->loaderLayerInterfaceVersion=2;
    i->pfnGetInstanceProcAddr=vkGetInstanceProcAddr;
    i->pfnGetDeviceProcAddr=vkGetDeviceProcAddr;
    i->pfnGetPhysicalDeviceProcAddr=NULL;
    return VK_SUCCESS;
}
