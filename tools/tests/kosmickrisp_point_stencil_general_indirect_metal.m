#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

enum {
   MAX_SOURCE_SLOTS = 8,
   GPU_SOURCE_COUNT = 3,
};

static void
fail(NSString *message)
{
   fprintf(stderr, "FAIL: %s\n", message.UTF8String);
   exit(1);
}

static void
check_cb(id<MTLCommandBuffer> cb, const char *label)
{
   [cb waitUntilCompleted];
   if (cb.status == MTLCommandBufferStatusError)
      fail([NSString stringWithFormat:@"%s command buffer failed: %@", label, cb.error]);
}

static id<MTLLibrary>
make_library(id<MTLDevice> device)
{
   NSString *source =
      @"#include <metal_stdlib>\n"
       "using namespace metal;\n"
       "struct VSOut { float4 position [[position]]; float point_size [[point_size]]; };\n"
       "struct ExecRange { uint location; uint length; };\n"
       "vertex VSOut vs_main(uint vid [[vertex_id]], constant float2 *p [[buffer(0)]]) {\n"
       "  VSOut o; o.position=float4(p[vid], 0.5, 1.0); o.point_size=1.0; return o;\n"
       "}\n"
       "fragment float4 fs_main() { return float4(1.0); }\n"
       "kernel void build_general_ranges(device ExecRange *ranges [[buffer(0)]],\n"
       "                                 device uint *source_count [[buffer(1)]],\n"
       "                                 uint tid [[thread_position_in_grid]]) {\n"
       "  const uint count = 3;\n"
       "  if (tid == 0) *source_count = count;\n"
       "  bool active = tid < count;\n"
       "  bool is_front = active && (tid != 1);\n"
       "  bool is_back  = active && !is_front;\n"
       "  ranges[2 * tid + 0] = ExecRange{tid, is_front ? 1u : 0u};\n"
       "  ranges[2 * tid + 1] = ExecRange{tid, is_back  ? 1u : 0u};\n"
       "}\n";

   NSError *error = nil;
   id<MTLLibrary> lib = [device newLibraryWithSource:source options:nil error:&error];
   if (!lib)
      fail([NSString stringWithFormat:@"Metal shader compile failed: %@", error]);
   return lib;
}

static id<MTLRenderPipelineState>
make_pipeline(id<MTLDevice> device, id<MTLLibrary> lib, BOOL color_write)
{
   MTLRenderPipelineDescriptor *d = [[MTLRenderPipelineDescriptor alloc] init];
   d.vertexFunction = [lib newFunctionWithName:@"vs_main"];
   d.fragmentFunction = [lib newFunctionWithName:@"fs_main"];
   d.colorAttachments[0].pixelFormat = MTLPixelFormatBGRA8Unorm;
   d.colorAttachments[0].writeMask =
      color_write ? MTLColorWriteMaskAll : MTLColorWriteMaskNone;
   d.stencilAttachmentPixelFormat = MTLPixelFormatStencil8;
   d.supportIndirectCommandBuffers = YES;

   NSError *error = nil;
   id<MTLRenderPipelineState> p = [device newRenderPipelineStateWithDescriptor:d error:&error];
   if (!p)
      fail([NSString stringWithFormat:@"pipeline creation failed: %@", error]);
   return p;
}

static id<MTLDepthStencilState>
make_folded_state(id<MTLDevice> device, MTLCompareFunction compare,
                  MTLStencilOperation pass_op, uint32_t write_mask)
{
   MTLStencilDescriptor *s = [[MTLStencilDescriptor alloc] init];
   s.stencilCompareFunction = compare;
   s.stencilFailureOperation = MTLStencilOperationKeep;
   s.depthFailureOperation = MTLStencilOperationKeep;
   s.depthStencilPassOperation = pass_op;
   s.readMask = 0xff;
   s.writeMask = write_mask;

   MTLDepthStencilDescriptor *d = [[MTLDepthStencilDescriptor alloc] init];
   d.frontFaceStencil = s;
   d.backFaceStencil = s;
   return [device newDepthStencilStateWithDescriptor:d];
}

static id<MTLTexture>
make_texture(id<MTLDevice> device, MTLPixelFormat format, MTLStorageMode storage)
{
   MTLTextureDescriptor *d =
      [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:format
                                                         width:1
                                                        height:1
                                                     mipmapped:NO];
   d.storageMode = storage;
   d.usage = MTLTextureUsageRenderTarget;
   id<MTLTexture> t = [device newTextureWithDescriptor:d];
   if (!t)
      fail(@"texture allocation failed");
   return t;
}

static void
encode_face_pair(id<MTLRenderCommandEncoder> enc,
                 id<MTLIndirectCommandBuffer> icb,
                 id<MTLBuffer> ranges,
                 NSUInteger slot,
                 id<MTLDepthStencilState> front_state,
                 id<MTLDepthStencilState> back_state,
                 uint32_t front_ref,
                 uint32_t back_ref)
{
   const NSUInteger stride = sizeof(MTLIndirectCommandBufferExecutionRange);

   [enc setDepthStencilState:front_state];
   [enc setStencilReferenceValue:front_ref];
   [enc executeCommandsInBuffer:icb
                 indirectBuffer:ranges
           indirectBufferOffset:(2 * slot + 0) * stride];

   [enc setDepthStencilState:back_state];
   [enc setStencilReferenceValue:back_ref];
   [enc executeCommandsInBuffer:icb
                 indirectBuffer:ranges
           indirectBufferOffset:(2 * slot + 1) * stride];
}

int
main(void)
{
   @autoreleasepool {
      id<MTLDevice> device = MTLCreateSystemDefaultDevice();
      if (!device)
         fail(@"no Metal device");
      printf("Metal device: %s\n", device.name.UTF8String);

      id<MTLCommandQueue> queue = [device newCommandQueue];
      id<MTLLibrary> lib = make_library(device);
      id<MTLRenderPipelineState> write_pipeline = make_pipeline(device, lib, NO);
      id<MTLRenderPipelineState> verify_pipeline = make_pipeline(device, lib, YES);

      MTLIndirectCommandBufferDescriptor *icb_desc =
         [[MTLIndirectCommandBufferDescriptor alloc] init];
      icb_desc.commandTypes = MTLIndirectCommandTypeDraw;
      icb_desc.inheritPipelineState = NO;
      icb_desc.inheritBuffers = NO;
      icb_desc.inheritDepthStencilState = YES;
      icb_desc.maxVertexBufferBindCount = 1;

      id<MTLIndirectCommandBuffer> icb =
         [device newIndirectCommandBufferWithDescriptor:icb_desc
                                        maxCommandCount:MAX_SOURCE_SLOTS
                                                options:MTLResourceStorageModeShared];
      if (!icb)
         fail(@"ICB allocation failed");

      /*
       * The CPU initializes the full bounded ICB and never branches on the
       * eventual GPU source count. Every slot overlaps the same pixel, so an
       * erroneously executed inactive slot would change the stencil oracle.
       */
      float p[MAX_SOURCE_SLOTS][2] = {{0}};
      id<MTLBuffer> positions =
         [device newBufferWithBytes:p length:sizeof(p)
                            options:MTLResourceStorageModeShared];

      for (NSUInteger i = 0; i < MAX_SOURCE_SLOTS; ++i) {
         id<MTLIndirectRenderCommand> cmd = [icb indirectRenderCommandAtIndex:i];
         [cmd setRenderPipelineState:write_pipeline];
         [cmd setVertexBuffer:positions offset:0 atIndex:0];
         [cmd drawPrimitives:MTLPrimitiveTypePoint
                 vertexStart:i
                 vertexCount:1
               instanceCount:1
                baseInstance:0];
      }

      /*
       * Separate API-surface probe: a zero-length indirect execution range may
       * point at a valid but completely unwritten ICB slot. Metal validation
       * must accept it and the command must not be dereferenced/executed.
       */
      id<MTLIndirectCommandBuffer> empty_icb =
         [device newIndirectCommandBufferWithDescriptor:icb_desc
                                        maxCommandCount:1
                                                options:MTLResourceStorageModeShared];
      if (!empty_icb)
         fail(@"empty ICB allocation failed");
      MTLIndirectCommandBufferExecutionRange zero = {0, 0};
      id<MTLBuffer> zero_range =
         [device newBufferWithBytes:&zero length:sizeof(zero)
                            options:MTLResourceStorageModeShared];

      static_assert(sizeof(MTLIndirectCommandBufferExecutionRange) == 8,
                    "unexpected Metal execution-range layout");
      id<MTLBuffer> ranges =
         [device newBufferWithLength:
                    2 * MAX_SOURCE_SLOTS * sizeof(MTLIndirectCommandBufferExecutionRange)
                           options:MTLResourceStorageModePrivate];
      id<MTLBuffer> source_count =
         [device newBufferWithLength:sizeof(uint32_t)
                           options:MTLResourceStorageModeShared];
      *(uint32_t *)source_count.contents = 0xdeadbeef;

      id<MTLTexture> color =
         make_texture(device, MTLPixelFormatBGRA8Unorm, MTLStorageModeShared);
      id<MTLTexture> stencil =
         make_texture(device, MTLPixelFormatStencil8, MTLStorageModePrivate);

      MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
      rp.colorAttachments[0].texture = color;
      rp.colorAttachments[0].loadAction = MTLLoadActionClear;
      rp.colorAttachments[0].storeAction = MTLStoreActionStore;
      rp.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 0);
      rp.stencilAttachment.texture = stencil;
      rp.stencilAttachment.loadAction = MTLLoadActionClear;
      rp.stencilAttachment.storeAction = MTLStoreActionDontCare;
      rp.stencilAttachment.clearStencil = 0;

      NSError *compute_error = nil;
      id<MTLComputePipelineState> build =
         [device newComputePipelineStateWithFunction:
                    [lib newFunctionWithName:@"build_general_ranges"]
                                          error:&compute_error];
      if (!build)
         fail([NSString stringWithFormat:@"range pipeline failed: %@", compute_error]);

      id<MTLDepthStencilState> front_increment =
         make_folded_state(device, MTLCompareFunctionAlways,
                           MTLStencilOperationIncrementClamp, 0xff);
      id<MTLDepthStencilState> back_replace =
         make_folded_state(device, MTLCompareFunctionAlways,
                           MTLStencilOperationReplace, 0xff);
      id<MTLDepthStencilState> verify_state =
         make_folded_state(device, MTLCompareFunctionEqual,
                           MTLStencilOperationKeep, 0x00);

      const uint32_t front_ref = 0x31;
      const uint32_t back_ref = 0xa7;

      /*
       * One command buffer, no CPU readback between GPU range generation and
       * render consumption. The CPU only knows MAX_SOURCE_SLOTS. It emits
       * exactly 2 * MAX_SOURCE_SLOTS execution calls in slot order.
       */
      id<MTLCommandBuffer> cb = [queue commandBuffer];
      id<MTLComputeCommandEncoder> c = [cb computeCommandEncoder];
      [c setComputePipelineState:build];
      [c setBuffer:ranges offset:0 atIndex:0];
      [c setBuffer:source_count offset:0 atIndex:1];
      [c dispatchThreads:MTLSizeMake(MAX_SOURCE_SLOTS, 1, 1)
         threadsPerThreadgroup:MTLSizeMake(MAX_SOURCE_SLOTS, 1, 1)];
      [c endEncoding];

      id<MTLRenderCommandEncoder> enc =
         [cb renderCommandEncoderWithDescriptor:rp];
      [enc setRenderPipelineState:write_pipeline];
      [enc useResource:positions usage:MTLResourceUsageRead stages:MTLRenderStageVertex];

      [enc executeCommandsInBuffer:empty_icb
                    indirectBuffer:zero_range
              indirectBufferOffset:0];

      for (NSUInteger slot = 0; slot < MAX_SOURCE_SLOTS; ++slot)
         encode_face_pair(enc, icb, ranges, slot,
                          front_increment, back_replace,
                          front_ref, back_ref);

      /*
       * FRONT, BACK, FRONT over the same pixel must yield:
       *   correct source order: 0 -> 1 -> 0xa7 -> 0xa8
       *   fronts grouped:      0 -> 1 -> 2    -> 0xa7
       *   back grouped:        0 -> 0xa7 -> 0xa8 -> 0xa9
       */
      [enc setRenderPipelineState:verify_pipeline];
      [enc setDepthStencilState:verify_state];
      [enc setStencilReferenceValue:0xa8];
      [enc setVertexBuffer:positions offset:0 atIndex:0];
      [enc drawPrimitives:MTLPrimitiveTypePoint vertexStart:0 vertexCount:1];
      [enc endEncoding];

      [cb commit];
      check_cb(cb, "bounded dual-range general-indirect proof");

      if (*(uint32_t *)source_count.contents != GPU_SOURCE_COUNT)
         fail([NSString stringWithFormat:@"GPU source count %u != %u",
                                         *(uint32_t *)source_count.contents,
                                         GPU_SOURCE_COUNT]);

      uint8_t pixel[4] = {0};
      [color getBytes:pixel
          bytesPerRow:sizeof(pixel)
           fromRegion:MTLRegionMake2D(0, 0, 1, 1)
          mipmapLevel:0];
      if (pixel[0] != 0xff || pixel[1] != 0xff ||
          pixel[2] != 0xff || pixel[3] != 0xff)
         fail([NSString stringWithFormat:
                  @"final stencil was not 0xa8 (verification pixel {%u,%u,%u,%u})",
                  pixel[0], pixel[1], pixel[2], pixel[3]]);

      printf("PASS: GPU source count=%u, CPU bound=%u, parent calls=%u\n",
             GPU_SOURCE_COUNT, MAX_SOURCE_SLOTS, 2 * MAX_SOURCE_SLOTS);
      printf("PASS: zero-length indirect range safely references an unwritten ICB slot\n");
      printf("PASS: GPU ranges suppress %u inactive bounded slots\n",
             MAX_SOURCE_SLOTS - GPU_SOURCE_COUNT);
      printf("PASS: bounded dual-range ICB preserves FRONT->BACK->FRONT source order (0xa8)\n");
   }
   return 0;
}
