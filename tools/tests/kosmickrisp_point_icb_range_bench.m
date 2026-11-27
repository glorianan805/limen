#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

#include <mach/mach_time.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

static double
now_ms(void)
{
   static mach_timebase_info_data_t tb;
   if (!tb.denom)
      mach_timebase_info(&tb);
   const uint64_t t = mach_continuous_time();
   return (double)t * (double)tb.numer / (double)tb.denom / 1.0e6;
}

static void
fail(NSString *message)
{
   fprintf(stderr, "FAIL: %s\n", message.UTF8String);
   exit(1);
}

static id<MTLDepthStencilState>
make_state(id<MTLDevice> device, MTLStencilOperation op)
{
   MTLStencilDescriptor *s = [[MTLStencilDescriptor alloc] init];
   s.stencilCompareFunction = MTLCompareFunctionAlways;
   s.stencilFailureOperation = MTLStencilOperationKeep;
   s.depthFailureOperation = MTLStencilOperationKeep;
   s.depthStencilPassOperation = op;
   s.readMask = 0xff;
   s.writeMask = 0xff;

   MTLDepthStencilDescriptor *d = [[MTLDepthStencilDescriptor alloc] init];
   d.frontFaceStencil = s;
   d.backFaceStencil = s;
   return [device newDepthStencilStateWithDescriptor:d];
}

static id<MTLTexture>
make_texture(id<MTLDevice> device, MTLPixelFormat format)
{
   MTLTextureDescriptor *d =
      [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:format
                                                         width:1
                                                        height:1
                                                     mipmapped:NO];
   d.storageMode = MTLStorageModePrivate;
   d.usage = MTLTextureUsageRenderTarget;
   id<MTLTexture> t = [device newTextureWithDescriptor:d];
   if (!t)
      fail(@"texture allocation failed");
   return t;
}

static void
run_bound(id<MTLDevice> device, id<MTLCommandQueue> queue,
          id<MTLIndirectCommandBuffer> icb,
          id<MTLDepthStencilState> front_state,
          id<MTLDepthStencilState> back_state,
          NSUInteger slots, unsigned reps)
{
   const NSUInteger calls = 2 * slots;
   id<MTLBuffer> ranges =
      [device newBufferWithLength:calls * sizeof(MTLIndirectCommandBufferExecutionRange)
                          options:MTLResourceStorageModeShared];
   if (!ranges)
      fail(@"range buffer allocation failed");

   MTLIndirectCommandBufferExecutionRange *r = ranges.contents;
   for (NSUInteger i = 0; i < calls; ++i) {
      r[i].location = 0;
      r[i].length = 0;
   }

   id<MTLTexture> color = make_texture(device, MTLPixelFormatBGRA8Unorm);
   id<MTLTexture> stencil = make_texture(device, MTLPixelFormatStencil8);

   double encode_sum = 0.0;
   double submit_sum = 0.0;

   for (unsigned rep = 0; rep < reps + 1; ++rep) {
      MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
      rp.colorAttachments[0].texture = color;
      rp.colorAttachments[0].loadAction = MTLLoadActionDontCare;
      rp.colorAttachments[0].storeAction = MTLStoreActionDontCare;
      rp.stencilAttachment.texture = stencil;
      rp.stencilAttachment.loadAction = MTLLoadActionDontCare;
      rp.stencilAttachment.storeAction = MTLStoreActionDontCare;

      id<MTLCommandBuffer> cb = [queue commandBuffer];
      id<MTLRenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];

      const double t0 = now_ms();
      for (NSUInteger slot = 0; slot < slots; ++slot) {
         [enc setDepthStencilState:front_state];
         [enc setStencilReferenceValue:0x31];
         [enc executeCommandsInBuffer:icb
                       indirectBuffer:ranges
                 indirectBufferOffset:(2 * slot + 0) *
                                      sizeof(MTLIndirectCommandBufferExecutionRange)];

         [enc setDepthStencilState:back_state];
         [enc setStencilReferenceValue:0xa7];
         [enc executeCommandsInBuffer:icb
                       indirectBuffer:ranges
                 indirectBufferOffset:(2 * slot + 1) *
                                      sizeof(MTLIndirectCommandBufferExecutionRange)];
      }
      const double t1 = now_ms();
      [enc endEncoding];

      const double t2 = now_ms();
      [cb commit];
      [cb waitUntilCompleted];
      const double t3 = now_ms();
      if (cb.status == MTLCommandBufferStatusError)
         fail([NSString stringWithFormat:@"benchmark command buffer failed: %@", cb.error]);

      if (rep != 0) {
         encode_sum += t1 - t0;
         submit_sum += t3 - t2;
      }
   }

   const double encode_ms = encode_sum / reps;
   const double submit_ms = submit_sum / reps;
   printf("%8lu %10lu %12.4f %12.4f %10.2f\n",
          (unsigned long)slots, (unsigned long)calls,
          encode_ms, submit_ms,
          slots / encode_ms);
}

int
main(void)
{
   @autoreleasepool {
      id<MTLDevice> device = MTLCreateSystemDefaultDevice();
      if (!device)
         fail(@"no Metal device");
      id<MTLCommandQueue> queue = [device newCommandQueue];

      MTLIndirectCommandBufferDescriptor *d =
         [[MTLIndirectCommandBufferDescriptor alloc] init];
      d.commandTypes = MTLIndirectCommandTypeDraw;
      d.inheritPipelineState = NO;
      d.inheritBuffers = NO;
      d.inheritDepthStencilState = YES;

      id<MTLIndirectCommandBuffer> icb =
         [device newIndirectCommandBufferWithDescriptor:d
                                        maxCommandCount:1
                                                options:MTLResourceStorageModeShared];
      if (!icb)
         fail(@"ICB allocation failed");

      id<MTLDepthStencilState> front =
         make_state(device, MTLStencilOperationIncrementClamp);
      id<MTLDepthStencilState> back =
         make_state(device, MTLStencilOperationReplace);

      printf("Metal device: %s\n", device.name.UTF8String);
      printf("slots    calls      encode_ms    submit_ms  slots/ms\n");
      const NSUInteger bounds[] = {8, 64, 256, 1024, 4096, 16384};
      for (unsigned i = 0; i < sizeof(bounds) / sizeof(bounds[0]); ++i)
         run_bound(device, queue, icb, front, back, bounds[i], 5);
   }
   return 0;
}
