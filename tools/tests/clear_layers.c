/* Clear-only Vulkan layer bisect. Compile as Objective-C on macOS, C on X11.
 * DRIVER WIDTH HEIGHT FRAMES READBACK ROW_PADDING OUTPUT.ppm
 * READBACK=0 never copies/maps the image; READBACK=1 captures the last frame
 * before presenting it. ROW_PADDING is in pixels, independent of image width.
 * A render-pass load clear deliberately exercises deferred attachment clears.
 * LIMEN_CLEAR_OFFSCREEN=1 uses an owned optimal image, bypassing swapchain WSI.
 */
#ifdef __APPLE__
#define VK_USE_PLATFORM_METAL_EXT
#import <Cocoa/Cocoa.h>
#import <QuartzCore/CAMetalLayer.h>
#import <Metal/Metal.h>
#else
#define VK_USE_PLATFORM_XLIB_KHR
#include <X11/Xlib.h>
#include <unistd.h>
#endif
#define main geometry_fixture_main
#include "kosmickrisp_geometry_shader.c"
#undef main

#define C(call) do { VkResult r_=(call); if(r_!=VK_SUCCESS) { \
    fprintf(stderr,"%s: %d\n",#call,r_); exit(1); } } while(0)
static VkDeviceMemory alloc_mem(VkDevice d,VkPhysicalDevice p,VkMemoryRequirements r,VkMemoryPropertyFlags flags) {
    uint32_t t=memory_type(p,r.memoryTypeBits,flags);
    if(t==UINT32_MAX) exit(1);
    VkMemoryAllocateInfo a={.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,.allocationSize=r.size,.memoryTypeIndex=t};
    VkDeviceMemory m; C(vkAllocateMemory(d,&a,NULL,&m)); return m;
}
int main(int argc,char **argv) {
    if(argc!=8) return 2;
    unsigned w=atoi(argv[2]),h=atoi(argv[3]),frames=atoi(argv[4]),readback=atoi(argv[5]),pad=atoi(argv[6]);
    bool offscreen=getenv("LIMEN_CLEAR_OFFSCREEN") && !strcmp(getenv("LIMEN_CLEAR_OFFSCREEN"),"1");
    if(!w||!h||!frames||w>4096||h>4096||pad>1024||readback>1) return 2;
    setvbuf(stdout,NULL,_IOLBF,0);
    const char *ie[3]={VK_KHR_SURFACE_EXTENSION_NAME,
#ifdef __APPLE__
        VK_EXT_METAL_SURFACE_EXTENSION_NAME,
#else
        VK_KHR_XLIB_SURFACE_EXTENSION_NAME,
#endif
        VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME};
    bool portability=has_instance_extension(ie[2]);
    VkApplicationInfo app={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,.pApplicationName="Limen clear layers",.apiVersion=VK_API_VERSION_1_2};
    VkInstanceCreateInfo ici={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,.pApplicationInfo=&app,
        .enabledExtensionCount=portability?3:2,.ppEnabledExtensionNames=ie,
        .flags=portability?VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR:0};
    VkInstance inst; C(vkCreateInstance(&ici,NULL,&inst));
    VkSurfaceKHR surface;
#ifdef __APPLE__
    [NSApplication sharedApplication]; [NSApp setActivationPolicy:NSApplicationActivationPolicyRegular];
    NSWindow *window=[[NSWindow alloc] initWithContentRect:NSMakeRect(100,100,w,h)
        styleMask:NSWindowStyleMaskTitled backing:NSBackingStoreBuffered defer:NO];
    [window setTitle:@"Limen clear layers"]; [window.contentView setWantsLayer:YES];
    CAMetalLayer *layer=[CAMetalLayer layer]; layer.device=MTLCreateSystemDefaultDevice();
    window.contentView.layer=layer;
    [window makeKeyAndOrderFront:nil]; [NSApp activateIgnoringOtherApps:YES];
    printf("NATIVE_WINDOW=%ld\n",(long)window.windowNumber);
    VkMetalSurfaceCreateInfoEXT sci={.sType=VK_STRUCTURE_TYPE_METAL_SURFACE_CREATE_INFO_EXT,.pLayer=layer};
    PFN_vkCreateMetalSurfaceEXT create=(PFN_vkCreateMetalSurfaceEXT)vkGetInstanceProcAddr(inst,"vkCreateMetalSurfaceEXT");
    C(create(inst,&sci,NULL,&surface));
#else
    Display *display=XOpenDisplay(NULL); if(!display) return 1;
    Window window=XCreateSimpleWindow(display,DefaultRootWindow(display),100,100,w,h,0,0,0);
    XStoreName(display,window,"Limen clear layers"); XMapRaised(display,window); XFlush(display);
    printf("XID=0x%lx\n",window);
    VkXlibSurfaceCreateInfoKHR sci={.sType=VK_STRUCTURE_TYPE_XLIB_SURFACE_CREATE_INFO_KHR,.dpy=display,.window=window};
    C(vkCreateXlibSurfaceKHR(inst,&sci,NULL,&surface));
#endif
    uint32_t n=0; C(vkEnumeratePhysicalDevices(inst,&n,NULL)); if(!n) return 1;
    VkPhysicalDevice *ps=calloc(n,sizeof(*ps)); C(vkEnumeratePhysicalDevices(inst,&n,ps)); VkPhysicalDevice p=ps[0]; free(ps);
    VkPhysicalDeviceDriverProperties driver={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES};
    VkPhysicalDeviceProperties2 prop={.sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,.pNext=&driver};
    vkGetPhysicalDeviceProperties2(p,&prop); printf("driverID=%u driverName=%s driverInfo=%s\n",driver.driverID,driver.driverName,driver.driverInfo);
    if(!strstr(driver.driverName,argv[1])) return 1;
    vkGetPhysicalDeviceQueueFamilyProperties(p,&n,NULL); VkQueueFamilyProperties *qp=calloc(n,sizeof(*qp));
    vkGetPhysicalDeviceQueueFamilyProperties(p,&n,qp); uint32_t q=UINT32_MAX;
    for(uint32_t i=0;i<n;i++) { VkBool32 present=offscreen; if(!offscreen) C(vkGetPhysicalDeviceSurfaceSupportKHR(p,i,surface,&present)); if(present&&(qp[i].queueFlags&VK_QUEUE_GRAPHICS_BIT)) {q=i;break;} }
    free(qp); if(q==UINT32_MAX) return 1;
    C(vkEnumerateDeviceExtensionProperties(p,NULL,&n,NULL)); VkExtensionProperties *ep=calloc(n,sizeof(*ep)); C(vkEnumerateDeviceExtensionProperties(p,NULL,&n,ep));
    bool subset=false; for(uint32_t i=0;i<n;i++) if(!strcmp(ep[i].extensionName,"VK_KHR_portability_subset")) subset=true; free(ep);
    const char *de[]={VK_KHR_SWAPCHAIN_EXTENSION_NAME,"VK_KHR_portability_subset"}; float priority=1;
    VkDeviceQueueCreateInfo qi={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,.queueFamilyIndex=q,.queueCount=1,.pQueuePriorities=&priority};
    VkDeviceCreateInfo di={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,.queueCreateInfoCount=1,.pQueueCreateInfos=&qi,.enabledExtensionCount=subset?2:1,.ppEnabledExtensionNames=de};
    VkDevice d; C(vkCreateDevice(p,&di,NULL,&d)); VkQueue queue; vkGetDeviceQueue(d,q,0,&queue);
    VkSurfaceCapabilitiesKHR caps={.currentExtent={UINT32_MAX,UINT32_MAX}};
    VkSurfaceFormatKHR fmt={VK_FORMAT_B8G8R8A8_UNORM,VK_COLOR_SPACE_SRGB_NONLINEAR_KHR};
    if(!offscreen) {
        C(vkGetPhysicalDeviceSurfaceCapabilitiesKHR(p,surface,&caps));
        C(vkGetPhysicalDeviceSurfaceFormatsKHR(p,surface,&n,NULL)); VkSurfaceFormatKHR *formats=calloc(n,sizeof(*formats)); C(vkGetPhysicalDeviceSurfaceFormatsKHR(p,surface,&n,formats));
        fmt=formats[0]; for(uint32_t i=0;i<n;i++) if(formats[i].format==VK_FORMAT_B8G8R8A8_UNORM) fmt=formats[i]; free(formats);
    }
    if(fmt.format!=VK_FORMAT_B8G8R8A8_UNORM&&fmt.format!=VK_FORMAT_R8G8B8A8_UNORM) {fprintf(stderr,"need UNORM surface\n"); return 1;}
    VkExtent2D extent={w,h}; if(caps.currentExtent.width!=UINT32_MAX) extent=caps.currentExtent;
    w=extent.width; h=extent.height;
    VkSwapchainCreateInfoKHR sc={.sType=VK_STRUCTURE_TYPE_SWAPCHAIN_CREATE_INFO_KHR,.surface=surface,
        .minImageCount=caps.minImageCount,.imageFormat=fmt.format,.imageColorSpace=fmt.colorSpace,.imageExtent=extent,.imageArrayLayers=1,
        .imageUsage=VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT|(readback?VK_IMAGE_USAGE_TRANSFER_SRC_BIT:0),.imageSharingMode=VK_SHARING_MODE_EXCLUSIVE,
        .preTransform=caps.currentTransform,.compositeAlpha=(caps.supportedCompositeAlpha&VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR)?VK_COMPOSITE_ALPHA_OPAQUE_BIT_KHR:VK_COMPOSITE_ALPHA_INHERIT_BIT_KHR,
        .presentMode=VK_PRESENT_MODE_FIFO_KHR,.clipped=VK_TRUE};
    VkSwapchainKHR swap=VK_NULL_HANDLE; VkDeviceMemory owned_memory=VK_NULL_HANDLE;
    /* Native WSI diagnostics only; the app's drawable option controls its own
     * Metal presenter, not this independent Vulkan swapchain. */
    const char *count=getenv("LIMEN_CLEAR_IMAGE_COUNT");
    if(count && !offscreen) {
        unsigned requested=atoi(count);
        if(requested<caps.minImageCount || (caps.maxImageCount && requested>caps.maxImageCount)) {
            fprintf(stderr,"image count %u outside surface range %u..%u\n",requested,caps.minImageCount,caps.maxImageCount);
            return 2;
        }
        sc.minImageCount=requested;
    }
    VkImage *images;
    if(offscreen) {
        n=1; images=calloc(n,sizeof(*images));
        VkImageCreateInfo image_info={.sType=VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,.imageType=VK_IMAGE_TYPE_2D,
            .format=fmt.format,.extent={w,h,1},.mipLevels=1,.arrayLayers=1,.samples=VK_SAMPLE_COUNT_1_BIT,
            .tiling=VK_IMAGE_TILING_OPTIMAL,.usage=VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT|VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
            .sharingMode=VK_SHARING_MODE_EXCLUSIVE};
        C(vkCreateImage(d,&image_info,NULL,images)); VkMemoryRequirements req; vkGetImageMemoryRequirements(d,images[0],&req);
        owned_memory=alloc_mem(d,p,req,0); C(vkBindImageMemory(d,images[0],owned_memory,0));
    } else {
        C(vkCreateSwapchainKHR(d,&sc,NULL,&swap));
        C(vkGetSwapchainImagesKHR(d,swap,&n,NULL)); images=calloc(n,sizeof(*images)); C(vkGetSwapchainImagesKHR(d,swap,&n,images));
    }
    VkAttachmentDescription attachment={.format=fmt.format,.samples=VK_SAMPLE_COUNT_1_BIT,.loadOp=VK_ATTACHMENT_LOAD_OP_CLEAR,.storeOp=VK_ATTACHMENT_STORE_OP_STORE,
        .stencilLoadOp=VK_ATTACHMENT_LOAD_OP_DONT_CARE,.stencilStoreOp=VK_ATTACHMENT_STORE_OP_DONT_CARE,.initialLayout=VK_IMAGE_LAYOUT_UNDEFINED,.finalLayout=VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};
    VkAttachmentReference ref={0,VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL};
    VkSubpassDescription sub={.pipelineBindPoint=VK_PIPELINE_BIND_POINT_GRAPHICS,.colorAttachmentCount=1,.pColorAttachments=&ref};
    VkRenderPassCreateInfo rpci={.sType=VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO,.attachmentCount=1,.pAttachments=&attachment,.subpassCount=1,.pSubpasses=&sub};
    VkRenderPass rp; C(vkCreateRenderPass(d,&rpci,NULL,&rp));
    VkImageView *views=calloc(n,sizeof(*views)); VkFramebuffer *fb=calloc(n,sizeof(*fb));
    for(uint32_t i=0;i<n;i++) {
        VkImageViewCreateInfo vi={.sType=VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,.image=images[i],.viewType=VK_IMAGE_VIEW_TYPE_2D,.format=fmt.format,.subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1}};
        C(vkCreateImageView(d,&vi,NULL,&views[i]));
        VkFramebufferCreateInfo fi={.sType=VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO,.renderPass=rp,.attachmentCount=1,.pAttachments=&views[i],.width=w,.height=h,.layers=1}; C(vkCreateFramebuffer(d,&fi,NULL,&fb[i]));
    }
    VkCommandPoolCreateInfo pci={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,.flags=VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,.queueFamilyIndex=q};
    VkCommandPool pool; C(vkCreateCommandPool(d,&pci,NULL,&pool));
    VkCommandBufferAllocateInfo cai={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,.commandPool=pool,.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,.commandBufferCount=1};
    VkCommandBuffer cmd; C(vkAllocateCommandBuffers(d,&cai,&cmd));
    VkSemaphoreCreateInfo semci={.sType=VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO}; VkSemaphore acquired,done; C(vkCreateSemaphore(d,&semci,NULL,&acquired)); C(vkCreateSemaphore(d,&semci,NULL,&done));
    VkBuffer buffer=VK_NULL_HANDLE; VkDeviceMemory memory=VK_NULL_HANDLE;
    VkDeviceSize bytes=(VkDeviceSize)(w+pad)*h*4;
    if(readback) {
        VkBufferCreateInfo bc={.sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,.size=bytes,.usage=VK_BUFFER_USAGE_TRANSFER_DST_BIT,.sharingMode=VK_SHARING_MODE_EXCLUSIVE};
        C(vkCreateBuffer(d,&bc,NULL,&buffer)); VkMemoryRequirements req; vkGetBufferMemoryRequirements(d,buffer,&req); memory=alloc_mem(d,p,req,VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT); C(vkBindBufferMemory(d,buffer,memory,0));
    }
    printf("READY width=%u height=%u format=%u readback=%u rowPixels=%u offscreen=%u images=%u\n",w,h,fmt.format,readback,w+pad,offscreen,n);
    for(unsigned f=0;f<frames;f++) {
#ifdef __APPLE__
        NSEvent *ev; while((ev=[NSApp nextEventMatchingMask:NSEventMaskAny untilDate:[NSDate distantPast] inMode:NSDefaultRunLoopMode dequeue:YES])) [NSApp sendEvent:ev];
#else
        while(XPending(display)) {XEvent ev; XNextEvent(display,&ev);}
#endif
        uint32_t index=0; if(!offscreen) C(vkAcquireNextImageKHR(d,swap,UINT64_MAX,acquired,VK_NULL_HANDLE,&index));
        if(getenv("LIMEN_CLEAR_TRACE")) printf("FRAME %u acquired %u\n",f,index);
        C(vkResetCommandBuffer(cmd,0)); VkCommandBufferBeginInfo bi={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO}; C(vkBeginCommandBuffer(cmd,&bi));
        VkClearValue color={.color={{0.05f,0.12f,0.15f,1}}};
        VkRenderPassBeginInfo begin={.sType=VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO,.renderPass=rp,.framebuffer=fb[index],.renderArea={{0,0},{w,h}},.clearValueCount=1,.pClearValues=&color};
        vkCmdBeginRenderPass(cmd,&begin,VK_SUBPASS_CONTENTS_INLINE); vkCmdEndRenderPass(cmd);
        bool copy=readback&&f==frames-1;
        VkImageMemoryBarrier b={.sType=VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,.srcAccessMask=VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
            .dstAccessMask=copy?VK_ACCESS_TRANSFER_READ_BIT:0,.oldLayout=VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,.newLayout=copy?VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL:(offscreen?VK_IMAGE_LAYOUT_GENERAL:VK_IMAGE_LAYOUT_PRESENT_SRC_KHR),
            .srcQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED,.dstQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED,.image=images[index],.subresourceRange={VK_IMAGE_ASPECT_COLOR_BIT,0,1,0,1}};
        vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,copy?VK_PIPELINE_STAGE_TRANSFER_BIT:VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT,0,0,NULL,0,NULL,1,&b);
        if(copy) {
            VkBufferImageCopy region={.bufferRowLength=w+pad,.bufferImageHeight=h,.imageSubresource={VK_IMAGE_ASPECT_COLOR_BIT,0,0,1},.imageExtent={w,h,1}};
            vkCmdCopyImageToBuffer(cmd,images[index],VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL,buffer,1,&region);
            b.srcAccessMask=VK_ACCESS_TRANSFER_READ_BIT; b.dstAccessMask=0; b.oldLayout=VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL; b.newLayout=offscreen?VK_IMAGE_LAYOUT_GENERAL:VK_IMAGE_LAYOUT_PRESENT_SRC_KHR;
            vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT,0,0,NULL,0,NULL,1,&b);
            VkBufferMemoryBarrier bb={.sType=VK_STRUCTURE_TYPE_BUFFER_MEMORY_BARRIER,.srcAccessMask=VK_ACCESS_TRANSFER_WRITE_BIT,.dstAccessMask=VK_ACCESS_HOST_READ_BIT,.srcQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED,.dstQueueFamilyIndex=VK_QUEUE_FAMILY_IGNORED,.buffer=buffer,.size=VK_WHOLE_SIZE};
            vkCmdPipelineBarrier(cmd,VK_PIPELINE_STAGE_TRANSFER_BIT,VK_PIPELINE_STAGE_HOST_BIT,0,0,NULL,1,&bb,0,NULL);
        }
        C(vkEndCommandBuffer(cmd)); VkPipelineStageFlags stage=VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT;
        VkSubmitInfo submit={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,.waitSemaphoreCount=1,.pWaitSemaphores=&acquired,.pWaitDstStageMask=&stage,.commandBufferCount=1,.pCommandBuffers=&cmd,.signalSemaphoreCount=1,.pSignalSemaphores=&done};
        if(offscreen) { submit.waitSemaphoreCount=0; submit.signalSemaphoreCount=0; }
        C(vkQueueSubmit(queue,1,&submit,VK_NULL_HANDLE));
        VkPresentInfoKHR pi={.sType=VK_STRUCTURE_TYPE_PRESENT_INFO_KHR,.waitSemaphoreCount=1,.pWaitSemaphores=&done,.swapchainCount=1,.pSwapchains=&swap,.pImageIndices=&index};
        if(!offscreen) C(vkQueuePresentKHR(queue,&pi));
        C(vkQueueWaitIdle(queue));
        if(getenv("LIMEN_CLEAR_TRACE")) printf("FRAME %u idle\n",f);
    }
    if(readback) {
        unsigned char *data; C(vkMapMemory(d,memory,0,VK_WHOLE_SIZE,0,(void**)&data));
        VkMappedMemoryRange range={.sType=VK_STRUCTURE_TYPE_MAPPED_MEMORY_RANGE,.memory=memory,.size=VK_WHOLE_SIZE}; C(vkInvalidateMappedMemoryRanges(d,1,&range));
        FILE *out=fopen(argv[7],"wb"); if(!out) return 1; fprintf(out,"P6\n%u %u\n255\n",w,h);
        unsigned bad=0; for(unsigned y=0;y<h;y++) for(unsigned x=0;x<w;x++) {
            unsigned char *px=data+((size_t)y*(w+pad)+x)*4;
            unsigned char rgb[3]={px[fmt.format==VK_FORMAT_B8G8R8A8_UNORM?2:0],px[1],px[fmt.format==VK_FORMAT_B8G8R8A8_UNORM?0:2]};
            if(abs(rgb[0]-13)>1||abs(rgb[1]-31)>1||abs(rgb[2]-38)>1) bad++;
            fwrite(rgb,1,3,out);
        }
        fclose(out); printf("READBACK badPixels=%u total=%u\n",bad,w*h); vkUnmapMemory(d,memory);
        if(bad) return 3;
    }
    C(vkDeviceWaitIdle(d));
    if(getenv("LIMEN_CLEAR_TRACE")) puts("TEARDOWN");
    if(readback) { vkDestroyBuffer(d,buffer,NULL); vkFreeMemory(d,memory,NULL); }
    vkDestroySemaphore(d,acquired,NULL); vkDestroySemaphore(d,done,NULL);
    vkDestroyCommandPool(d,pool,NULL);
    for(uint32_t i=0;i<n;i++) { vkDestroyFramebuffer(d,fb[i],NULL); vkDestroyImageView(d,views[i],NULL); }
    if(offscreen) { vkDestroyImage(d,images[0],NULL); vkFreeMemory(d,owned_memory,NULL); }
    free(fb); free(views); free(images); vkDestroyRenderPass(d,rp,NULL);
    if(!offscreen) vkDestroySwapchainKHR(d,swap,NULL);
    vkDestroyDevice(d,NULL); vkDestroySurfaceKHR(inst,surface,NULL); vkDestroyInstance(inst,NULL);
#ifdef __APPLE__
    [window close];
#else
    XDestroyWindow(display,window); XCloseDisplay(display);
#endif
    return 0;
}
