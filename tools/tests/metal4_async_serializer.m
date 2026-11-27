/* SPDX-License-Identifier: MIT. Assisted-by: LLM.
 * Real Metal 4 gate: requested async compiles through Limen's archive cache.
 * On macOS 27.0.1 an MTL4CompilerTask on a compiler with a pipeline data set
 * serializer crashes Metal's request encoder for libraries created from data.
 * Usage: metal4_async_serializer <fresh.metallib> <cache-dir|0> <expect-async:0|1>
 */
#include "limen_metal4_cache.h"
#include <assert.h>

int main(int argc, char **argv)
{
   assert(argc == 4);
   setenv("LIMEN_KK_METAL_CACHE_DIR", argv[2], 1);
   setenv("LIMEN_KK_METAL_ASYNC", "1", 1);
   const int expect_async = atoi(argv[3]);
   @autoreleasepool {
      id<MTLDevice> device = MTLCreateSystemDefaultDevice();
      assert(device);
      MTL4CompilerDescriptor *compilerDesc = [[[MTL4CompilerDescriptor alloc] init] autorelease];
      LimenMetal4Cache *cache = [[[LimenMetal4Cache alloc] initWithDevice:device descriptor:compilerDesc] autorelease];
      NSError *error = nil;
      id<MTL4Compiler> compiler = [device newCompilerWithDescriptor:compilerDesc error:&error];
      assert(compiler);
      objc_setAssociatedObject(compiler, &limen_metal4_cache_key, cache, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
      LimenMetal4Tasks *tasks = limen_metal4_tasks(compiler);
      assert(tasks->asynchronous == (BOOL)expect_async);
      NSData *bytes = [NSData dataWithContentsOfFile:@(argv[1])];
      assert(bytes.length);
      unsigned built = 0;
      for (unsigned i = 0; i < 24; i++) {
         @autoreleasepool {
            /* KK's internal libraries: created from data, released right after. */
            dispatch_data_t data = dispatch_data_create(bytes.bytes, bytes.length, NULL,
                                                        DISPATCH_DATA_DESTRUCTOR_DEFAULT);
            id<MTLLibrary> library = [device newLibraryWithData:data error:&error];
            dispatch_release(data);
            assert(library);
            MTL4LibraryFunctionDescriptor *function = [[MTL4LibraryFunctionDescriptor new] autorelease];
            function.library = library; function.name = @"limen_async_gate";
            MTL4ComputePipelineDescriptor *desc = [[MTL4ComputePipelineDescriptor new] autorelease];
            desc.computeFunctionDescriptor = function;
            desc.maxTotalThreadsPerThreadgroup = 64 * (1 + i % 4);
            id<MTLComputePipelineState> pipeline = limen_metal4_compute(compiler, desc, &error);
            if (pipeline) built++;
            [pipeline release];
            [library release];
         }
      }
      /* Let any deferred request reach Metal's connection queue. */
      usleep(300000);
      assert(built == 24);
      printf("METAL4_ASYNC_SERIALIZER_PASS:serializer=%d:async=%d:pipelines=%u\n",
             compiler.pipelineDataSetSerializer != nil, tasks->asynchronous, built);
      [compiler release];
   }
   return 0;
}
