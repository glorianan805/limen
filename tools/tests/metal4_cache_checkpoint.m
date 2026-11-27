/* Quiescent checkpoint under parallel PSO creation; offscreen correctness. */
#include "limen_metal4_cache.h"
#include <assert.h>
#include <pthread.h>

struct work {
   id<MTL4Compiler> compiler;
   id<MTLLibrary> library;
   MTL4LibraryDescriptor *libraryDesc;
   id<MTLComputePipelineState> selected[2];
};
struct thread_work { struct work *work; unsigned index; };
static void *create_pipelines(void *opaque)
{
   struct thread_work *thread = opaque;
   @autoreleasepool {
      for (unsigned i=thread->index; i<130; i+=4) {
         LimenMetal4Cache *cache = limen_metal4_cache(thread->work->compiler);
         [cache begin];
         NSError *libraryError = nil;
         id<MTLLibrary> library = [thread->work->compiler newLibraryWithDescriptor:thread->work->libraryDesc error:&libraryError];
         limen_metal4_tag_library(library, thread->work->libraryDesc.source, thread->work->libraryDesc.options);
         [cache end:NO];
         assert(library);
         MTL4LibraryFunctionDescriptor *fn = [[[MTL4LibraryFunctionDescriptor alloc] init] autorelease];
         fn.library = library;
         fn.name = [NSString stringWithFormat:@"checkpoint_%u",i];
         MTL4ComputePipelineDescriptor *desc = [[[MTL4ComputePipelineDescriptor alloc] init] autorelease];
         desc.computeFunctionDescriptor = fn;
         NSError *error = nil;
         id<MTLComputePipelineState> pipeline = limen_metal4_compute(thread->work->compiler,desc,&error);
         assert(pipeline);
         if (i==0 || i==129) thread->work->selected[i==129] = pipeline;
         else [pipeline release];
         [library release];
      }
   }
   return NULL;
}
int main(int argc,char **argv)
{
   assert(argc==3); setenv("LIMEN_KK_METAL_CACHE_DIR",argv[1],1);
   @autoreleasepool {
      id<MTLDevice> device = MTLCreateSystemDefaultDevice(); assert(device);
      MTL4CompilerDescriptor *desc = [[[MTL4CompilerDescriptor alloc] init] autorelease];
      LimenMetal4Cache *cache = [[[LimenMetal4Cache alloc] initWithDevice:device descriptor:desc] autorelease];
      NSError *error = nil;
      struct work work = {0};
      work.compiler = [device newCompilerWithDescriptor:desc error:&error]; assert(work.compiler);
      objc_setAssociatedObject(work.compiler,&limen_metal4_cache_key,cache,OBJC_ASSOCIATION_RETAIN_NONATOMIC);
      NSMutableString *source = [NSMutableString stringWithString:@"#include <metal_stdlib>\nusing namespace metal;\n"];
      for(unsigned i=0;i<130;i++) [source appendFormat:@"kernel void checkpoint_%u(device uint *out [[buffer(0)]],uint tid [[thread_position_in_grid]]) {out[tid]=tid*7+%uu;}\n",i,i];
      MTL4LibraryDescriptor *libDesc = [[[MTL4LibraryDescriptor alloc] init] autorelease];
      libDesc.source = source;
      libDesc.options = [[[MTLCompileOptions alloc] init] autorelease];
      libDesc.options.languageVersion = MTLLanguageVersion3_2;
      work.libraryDesc = libDesc;
      work.library = [work.compiler newLibraryWithDescriptor:libDesc error:&error]; assert(work.library);
      /* Simulate the earlier 384 misses and elapsed minute, then drive the
       * actual threshold crossing with parallel creates, without a sleep.
       */
      if (!strcmp(argv[2], "cold")) {
         cache->misses = 384;
         cache->lastCheckpoint = 0;
         cache->idleSeconds = 0.01;
      }
      pthread_t threads[4]; struct thread_work thread_work[4];
      for(unsigned i=0;i<4;i++) { thread_work[i]=(struct thread_work){&work,i}; assert(!pthread_create(&threads[i],NULL,create_pipelines,&thread_work[i])); }
      for(unsigned i=0;i<4;i++) assert(!pthread_join(threads[i],NULL));
      [cache->gate lock];
      /* Drive the time deadline for the small tail after the 128-PSO save. */
      cache->lastCheckpoint = limen_metal4_clock()-16;
      [cache->gate broadcast];
      NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:5];
      while (cache->checkpointWorkerRunning)
         assert([cache->gate waitUntilDate:deadline]);
      [cache->gate unlock];
      assert(cache->active==0 && !cache->flushing && !cache->checkpoint);
      assert(cache->archives.count>0 && cache->misses<128);
      if(!strcmp(argv[2],"warm")) assert(cache->misses==0);
      id<MTLCommandQueue> queue = [device newCommandQueue];
      id<MTLBuffer> output = [device newBufferWithLength:64 options:MTLResourceStorageModeShared];
      for(unsigned selected=0;selected<2;selected++) {
         id<MTLCommandBuffer> command = [queue commandBuffer];
         id<MTLComputeCommandEncoder> encoder = [command computeCommandEncoder];
         [encoder setComputePipelineState:work.selected[selected]];
         [encoder setBuffer:output offset:0 atIndex:0];
         [encoder dispatchThreads:MTLSizeMake(16,1,1) threadsPerThreadgroup:MTLSizeMake(16,1,1)];
         [encoder endEncoding]; [command commit]; [command waitUntilCompleted];
         assert(command.status==MTLCommandBufferStatusCompleted);
         uint32_t *values=output.contents;
         for(unsigned i=0;i<16;i++) assert(values[i]==i*7+(selected?129:0));
         [work.selected[selected] release];
      }
      puts("METAL4_CHECKPOINT_PASS:threads=4:pipelines=130:archive-before-release=1:values=32");
      [cache flush];
      [output release]; [queue release]; [work.library release]; [work.compiler release]; [device release];
   }
}
