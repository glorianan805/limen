// Execute generated MSL against advertised ranges smaller than the allocation.
// Canaries make accidental reads/writes visible, including a partial last word.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

static uint32_t bits(float value) { uint32_t result; memcpy(&result, &value, 4); return result; }
int main(int argc, const char **argv) {
    @autoreleasepool {
        if (argc != 3) return 2;
        NSString *kind = @(argv[2]);
        BOOL matrix = [kind hasPrefix:@"matrix"];
        BOOL column = [kind isEqualToString:@"matrix-column"];
        BOOL atomic = [kind isEqualToString:@"atomic"];
        BOOL chain = [kind hasSuffix:@"chain"];
        NSError *error = nil;
        id<MTLDevice> device = MTLCreateSystemDefaultDevice();
        NSString *source = [NSString stringWithContentsOfFile:@(argv[1]) encoding:NSUTF8StringEncoding error:&error];
        id<MTLLibrary> library = [device newLibraryWithSource:source options:nil error:&error];
        id<MTLFunction> function = [library newFunctionWithName:@"main0"];
        MTLComputePipelineReflection *reflection = nil;
        id<MTLComputePipelineState> pipeline = function ? [device newComputePipelineStateWithFunction:function
            options:MTLPipelineOptionArgumentInfo reflection:&reflection error:&error] : nil;
        if (!pipeline) { fprintf(stderr, "Metal compile: %s\n", error.description.UTF8String); return 3; }
        NSUInteger inputIndex = NSNotFound, outputIndex = NSNotFound;
        for (MTLArgument *argument in reflection.arguments) {
            if ([argument.name isEqualToString:@"input_data"]) inputIndex = argument.index;
            if ([argument.name isEqualToString:@"output_data"]) outputIndex = argument.index;
        }
        if (inputIndex >= 2 || outputIndex >= 2 || inputIndex == outputIndex) return 4;
        id<MTLBuffer> input = [device newBufferWithLength:64 options:MTLResourceStorageModeShared];
        id<MTLBuffer> output = [device newBufferWithLength:64 options:MTLResourceStorageModeShared];
        id<MTLCommandQueue> queue = [device newCommandQueue];
        const uint32_t ranges[] = {0, 4, 6, 8, 12, 16};
        for (unsigned trial = 0; trial < sizeof(ranges)/sizeof(ranges[0]); ++trial) {
            uint32_t *in = input.contents;
            for (unsigned i = 0; i < 16; ++i) in[i] = i < 4 ? (matrix ? bits(100.0f+i) : 100+i) : 0xabcdef01;
            memset(output.contents, 0xff, 64);
            uint32_t sizes[2]; sizes[inputIndex] = ranges[trial]; sizes[outputIndex] = 64;
            id<MTLCommandBuffer> command = [queue commandBuffer];
            id<MTLComputeCommandEncoder> encoder = [command computeCommandEncoder];
            [encoder setComputePipelineState:pipeline];
            [encoder setBuffer:input offset:0 atIndex:inputIndex];
            [encoder setBuffer:output offset:0 atIndex:outputIndex];
            [encoder setBytes:sizes length:sizeof(sizes) atIndex:25];
            [encoder dispatchThreads:MTLSizeMake(chain ? 5 : 1, 1, 1) threadsPerThreadgroup:MTLSizeMake(1, 1, 1)];
            [encoder endEncoding]; [command commit]; [command waitUntilCompleted];
            if (command.status != MTLCommandBufferStatusCompleted) return 5;
            uint32_t *actual = output.contents;
            unsigned count = atomic ? 8 : chain ? 5 : 4;
            for (unsigned i = 0; i < count; ++i) {
                unsigned word = atomic ? i/2 : matrix && !column ? (i%2)*2+i/2 : i;
                uint32_t expected = word < 4 && (word+1)*4 <= ranges[trial]
                    ? matrix ? bits(100.0f+word) : 100+word+(atomic && i%2 ? 100 : 0) : 0;
                if (chain) expected *= 2;
                if (actual[i] != expected) {
                    fprintf(stderr, "%s range=%u result=%u actual=%u expected=%u\n", argv[2], ranges[trial], i, actual[i], expected);
                    return 1;
                }
            }
            for (unsigned i = 0; i < 16; ++i) {
                unsigned logical = matrix && !column ? (i%2)*2+i/2 : i;
                uint32_t expected = i >= 4 ? 0xabcdef01 : (matrix ? bits(100.0f+i) : 100+i);
                if (!chain && (i+1)*4 <= ranges[trial] && i < 4)
                    expected = matrix ? bits(201.0f+logical) : 201+i;
                if (in[i] != expected) {
                    fprintf(stderr, "%s range=%u input=%u actual=%u expected=%u\n", argv[2], ranges[trial], i, in[i], expected);
                    return 1;
                }
            }
        }
        printf("%s: six ranges, partial word, loads and canary preservation pass.\n", argv[2]);
    }
    return 0;
}
