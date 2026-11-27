/* SPDX-License-Identifier: MIT
 * CPU-only ownership/concurrency control; actual Metal output tests are separate.
 */
#include "../limen_metal4_cache.h"
#include <stdatomic.h>

static atomic_int live_pipelines;
@interface TestPipeline : NSObject @end
@implementation TestPipeline
- (instancetype)init { self = [super init]; if (self) atomic_fetch_add(&live_pipelines, 1); return self; }
- (void)dealloc { atomic_fetch_sub(&live_pipelines, 1); [super dealloc]; }
@end

@interface TestDevice : NSObject @end
@implementation TestDevice
- (NSUInteger)maximumConcurrentCompilationTaskCount { return 3; }
@end

/* Deliberately return from the native wait before the callback runs. The
 * wrapper must also wait for publication of the callback's retained values. */
@interface TestTask : NSObject @end
@implementation TestTask
- (void)waitUntilCompleted {}
@end

@interface TestCompiler : NSObject {
@public
   NSLock *lock;
   unsigned active, peak, builds;
   BOOL fail, no_task;
}
- (id)device;
- (id)build:(NSError **)error;
@end
@implementation TestCompiler
- (instancetype)init { self = [super init]; if (self) lock = [NSLock new]; return self; }
- (void)dealloc { [lock release]; [super dealloc]; }
- (id)device { return [[TestDevice new] autorelease]; }
- (id)build:(NSError **)error {
   [lock lock]; active++; builds++; peak = MAX(peak, active); [lock unlock];
   [NSThread sleepForTimeInterval:0.01];
   id pipeline = fail ? nil : [TestPipeline new];
   if (fail && error) *error = [NSError errorWithDomain:@"test" code:19 userInfo:nil];
   [lock lock]; active--; [lock unlock];
   return pipeline;
}
- (id)newComputePipelineStateWithDescriptor:(id)desc compilerTaskOptions:(id)options error:(NSError **)error {
   (void)desc; (void)options; return [self build:error];
}
- (id)newComputePipelineStateWithDescriptor:(id)desc compilerTaskOptions:(id)options
   completionHandler:(MTLNewComputePipelineStateCompletionHandler)done {
   (void)desc; (void)options;
   if (no_task) return nil;
   dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
      @autoreleasepool {
         NSError *error = nil; id pipeline = [self build:&error];
         done(pipeline, error); [pipeline release];
      }
   });
   return [TestTask new];
}
- (id)newRenderPipelineStateWithDescriptor:(id)desc compilerTaskOptions:(id)options error:(NSError **)error {
   return [self newComputePipelineStateWithDescriptor:desc compilerTaskOptions:options error:error];
}
- (id)newRenderPipelineStateWithDescriptor:(id)desc compilerTaskOptions:(id)options
   completionHandler:(MTLNewRenderPipelineStateCompletionHandler)done {
   return [self newComputePipelineStateWithDescriptor:desc compilerTaskOptions:options
      completionHandler:(MTLNewComputePipelineStateCompletionHandler)done];
}
- (id)newRenderPipelineStateWithDescriptor:(id)desc dynamicLinkingDescriptor:(id)link
   compilerTaskOptions:(id)options error:(NSError **)error {
   (void)link;
   return [self newRenderPipelineStateWithDescriptor:desc compilerTaskOptions:options error:error];
}
- (id)newRenderPipelineStateWithDescriptor:(id)desc dynamicLinkingDescriptor:(id)link
   compilerTaskOptions:(id)options completionHandler:(MTLNewRenderPipelineStateCompletionHandler)done {
   (void)link;
   return [self newRenderPipelineStateWithDescriptor:desc compilerTaskOptions:options completionHandler:done];
}
@end

static void *create(void *ptr)
{
   @autoreleasepool {
      TestCompiler *compiler = ptr;
      for (unsigned render = 0; render < 3; render++) {
         NSError *error = nil;
         id pipeline = render ? (id)limen_metal4_render_task((id)compiler, nil,
            render == 2 ? (id)@"linked-control" : nil, &error) :
            limen_metal4_compute_task((id)compiler, nil, &error);
         assert((pipeline != nil) == !compiler->fail);
         assert(!compiler->fail || error.code == 19);
         [pipeline release];
      }
   }
   return NULL;
}

int main(void)
{
   @autoreleasepool {
      for (unsigned async = 0; async < 2; async++) {
         for (unsigned fail = 0; fail < 2; fail++) {
            setenv("LIMEN_KK_METAL_ASYNC", async ? "1" : "0", 1);
            setenv("LIMEN_KK_METAL_INFLIGHT", "2", 1);
            TestCompiler *compiler = [TestCompiler new]; compiler->fail = fail;
            pthread_t threads[8];
            for (unsigned i = 0; i < 8; i++) assert(!pthread_create(&threads[i], NULL, create, compiler));
            for (unsigned i = 0; i < 8; i++) assert(!pthread_join(threads[i], NULL));
            assert(compiler->peak == 2 && compiler->active == 0);
            assert(atomic_load(&live_pipelines) == 0);
            [compiler release];
         }
      }
      setenv("LIMEN_KK_METAL_INFLIGHT", "0", 1);
      TestCompiler *compiler = [TestCompiler new];
      LimenMetal4Tasks *tasks = limen_metal4_tasks((id)compiler);
      assert(tasks->asynchronous && tasks->limit == 3);
      compiler->no_task = YES;
      assert(!limen_metal4_compute_task((id)compiler, nil, NULL));
      [compiler release];
   }
   puts("METAL_TASKS:sync/async success/error, admission, ownership, callback publication and nil-task pass");
   return 0;
}
