/* SPDX-License-Identifier: MIT. Assisted-by: LLM. */
#define LIMEN_KK_TEST_GPU_TRIGGER 1
#include "limen_gpu_trigger.h"
#include <assert.h>

int main(int argc, char **argv)
{
   assert(argc == 2);
   setenv("MTL_CAPTURE_ENABLED", "1", 1);
   setenv("LIMEN_KK_METAL_CACHE_DIR", argv[1], 1);
   @autoreleasepool {
      id<MTLDevice> device = MTLCreateSystemDefaultDevice();
      assert(device);
      id<MTL4CommandQueue> queue = [device newMTL4CommandQueue];
      id<MTLBuffer> buffer = [device newBufferWithLength:4096 options:MTLResourceStorageModeShared];
      MTLResidencySetDescriptor *desc = [[MTLResidencySetDescriptor new] autorelease];
      id<MTLResidencySet> resident = [device newResidencySetWithDescriptor:desc error:NULL];
      [resident addAllocation:buffer]; [resident commit]; [queue addResidencySet:resident];
      id<MTL4CommandAllocator> allocator = [device newCommandAllocator];
      limen_gpu_trigger_begin(device);
      NSString *dir = [@(argv[1]) stringByAppendingPathComponent:@"gpu-capture"];
      NSString *trigger = [dir stringByAppendingPathComponent:[NSString stringWithFormat:@"capture-next-%d", getpid()]];
      assert([[NSData data] writeToFile:trigger atomically:YES]);
      usleep(110000);
      dispatch_semaphore_t done = dispatch_semaphore_create(0);
      for (unsigned i = 0; i < 258; i++) {
         @autoreleasepool {
            id<MTL4CommandBuffer> cmd = [device newCommandBuffer];
            limen_gpu_trigger_begin(device);
            [cmd beginCommandBufferWithAllocator:allocator];
            id<MTL4ComputeCommandEncoder> enc = [cmd computeCommandEncoder];
            [enc fillBuffer:buffer range:NSMakeRange(0,4096) value:(uint8_t)i];
            [enc endEncoding]; [cmd endCommandBuffer];
            MTL4CommitOptions *options = [[MTL4CommitOptions new] autorelease];
            [options addFeedbackHandler:^(id<MTL4CommitFeedback> feedback) {
               assert(!feedback.error);
               dispatch_semaphore_signal(done);
            }];
            [queue commit:&cmd count:1 options:options];
            assert(!dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 30*NSEC_PER_SEC)));
            [cmd release]; [allocator reset];
         }
      }
      unsigned traces = 0;
      for (NSString *name in [NSFileManager.defaultManager contentsOfDirectoryAtPath:dir error:NULL])
         if ([name hasSuffix:@".gputrace"]) traces++;
      assert(traces == 1);
      assert(![NSFileManager.defaultManager fileExistsAtPath:trigger]);
      assert(!MTLCaptureManager.sharedCaptureManager.isCapturing);
      assert(((uint8_t *)buffer.contents)[0] == 1);
      printf("GPU_TRIGGER_PASS:submissions=258:traces=1:stopped=1:final-byte=1\n");
      [queue removeResidencySet:resident];
      [allocator release]; [resident release]; [buffer release]; [queue release]; [device release];
      dispatch_release(done);
   }
}
