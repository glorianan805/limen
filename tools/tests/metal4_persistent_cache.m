/* Separate-process PSO archive correctness; no elapsed-time assertions. */
#ifndef LIMEN_KK_CODEGEN_ID
#define LIMEN_KK_CODEGEN_ID dfb525a51ea0b3148810185fd499e867d28d42b41d2ac2bf856ff758bebaf7fe
#endif
#include "limen_metal4_cache.h"
#include <assert.h>

#ifdef LIMEN_TEST_OS_BUILD
static NSString *test_os_build(id self, SEL selector)
{
   (void)self; (void)selector;
   return @"Version 27.0.1 (Build different-test-build)";
}
#endif

int main(int argc, char **argv)
{
   assert(argc == 3 || argc == 4);
#ifdef LIMEN_TEST_OS_BUILD
   method_setImplementation(class_getInstanceMethod(object_getClass(NSProcessInfo.processInfo),
      @selector(operatingSystemVersionString)), (IMP)test_os_build);
   assert([NSProcessInfo.processInfo.operatingSystemVersionString containsString:@"different-test-build"]);
#endif
#ifdef LIMEN_TEST_DRIVER_NAMESPACE
   puts("METAL4_TEST_DIFFERENT_DRIVER_BYTES");
#endif
   setenv("LIMEN_KK_METAL_CACHE_DIR", argv[1], 1);
   @autoreleasepool {
      id<MTLDevice> device = MTLCreateSystemDefaultDevice();
      assert(device);
      MTL4CompilerDescriptor *compilerDesc = [[[MTL4CompilerDescriptor alloc] init] autorelease];
      LimenMetal4Cache *cache = [[[LimenMetal4Cache alloc] initWithDevice:device descriptor:compilerDesc] autorelease];
      NSError *error = nil;
      id<MTL4Compiler> compiler = [device newCompilerWithDescriptor:compilerDesc error:&error];
      assert(compiler);
      objc_setAssociatedObject(compiler, &limen_metal4_cache_key, cache, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
      MTL4LibraryDescriptor *libraryDesc = [[[MTL4LibraryDescriptor alloc] init] autorelease];
      libraryDesc.source = @"#include <metal_stdlib>\nusing namespace metal; kernel void cache_test(device uint *out [[buffer(0)]],uint tid [[thread_position_in_grid]]) {out[tid]=tid*7+19;} vertex float4 cache_vs(uint id [[vertex_id]]) {float2 p[3]={float2(-1,-1),float2(3,-1),float2(-1,3)};return float4(p[id],0,1);} fragment float4 cache_fs(){return float4(0.25,0.5,0.75,1);}";
      libraryDesc.options = [[[MTLCompileOptions alloc] init] autorelease];
      libraryDesc.options.languageVersion = MTLLanguageVersion3_2;
      id<MTLLibrary> library = limen_metal4_library(compiler, libraryDesc.source,
         libraryDesc.options.languageVersion, libraryDesc.options.mathMode,
         libraryDesc.options.mathFloatingPointFunctions, &error);
      assert(library);
      id<MTLLibrary> repeated = limen_metal4_library(compiler, libraryDesc.source,
         libraryDesc.options.languageVersion, libraryDesc.options.mathMode,
         libraryDesc.options.mathFloatingPointFunctions, &error);
      assert(repeated == library && cache->sourceHits == 1);
      LimenMetal4SourceDisk *disk = limen_metal4_source_disk(cache);
      assert(cache->sourceCalls + disk->hits == 1);
      printf("METAL4_SOURCE_DISK_PASS:calls=%llu:hits=%llu:misses=%llu:rejected=%llu\n",
         (unsigned long long)cache->sourceCalls, (unsigned long long)disk->hits,
         (unsigned long long)disk->misses, (unsigned long long)disk->rejected);
      [repeated release];
      if (getenv("LIMEN_TEST_LIBRARY_BENCH")) {
         const unsigned iterations = 1000;
         double started = limen_metal4_clock();
         for (unsigned i = 0; i < iterations; i++) {
            id cached = limen_metal4_library(compiler, libraryDesc.source,
               libraryDesc.options.languageVersion, libraryDesc.options.mathMode,
               libraryDesc.options.mathFloatingPointFunctions, &error);
            assert(cached); [cached release];
         }
         double cachedMeanMs = (limen_metal4_clock()-started)*1000/iterations;
         started = limen_metal4_clock();
         for (unsigned i = 0; i < iterations; i++) {
            MTLCompileOptions *opts = [[[MTLCompileOptions alloc] init] autorelease];
            opts.languageVersion = libraryDesc.options.languageVersion;
            opts.mathMode = libraryDesc.options.mathMode;
            opts.mathFloatingPointFunctions = libraryDesc.options.mathFloatingPointFunctions;
            MTL4LibraryDescriptor *desc = [[[MTL4LibraryDescriptor alloc] init] autorelease];
            desc.source = libraryDesc.source; desc.options = opts;
            id raw = [compiler newLibraryWithDescriptor:desc error:&error];
            assert(raw); limen_metal4_tag_library(raw, desc.source, opts); [raw release];
         }
         printf("METAL4_SOURCE_BENCH:iterations=1000:cached-mean-ms=%.6f:prior-path-mean-ms=%.6f\n",
            cachedMeanMs, (limen_metal4_clock()-started)*1000/iterations);
      }
      MTL4LibraryFunctionDescriptor *function = [[[MTL4LibraryFunctionDescriptor alloc] init] autorelease];
      function.library = library; function.name = @"cache_test";
      MTL4ComputePipelineDescriptor *desc = [[[MTL4ComputePipelineDescriptor alloc] init] autorelease];
      desc.computeFunctionDescriptor = function;
      id<MTLComputePipelineState> pipeline = limen_metal4_compute(compiler, desc, &error);
      assert(pipeline);
      bool warm = strcmp(argv[2], "warm") == 0;
      assert(warm ? (cache->archives.count > 0 && cache->misses == 0) : cache->misses == 1);
      id<MTLBuffer> output = [device newBufferWithLength:16*sizeof(uint32_t) options:MTLResourceStorageModeShared];
      id<MTLCommandQueue> queue = [device newCommandQueue];
      id<MTLCommandBuffer> command = [queue commandBuffer];
      id<MTLComputeCommandEncoder> encoder = [command computeCommandEncoder];
      [encoder setComputePipelineState:pipeline]; [encoder setBuffer:output offset:0 atIndex:0];
      [encoder dispatchThreads:MTLSizeMake(16,1,1) threadsPerThreadgroup:MTLSizeMake(16,1,1)];
      [encoder endEncoding]; [command commit]; [command waitUntilCompleted];
      assert(command.status == MTLCommandBufferStatusCompleted);
      uint32_t *values = output.contents;
      for (uint32_t i=0; i<16; i++) assert(values[i] == i*7+19);
      MTL4LibraryFunctionDescriptor *vs = [[[MTL4LibraryFunctionDescriptor alloc] init] autorelease];
      vs.library = library; vs.name = @"cache_vs";
      MTL4LibraryFunctionDescriptor *fs = [[[MTL4LibraryFunctionDescriptor alloc] init] autorelease];
      fs.library = library; fs.name = @"cache_fs";
      MTL4RenderPipelineDescriptor *renderDesc = [[[MTL4RenderPipelineDescriptor alloc] init] autorelease];
      renderDesc.vertexFunctionDescriptor = vs; renderDesc.fragmentFunctionDescriptor = fs;
      renderDesc.colorAttachments[0].pixelFormat = MTLPixelFormatRGBA8Unorm;
      id<MTLRenderPipelineState> render = limen_metal4_render(compiler, renderDesc, &error);
      assert(render);
      assert(warm ? cache->misses == 0 : cache->misses == 2);
      MTLTextureDescriptor *textureDesc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:4 height:4 mipmapped:NO];
      textureDesc.storageMode = MTLStorageModeShared; textureDesc.usage = MTLTextureUsageRenderTarget;
      id<MTLTexture> texture = [device newTextureWithDescriptor:textureDesc];
      MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
      pass.colorAttachments[0].texture = texture;
      pass.colorAttachments[0].loadAction = MTLLoadActionClear;
      pass.colorAttachments[0].storeAction = MTLStoreActionStore;
      id<MTLCommandBuffer> draw = [queue commandBuffer];
      id<MTLRenderCommandEncoder> raster = [draw renderCommandEncoderWithDescriptor:pass];
      [raster setRenderPipelineState:render]; [raster drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
      [raster endEncoding]; [draw commit]; [draw waitUntilCompleted];
      assert(draw.status == MTLCommandBufferStatusCompleted);
      uint8_t pixels[64]; [texture getBytes:pixels bytesPerRow:16 fromRegion:MTLRegionMake2D(0,0,4,4) mipmapLevel:0];
      for (uint32_t i=0; i<16; i++) {
         assert(pixels[i*4] == 64 && pixels[i*4+1] == 128 && pixels[i*4+2] == 191 && pixels[i*4+3] == 255);
      }
      if (argc == 4 && strcmp(argv[3], "miss") == 0) {
         assert(warm);
         libraryDesc.source = @"#include <metal_stdlib>\nusing namespace metal; kernel void cache_miss_fixture(device uint *out [[buffer(0)]],uint tid [[thread_position_in_grid]]) {out[tid]=tid*7+23;}";
         id<MTLLibrary> changed = limen_metal4_library(compiler, libraryDesc.source,
            libraryDesc.options.languageVersion, libraryDesc.options.mathMode,
            libraryDesc.options.mathFloatingPointFunctions, &error);
         assert(changed);
         function.library = changed; function.name = @"cache_miss_fixture";
         desc.computeFunctionDescriptor = function;
         id<MTLComputePipelineState> missed = limen_metal4_compute(compiler, desc, &error);
         assert(missed && cache->misses == 1);
         id<MTLCommandBuffer> dispatch = [queue commandBuffer];
         id<MTLComputeCommandEncoder> changedEncoder = [dispatch computeCommandEncoder];
         [changedEncoder setComputePipelineState:missed]; [changedEncoder setBuffer:output offset:0 atIndex:0];
         [changedEncoder dispatchThreads:MTLSizeMake(16,1,1) threadsPerThreadgroup:MTLSizeMake(16,1,1)];
         [changedEncoder endEncoding]; [dispatch commit]; [dispatch waitUntilCompleted];
         assert(dispatch.status == MTLCommandBufferStatusCompleted);
         for (uint32_t i=0; i<16; i++) assert(values[i] == i*7+23);
         puts("METAL4_REPEAT_MISS_PASS:new-function:verified-values=16");
         [missed release]; [changed release];
      }
      [cache flush];
      fprintf(stdout, "METAL4_CACHE_PASS:mode=%s:archive-hit=%d:values=16:pixels=16\n", argv[2], warm);
      [render release]; [texture release];
      [queue release]; [output release]; [pipeline release]; [library release]; [compiler release]; [device release];
   }
}
