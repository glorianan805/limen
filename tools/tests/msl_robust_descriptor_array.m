// Offscreen Metal execution of the compiler's descriptor/stride regression.
// Buffers contain canaries past the advertised Vulkan ranges so a wrong size
// or stride produces a wrong value rather than an accidental zero.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <stdint.h>
#include <stdio.h>

int main(int argc, const char **argv) {
    @autoreleasepool {
        if (argc != 2) return 2;
        NSError *error = nil;
        NSString *source = [NSString stringWithContentsOfFile:@(argv[1])
                                                   encoding:NSUTF8StringEncoding error:&error];
        id<MTLDevice> device = MTLCreateSystemDefaultDevice();
        id<MTLLibrary> library = [device newLibraryWithSource:source options:nil error:&error];
        id<MTLFunction> function = [library newFunctionWithName:@"main0"];
        id<MTLComputePipelineState> pipeline = function
            ? [device newComputePipelineStateWithFunction:function error:&error] : nil;
        if (!pipeline) {
            fprintf(stderr, "Metal compile failed: %s\n", error.description.UTF8String);
            return 3;
        }
        id<MTLBuffer> output = [device newBufferWithLength:32 options:MTLResourceStorageModeShared];
        id<MTLBuffer> input[2];
        for (unsigned descriptor = 0; descriptor != 2; ++descriptor) {
            input[descriptor] = [device newBufferWithLength:256 options:MTLResourceStorageModeShared];
            uint32_t *words = input[descriptor].contents;
            for (unsigned word = 0; word != 64; ++word) words[word] = 0xabcdef01;
            for (unsigned word = 0; word != 12; ++word)
                words[4 + word * 4] = 100 * (descriptor + 1) + word;
        }
        const uint32_t sizes[][3] = {{32, 208, 20}, {32, 16, 0}, {32, 208, 208}};
        const uint32_t expected[][8] = {
            {100, 111, 0, 0, 200, 0, 0, 0},
            {0, 0, 0, 0, 0, 0, 0, 0},
            {100, 111, 0, 0, 200, 211, 0, 0},
        };
        id<MTLCommandQueue> queue = [device newCommandQueue];
        for (unsigned trial = 0; trial != 3; ++trial) {
            memset(output.contents, 0xff, output.length);
            id<MTLCommandBuffer> command = [queue commandBuffer];
            id<MTLComputeCommandEncoder> encoder = [command computeCommandEncoder];
            [encoder setComputePipelineState:pipeline];
            [encoder setBuffer:output offset:0 atIndex:0];
            [encoder setBuffer:input[0] offset:0 atIndex:1];
            [encoder setBuffer:input[1] offset:0 atIndex:2];
            [encoder setBytes:sizes[trial] length:sizeof(sizes[trial]) atIndex:25];
            [encoder dispatchThreads:MTLSizeMake(8, 1, 1) threadsPerThreadgroup:MTLSizeMake(1, 1, 1)];
            [encoder endEncoding];
            [command commit];
            [command waitUntilCompleted]; // Test readback only; never a rendering-path wait.
            if (command.status != MTLCommandBufferStatusCompleted) {
                fprintf(stderr, "Metal execution failed: %s\n", command.error.description.UTF8String);
                return 4;
            }
            const uint32_t *actual = output.contents;
            for (unsigned lane = 0; lane != 8; ++lane) {
                if (actual[lane] != expected[trial][lane]) {
                    fprintf(stderr, "trial=%u lane=%u actual=%u expected=%u\n",
                            trial, lane, actual[lane], expected[trial][lane]);
                    return 1;
                }
            }
        }
        puts("Descriptor selection, std140 stride, member offset, short/empty buffers and large indices pass.");
        return 0;
    }
}
