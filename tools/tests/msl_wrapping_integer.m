// Offscreen Metal execution of the SPIRV-Cross wrapping-arithmetic fixture.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
int main(int argc, const char **argv) {
    @autoreleasepool {
        if (argc != 2) return 2;
        NSError *error = nil;
        id<MTLDevice> device = MTLCreateSystemDefaultDevice();
        NSString *source = [NSString stringWithContentsOfFile:@(argv[1]) encoding:NSUTF8StringEncoding error:&error];
        id<MTLLibrary> library = [device newLibraryWithSource:source options:nil error:&error];
        id<MTLFunction> function = [library newFunctionWithName:@"main0"];
        MTLComputePipelineReflection *reflection = nil;
        id<MTLComputePipelineState> pipeline = function ? [device newComputePipelineStateWithFunction:function
            options:MTLPipelineOptionArgumentInfo reflection:&reflection error:&error] : nil;
        if (!pipeline) { fprintf(stderr, "%s\n", error.description.UTF8String); return 3; }
        NSUInteger inputIndex = NSNotFound, outputIndex = NSNotFound;
        for (MTLArgument *argument in reflection.arguments) {
            if ([argument.name isEqualToString:@"input_data"]) inputIndex = argument.index;
            if ([argument.name isEqualToString:@"output_data"]) outputIndex = argument.index;
        }
        if (inputIndex >= 2 || outputIndex >= 2 || inputIndex == outputIndex) return 4;
        id<MTLBuffer> input = [device newBufferWithLength:16 options:MTLResourceStorageModeShared];
        id<MTLBuffer> output = [device newBufferWithLength:32 options:MTLResourceStorageModeShared];
        const uint32_t words[] = {0x80000000, 0x7fffffff, 0xffffffff, 2};
        const uint32_t expected[] = {1, 0x80000000, 0x7fffffff, 0x80000000, 0x80000000, 1, 1, 1};
        memcpy(input.contents, words, sizeof(words));
        memset(output.contents, 0, 32);
        id<MTLCommandQueue> queue = [device newCommandQueue];
        id<MTLCommandBuffer> command = [queue commandBuffer];
        id<MTLComputeCommandEncoder> encoder = [command computeCommandEncoder];
        [encoder setComputePipelineState:pipeline];
        [encoder setBuffer:input offset:0 atIndex:inputIndex];
        [encoder setBuffer:output offset:0 atIndex:outputIndex];
        [encoder dispatchThreads:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(1, 1, 1)];
        [encoder endEncoding]; [command commit]; [command waitUntilCompleted];
        if (command.status != MTLCommandBufferStatusCompleted) return 5;
        const uint32_t *actual = output.contents;
        unsigned failures = 0;
        for (unsigned i = 0; i < 8; ++i) {
            printf("case=%u actual=%08x expected=%08x\n", i, actual[i], expected[i]);
            failures += actual[i] != expected[i];
        }
        return failures ? 1 : 0;
    }
}
