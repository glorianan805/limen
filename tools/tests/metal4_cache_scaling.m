/* More than the former 16 segments; indexed lookup and exact GPU values. */
#include "limen_metal4_cache.h"
#include <assert.h>

static int compare_double(const void *a, const void *b)
{
   double x = *(const double *)a, y = *(const double *)b;
   return (x > y) - (x < y);
}

int main(int argc, char **argv)
{
   assert(argc == 3 || argc == 4);
   setenv("LIMEN_KK_METAL_CACHE_DIR", argv[1], 1);
   @autoreleasepool {
      id<MTLDevice> device = MTLCreateSystemDefaultDevice(); assert(device);
      MTL4CompilerDescriptor *descriptor = [[[MTL4CompilerDescriptor alloc] init] autorelease];
      LimenMetal4Cache *cache = [[[LimenMetal4Cache alloc] initWithDevice:device descriptor:descriptor] autorelease];
      NSError *error = nil;
      id<MTL4Compiler> compiler = [device newCompilerWithDescriptor:descriptor error:&error]; assert(compiler);
      objc_setAssociatedObject(compiler, &limen_metal4_cache_key, cache, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
      NSMutableString *source = [NSMutableString stringWithString:@"#include <metal_stdlib>\nusing namespace metal;\n"];
      for (unsigned i = 0; i < 40; i++)
         [source appendFormat:@"kernel void segment_%u(device uint *out [[buffer(0)]], uint tid [[thread_position_in_grid]]) { out[tid] = tid * 3 + %uu; }\n", i, i];
      MTL4LibraryDescriptor *libraryDesc = [[[MTL4LibraryDescriptor alloc] init] autorelease];
      libraryDesc.source = source;
      libraryDesc.options = [[[MTLCompileOptions alloc] init] autorelease];
      libraryDesc.options.languageVersion = MTLLanguageVersion3_2;
      id<MTLLibrary> library = [compiler newLibraryWithDescriptor:libraryDesc error:&error]; assert(library);
      limen_metal4_tag_library(library, libraryDesc.source, libraryDesc.options);
      id<MTLCommandQueue> queue = [device newCommandQueue];
      id<MTLBuffer> output = [device newBufferWithLength:64 options:MTLResourceStorageModeShared];
      BOOL warm = !strcmp(argv[2], "warm");
      BOOL benchmark = argc == 4 && warm;
      if (warm) assert(cache->archives.count == 40);
      double latency[40];
      double linearLatency[40]; unsigned linearProbes = 0;
      for (unsigned i = 0; i < 40; i++) {
         MTL4LibraryFunctionDescriptor *function = [[[MTL4LibraryFunctionDescriptor alloc] init] autorelease];
         function.library = library;
         function.name = [NSString stringWithFormat:@"segment_%u", i];
         MTL4ComputePipelineDescriptor *pipelineDesc = [[[MTL4ComputePipelineDescriptor alloc] init] autorelease];
         pipelineDesc.computeFunctionDescriptor = function;
         NSString *key = limen_metal4_source_key([@"compute:" stringByAppendingString:limen_metal4_function_selector(function)]);
         assert(limen_metal4_candidates(cache, key).count == (warm ? 1 : 0));
         double start = limen_metal4_clock();
         id<MTLComputePipelineState> pipeline = limen_metal4_compute(compiler, pipelineDesc, &error); assert(pipeline);
         latency[i] = (limen_metal4_clock() - start) * 1000;
         if (benchmark) {
            start = limen_metal4_clock();
            id<MTLComputePipelineState> baseline = nil;
            for (id<MTL4Archive> archive in cache->archives) {
               linearProbes++;
               baseline = [archive newComputePipelineStateWithDescriptor:pipelineDesc error:NULL];
               if (baseline) break;
            }
            linearLatency[i] = (limen_metal4_clock() - start) * 1000;
            assert(baseline); [baseline release];
         }
         id<MTLCommandBuffer> command = [queue commandBuffer];
         id<MTLComputeCommandEncoder> encoder = [command computeCommandEncoder];
         [encoder setComputePipelineState:pipeline]; [encoder setBuffer:output offset:0 atIndex:0];
         [encoder dispatchThreads:MTLSizeMake(16, 1, 1) threadsPerThreadgroup:MTLSizeMake(16, 1, 1)];
         [encoder endEncoding]; [command commit]; [command waitUntilCompleted];
         assert(command.status == MTLCommandBufferStatusCompleted);
         for (unsigned j = 0; j < 16; j++) assert(((uint32_t *)output.contents)[j] == j * 3 + i);
         [pipeline release];
         if (!warm) [cache flush];
      }
      assert(cache->archives.count == 40 && cache->misses == 0);
      qsort(latency, 40, sizeof(double), compare_double);
      printf("METAL4_SCALING_PASS:mode=%s:segments=40:values=640:p50_ms=%.6f:p95_ms=%.6f:max_ms=%.6f\n",
         argv[2], latency[20], latency[38], latency[39]);
      if (benchmark) {
         qsort(linearLatency, 40, sizeof(double), compare_double);
         double start = limen_metal4_clock();
         for (unsigned i = 0; i < 256; i++) {
            id<MTLLibrary> library = [compiler newLibraryWithDescriptor:libraryDesc error:&error];
            assert(library); [library release];
         }
         double rawMs = (limen_metal4_clock() - start) * 1000 / 256;
         printf("METAL4_SCALING_BASELINE:linear_probes=%u:indexed_probes=40:linear_p50_ms=%.6f:linear_p95_ms=%.6f:library_raw_mean_ms=%.6f\n",
            linearProbes, linearLatency[20], linearLatency[38], rawMs);
      }
      [library release];
      [output release]; [queue release]; [compiler release]; [device release];
   }
}
