/* Query the same process's Metal device after Vulkan device configuration. */
#import <Metal/Metal.h>
#define main shader_probe_main
#include "shader_pipelines.c"
#undef main

int main(int argc, char **argv) {
    @autoreleasepool {
        int result = shader_probe_main(argc, argv);
        id<MTLDevice> device = MTLCreateSystemDefaultDevice();
        printf("SHADER_PROBE_METAL:maximize=%d tasks=%lu\n",
               device.shouldMaximizeConcurrentCompilation,
               (unsigned long)device.maximumConcurrentCompilationTaskCount);
        [device release];
        return result;
    }
}
