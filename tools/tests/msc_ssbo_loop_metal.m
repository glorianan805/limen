#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(int argc, char **argv) {
   @autoreleasepool {
      if (argc != 3) return 2;
      unsigned bytes = (unsigned)strtoul(argv[2], NULL, 0);
      if (!bytes || bytes % 16) return 2;
      id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
      NSError *error = nil;
      id<MTLLibrary> lib = [dev newLibraryWithURL:[NSURL fileURLWithPath:@(argv[1])] error:&error];
      if (!lib) { NSLog(@"%@", error); return 2; }
      id<MTLFunction> fn = [lib newFunctionWithName:@"limen_msc_main"];
      MTLRenderPipelineDescriptor *desc = [MTLRenderPipelineDescriptor new];
      desc.vertexFunction = fn;
      desc.rasterizationEnabled = YES;
      desc.inputPrimitiveTopology = MTLPrimitiveTopologyClassPoint;
      id<MTLRenderPipelineState> pipeline = [dev newRenderPipelineStateWithDescriptor:desc error:&error];
      if (!pipeline) { NSLog(@"%@", error); return 2; }
      id<MTLBuffer> input = [dev newBufferWithLength:bytes options:MTLResourceStorageModeShared];
      id<MTLBuffer> output = [dev newBufferWithLength:bytes options:MTLResourceStorageModeShared];
      id<MTLBuffer> table = [dev newBufferWithLength:32 options:MTLResourceStorageModeShared];
      id<MTLBuffer> heap = [dev newBufferWithLength:96 options:MTLResourceStorageModeShared];
      id<MTLBuffer> root = [dev newBufferWithLength:256 options:MTLResourceStorageModeShared];
      id<MTLBuffer> runtime = [dev newBufferWithLength:256 options:MTLResourceStorageModeShared];
      id<MTLBuffer> draw = [dev newBufferWithLength:32 options:MTLResourceStorageModeShared];
      for (id<MTLBuffer> buffer in @[input, output, table, heap, root, runtime, draw])
         memset(buffer.contents, 0, buffer.length);
      uint32_t *source = input.contents;
      for (unsigned i=0; i<bytes/4; i++) source[i] = 0x19283746u ^ (i*2654435761u);
      uint32_t *indices = table.contents; indices[0] = 1; indices[2] = 2;
      uint64_t *entries = heap.contents;
      entries[3] = input.gpuAddress; entries[5] = bytes;
      entries[6] = output.gpuAddress; entries[8] = bytes;
      uint64_t *arguments = root.contents; arguments[0] = table.gpuAddress; arguments[31] = runtime.gpuAddress;
      ((uint32_t *)runtime.contents)[32] = 2;
      id<MTLCommandQueue> queue = [dev newCommandQueue];
      id<MTLCommandBuffer> command = [queue commandBuffer];
      MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
      pass.renderTargetWidth = 1; pass.renderTargetHeight = 1; pass.defaultRasterSampleCount = 1;
      id<MTLRenderCommandEncoder> encoder = [command renderCommandEncoderWithDescriptor:pass];
      [encoder setRenderPipelineState:pipeline];
      [encoder setVertexBuffer:heap offset:0 atIndex:0];
      [encoder setVertexBuffer:heap offset:0 atIndex:1];
      [encoder setVertexBuffer:root offset:0 atIndex:2];
      [encoder setVertexBuffer:draw offset:0 atIndex:4];
      [encoder setVertexBuffer:draw offset:0 atIndex:5];
      id<MTLResource> resources[] = {input, output, table, heap, root, runtime, draw};
      [encoder useResources:resources count:7 usage:MTLResourceUsageRead|MTLResourceUsageWrite stages:MTLRenderStageVertex];
      [encoder drawPrimitives:MTLPrimitiveTypePoint vertexStart:0 vertexCount:1];
      [encoder endEncoding]; [command commit]; [command waitUntilCompleted];
      unsigned bad = 0; uint32_t *actual = output.contents;
      for (unsigned i=0; i<bytes/4; i++) bad += actual[i] != source[i];
      printf("METAL_SSBO_LOOP:status=%lu:error=%s:bytes=%u:bad_words=%u:gpu_ms=%.6f\n",
         (unsigned long)command.status, command.error ? command.error.description.UTF8String : "none",
         bytes, bad, (command.GPUEndTime-command.GPUStartTime)*1000);
      return command.status != MTLCommandBufferStatusCompleted || bad != 0;
   }
}
