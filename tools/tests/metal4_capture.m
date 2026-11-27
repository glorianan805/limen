/* SPDX-License-Identifier: MIT. Assisted-by: LLM.
 * Real Metal gate for metal-tt input capture (tools/limen_metal4_capture.h).
 *
 *   metal4_capture capture <source.metal> <data.metallib> <cache-dir>
 *      Builds compute and render pipelines through Limen's archive cache with
 *      LIMEN_KK_METAL_CAPTURE=1, from a source library and a data library.
 *   metal4_capture lookup <source.metal> <data.metallib> <archive.metalarc>
 *      With no Limen cache, compiles the same libraries afresh and checks that
 *      every captured pipeline is in the archive and an uncaptured one is not.
 */
#include "limen_metal4_cache.h"
#include <assert.h>

static const NSUInteger limen_capture_threads[] = {32, 64, 128};

static id<MTLLibrary> data_library(id<MTLDevice> device, const char *path)
{
   NSData *bytes = [NSData dataWithContentsOfFile:@(path)];
   assert(bytes.length);
   dispatch_data_t data = dispatch_data_create(bytes.bytes, bytes.length, NULL, DISPATCH_DATA_DESTRUCTOR_DEFAULT);
   NSError *error = nil;
   id<MTLLibrary> library = [device newLibraryWithData:data error:&error];
   dispatch_release(data);
   assert(library);
   return library;
}

static MTL4ComputePipelineDescriptor *compute(id<MTLLibrary> library, NSString *name, NSUInteger threads)
{
   MTL4LibraryFunctionDescriptor *function = [[MTL4LibraryFunctionDescriptor new] autorelease];
   function.library = library; function.name = name;
   MTL4ComputePipelineDescriptor *desc = [[MTL4ComputePipelineDescriptor new] autorelease];
   desc.computeFunctionDescriptor = function;
   desc.maxTotalThreadsPerThreadgroup = threads;
   return desc;
}

static MTL4RenderPipelineDescriptor *render(id<MTLLibrary> library, MTLPixelFormat format)
{
   MTL4LibraryFunctionDescriptor *vertex = [[MTL4LibraryFunctionDescriptor new] autorelease];
   vertex.library = library; vertex.name = @"limen_capture_vertex";
   MTL4LibraryFunctionDescriptor *fragment = [[MTL4LibraryFunctionDescriptor new] autorelease];
   fragment.library = library; fragment.name = @"limen_capture_fragment";
   MTL4RenderPipelineDescriptor *desc = [[MTL4RenderPipelineDescriptor new] autorelease];
   desc.vertexFunctionDescriptor = vertex;
   desc.fragmentFunctionDescriptor = fragment;
   desc.colorAttachments[0].pixelFormat = format;
   return desc;
}

int main(int argc, char **argv)
{
   assert(argc == 5);
   BOOL capture = !strcmp(argv[1], "capture");
   assert(capture || !strcmp(argv[1], "lookup"));
   @autoreleasepool {
      id<MTLDevice> device = MTLCreateSystemDefaultDevice();
      assert(device);
      NSString *source = [NSString stringWithContentsOfFile:@(argv[2]) encoding:NSUTF8StringEncoding error:NULL];
      assert(source.length);
      NSError *error = nil;
      if (capture) {
         setenv("LIMEN_KK_METAL_CACHE_DIR", argv[4], 1);
         setenv("LIMEN_KK_METAL_CAPTURE", "1", 1);
         MTL4CompilerDescriptor *compilerDesc = [[[MTL4CompilerDescriptor alloc] init] autorelease];
         LimenMetal4Cache *cache = [[LimenMetal4Cache alloc] initWithDevice:device descriptor:compilerDesc];
         assert(limen_metal4_capture(cache));
         id<MTL4Compiler> compiler = [device newCompilerWithDescriptor:compilerDesc error:&error];
         assert(compiler);
         objc_setAssociatedObject(compiler, &limen_metal4_cache_key, cache, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
         id<MTLLibrary> fromSource = limen_metal4_library(compiler, source, MTLLanguageVersion3_2,
            MTLMathModeSafe, MTLMathFloatingPointFunctionsFast, &error);
         assert(fromSource);
         unsigned built = 0;
         for (unsigned i = 0; i < 3; i++) {
            @autoreleasepool {
               /* KK creates a fresh data library per pipeline and releases it. */
               id<MTLLibrary> fromData = data_library(device, argv[3]);
               id pipeline = limen_metal4_compute(compiler, compute(fromData, @"limen_capture_data", limen_capture_threads[i]), &error);
               built += pipeline != nil; [pipeline release]; [fromData release];
               pipeline = limen_metal4_compute(compiler, compute(fromSource, @"limen_capture_kernel", limen_capture_threads[i]), &error);
               built += pipeline != nil; [pipeline release];
            }
         }
         id pipeline = limen_metal4_render(compiler, render(fromSource, MTLPixelFormatBGRA8Unorm), &error);
         built += pipeline != nil; [pipeline release];
         assert(built == 7);
         [fromSource release];
         [cache flush];
         printf("METAL4_CAPTURE_PASS:mode=capture:architecture=%s:pipelines=%u\n",
                device.architecture.name.UTF8String, built);
         [compiler release];
         [cache release];
      } else {
         setenv("LIMEN_KK_METAL_CACHE_DIR", "0", 1);
         id<MTL4Archive> archive = [device newArchiveWithURL:[NSURL fileURLWithPath:@(argv[4])] error:&error];
         assert(archive);
         id<MTL4Compiler> compiler = [device newCompilerWithDescriptor:[[MTL4CompilerDescriptor new] autorelease] error:&error];
         MTL4LibraryDescriptor *libraryDesc = [[MTL4LibraryDescriptor new] autorelease];
         MTLCompileOptions *options = [[MTLCompileOptions new] autorelease];
         options.languageVersion = MTLLanguageVersion3_2;
         options.mathMode = MTLMathModeSafe;
         options.mathFloatingPointFunctions = MTLMathFloatingPointFunctionsFast;
         libraryDesc.source = source; libraryDesc.options = options;
         id<MTLLibrary> fromSource = [compiler newLibraryWithDescriptor:libraryDesc error:&error];
         id<MTLLibrary> fromData = data_library(device, argv[3]);
         assert(fromSource);
         unsigned hits = 0;
         for (unsigned i = 0; i < 3; i++) {
            id p = [archive newComputePipelineStateWithDescriptor:compute(fromData, @"limen_capture_data", limen_capture_threads[i]) error:NULL];
            hits += p != nil; [p release];
            p = [archive newComputePipelineStateWithDescriptor:compute(fromSource, @"limen_capture_kernel", limen_capture_threads[i]) error:NULL];
            hits += p != nil; [p release];
         }
         id p = [archive newRenderPipelineStateWithDescriptor:render(fromSource, MTLPixelFormatBGRA8Unorm) error:NULL];
         hits += p != nil; [p release];
         /* Controls: state that was never captured must miss. */
         id control = [archive newComputePipelineStateWithDescriptor:compute(fromSource, @"limen_capture_kernel", 256) error:NULL];
         id renderControl = [archive newRenderPipelineStateWithDescriptor:render(fromSource, MTLPixelFormatRGBA16Float) error:NULL];
         printf("METAL4_CAPTURE_PASS:mode=lookup:hits=%u:control-hits=%d\n", hits,
                (control != nil) + (renderControl != nil));
         assert(hits == 7 && !control && !renderControl);
         [control release]; [renderControl release];
         [fromSource release]; [fromData release]; [compiler release]; [archive release];
      }
   }
   return 0;
}
