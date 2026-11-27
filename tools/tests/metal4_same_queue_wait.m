#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void require(bool ok, const char *what)
{
   if (!ok) { fprintf(stderr, "FAIL %s\n", what); exit(1); }
}

int main(void)
{
   @autoreleasepool {
      const unsigned count = 128, stride = 65536;
      id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
      id<MTL4CommandQueue> queue = [dev newMTL4CommandQueue];
      id<MTLSharedEvent> event = [dev newSharedEvent];
      id<MTLBuffer> src = [dev newBufferWithLength:count * stride options:MTLResourceStorageModePrivate];
      id<MTLBuffer> dst = [dev newBufferWithLength:count * stride options:MTLResourceStorageModeShared];
      require(dev && queue && event && src && dst, "allocations");
      memset(dst.contents, 0, dst.length);
      NSError *error = nil;
      MTLResidencySetDescriptor *desc = [MTLResidencySetDescriptor new];
      desc.initialCapacity = 2;
      id<MTLResidencySet> resident = [dev newResidencySetWithDescriptor:desc error:&error];
      require(resident && !error, "residency set");
      [resident addAllocations:(id<MTLAllocation>[]){src, dst} count:2];
      [resident commit];
      [queue addResidencySet:resident];
      id<MTL4CommandAllocator> allocator = [dev newCommandAllocator];
      NSMutableArray *commands = [NSMutableArray new];
      dispatch_group_t feedbacks = dispatch_group_create();
      __block _Atomic unsigned failures = 0;
      for (unsigned i = 0; i < count; i++) {
         for (unsigned phase = 0; phase < 2; phase++) {
            id<MTL4CommandBuffer> cmd = [dev newCommandBuffer];
            [cmd beginCommandBufferWithAllocator:allocator];
            id<MTL4ComputeCommandEncoder> enc = [cmd computeCommandEncoder];
            if (phase == 0)
               [enc fillBuffer:src range:NSMakeRange(i * stride, stride) value:(uint8_t)(i + 1)];
            else
               [enc copyFromBuffer:src sourceOffset:i * stride toBuffer:dst destinationOffset:i * stride size:stride];
            [enc endEncoding];
            [cmd endCommandBuffer];
            MTL4CommitOptions *options = [MTL4CommitOptions new];
            dispatch_group_enter(feedbacks);
            [options addFeedbackHandler:^(id<MTL4CommitFeedback> feedback) {
               if (feedback.error) {
                  fprintf(stderr, "GPU error: %s\n", feedback.error.localizedDescription.UTF8String);
                  atomic_fetch_add(&failures, 1);
               }
               dispatch_group_leave(feedbacks);
            }];
            [queue commit:&cmd count:1 options:options];
            [commands addObject:cmd];
            [cmd release];
            [options release];
            if (phase == 0) {
               [queue signalEvent:event value:i + 1];
               [queue waitForEvent:event value:i + 1];
            }
         }
      }
      [queue signalEvent:event value:count + 1];
      require([event waitUntilSignaledValue:count + 1 timeoutMS:30000], "final GPU signal");
      require(dispatch_group_wait(feedbacks, dispatch_time(DISPATCH_TIME_NOW, 30 * NSEC_PER_SEC)) == 0, "feedback drain");
      require(atomic_load(&failures) == 0, "GPU feedback");
      const unsigned char *bytes = dst.contents;
      for (unsigned i = 0; i < count; i++)
         for (unsigned j = 0; j < stride; j++)
            require(bytes[i * stride + j] == (unsigned char)(i + 1), "producer write visible after same-queue wait");
      printf("{\"same_queue_waits\":%u,\"checked_bytes\":%u,\"gpu_errors\":0,\"mismatches\":0}\n", count, count * stride);
      [queue removeResidencySet:resident];
      [commands release]; [allocator release]; [resident release]; [desc release];
      [dst release]; [src release]; [event release]; [queue release]; [dev release];
      dispatch_release(feedbacks);
   }
   return 0;
}
