/* SPDX-License-Identifier: MIT. Assisted-by: LLM.
 * Private test-build capture: poll a per-process file in the selected cache.
 * Capture encoding, not only queue commits, and stop after two seconds or
 * 256 command buffers. No injection or change to the game's shader compiler.
 */
#pragma once
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <unistd.h>

static inline void limen_gpu_trigger_begin(id<MTLDevice> device)
{
#ifdef LIMEN_KK_TEST_GPU_TRIGGER
   static NSString *directory;
   static NSString *trigger;
   static BOOL initialized, active, finished;
   static double checked, started;
   static unsigned buffers;
   MTLCaptureManager *manager = [MTLCaptureManager sharedCaptureManager];
   @synchronized(manager) {
      if (finished) return;
      double now = NSProcessInfo.processInfo.systemUptime;
      if (active) {
         if (now - started >= 2.0 || buffers >= 256) {
            [manager stopCapture];
            active = NO;
            finished = YES;
            fprintf(stderr, "LIMEN_GPU_CAPTURE:worker=%d:stopped=1:buffers=%u:seconds=%.3f\n",
                    getpid(), buffers, now - started);
         } else buffers++;
         return;
      }
      if (now - checked < 0.1) return;
      checked = now;
      NSFileManager *fm = NSFileManager.defaultManager;
      if (!initialized) {
         initialized = YES;
         const char *cache = getenv("LIMEN_KK_METAL_CACHE_DIR");
         if (!cache || !*cache || !strcmp(cache, "0")) { finished = YES; return; }
         directory = [[@(cache) stringByAppendingPathComponent:@"gpu-capture"] retain];
         if (![fm createDirectoryAtPath:directory withIntermediateDirectories:YES
                            attributes:@{NSFilePosixPermissions:@0700} error:NULL]) {
            finished = YES;
            fprintf(stderr, "LIMEN_GPU_CAPTURE:worker=%d:disabled=create-directory\n", getpid());
            return;
         }
         trigger = [[directory stringByAppendingPathComponent:
                     [NSString stringWithFormat:@"capture-next-%d", getpid()]] retain];
         fprintf(stderr, "LIMEN_GPU_CAPTURE:worker=%d:trigger=%s\n", getpid(), trigger.fileSystemRepresentation);
      }
      if (![fm removeItemAtPath:trigger error:NULL]) return;
      if (manager.isCapturing) {
         fprintf(stderr, "LIMEN_GPU_CAPTURE:worker=%d:failed=already-capturing\n", getpid());
         return;
      }
      MTLCaptureDescriptor *desc = [[MTLCaptureDescriptor new] autorelease];
      desc.captureObject = device;
      desc.destination = MTLCaptureDestinationGPUTraceDocument;
      NSString *path = [directory stringByAppendingPathComponent:
          [NSString stringWithFormat:@"worker-%d-%@.gputrace", getpid(), NSUUID.UUID.UUIDString]];
      desc.outputURL = [NSURL fileURLWithPath:path];
      NSError *error = nil;
      active = [manager startCaptureWithDescriptor:desc error:&error];
      if (active) {
         started = now;
         buffers = 1;
         fprintf(stderr, "LIMEN_GPU_CAPTURE:worker=%d:started=1:path=%s\n", getpid(), path.fileSystemRepresentation);
      } else {
         fprintf(stderr, "LIMEN_GPU_CAPTURE:worker=%d:failed=%s\n", getpid(), error.localizedDescription.UTF8String);
      }
   }
#else
   (void)device;
#endif
}
