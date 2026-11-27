/* Native feasibility control: one binary fragment body, two PSO states.
 * This tests offscreen pixels, not Vulkan GPL or linking performance.
 */
#import <Metal/Metal.h>
#include <stdio.h>
#include <stdlib.h>

static void require(bool ok, NSString *operation, NSError *error)
{
   if (!ok) {
      fprintf(stderr, "%s: %s\n", operation.UTF8String,
              error ? error.localizedDescription.UTF8String : "failed");
      exit(1);
   }
}

static id<MTLLibrary> library(id<MTL4Compiler> compiler, NSString *source)
{
   MTL4LibraryDescriptor *desc = [MTL4LibraryDescriptor new];
   desc.source = source;
   desc.options = [MTLCompileOptions new];
   desc.options.languageVersion = MTLLanguageVersion4_0;
   NSError *error = nil;
   id<MTLLibrary> lib = [compiler newLibraryWithDescriptor:desc error:&error];
   require(lib != nil, @"source library", error);
   return lib;
}

static MTL4LibraryFunctionDescriptor *function(id<MTLLibrary> lib, NSString *name)
{
   MTL4LibraryFunctionDescriptor *desc = [MTL4LibraryFunctionDescriptor new];
   desc.library = lib;
   desc.name = name;
   return desc;
}

int main(void)
{
   @autoreleasepool {
      id<MTLDevice> device = MTLCreateSystemDefaultDevice();
      require(device != nil && [device supportsFamily:MTLGPUFamilyMetal4],
              @"Metal 4 device", nil);
      NSError *error = nil;
      id<MTL4Compiler> compiler = [device newCompilerWithDescriptor:[MTL4CompilerDescriptor new]
                                                            error:&error];
      require(compiler != nil, @"compiler", error);
      id<MTLLibrary> body = library(compiler,
         @"#include <metal_stdlib>\nusing namespace metal;\n"
          "[[visible]] float4 gpl_body(float4 c) { return float4(c.zyx, 0.5f); }\n");
      MTL4BinaryFunctionDescriptor *binaryDesc = [MTL4BinaryFunctionDescriptor new];
      binaryDesc.name = @"gpl_body";
      binaryDesc.functionDescriptor = function(body, @"gpl_body");
      binaryDesc.options = MTL4BinaryFunctionOptionPipelineIndependent;
      id<MTL4BinaryFunction> binary = [compiler newBinaryFunctionWithDescriptor:binaryDesc
                                                           compilerTaskOptions:nil error:&error];
      require(binary != nil, @"binary body", error);
      id<MTLLibrary> wrappers = library(compiler,
         @"#include <metal_stdlib>\nusing namespace metal;\n"
          "struct V { float4 p [[position]]; float4 c; };\n"
          "vertex V vs(uint i [[vertex_id]]) {\n"
          " float2 p[3] = {float2(-1,-1), float2(3,-1), float2(-1,3)};\n"
          " return V{float4(p[i],0,1), float4(0.25,0.5,0.75,1)}; }\n"
          "fragment float4 fs(V v [[stage_in]],\n"
          " visible_function_table<float4(float4)> f [[buffer(0)]]) { return f[0](v.c); }\n");
      MTL4LibraryFunctionDescriptor *vs = function(wrappers, @"vs");
      MTL4LibraryFunctionDescriptor *fs = function(wrappers, @"fs");
      id<MTLCommandQueue> queue = [device newCommandQueue];
      require(queue != nil, @"queue", nil);
      for (unsigned variant = 0; variant < 2; ++variant) {
         MTLPixelFormat format = variant ? MTLPixelFormatBGRA8Unorm : MTLPixelFormatRGBA8Unorm;
         MTL4RenderPipelineDescriptor *desc = [MTL4RenderPipelineDescriptor new];
         desc.vertexFunctionDescriptor = vs;
         desc.fragmentFunctionDescriptor = fs;
         desc.colorAttachments[0].pixelFormat = format;
         if (variant) {
            desc.colorAttachments[0].blendingState = MTL4BlendStateEnabled;
            desc.colorAttachments[0].sourceRGBBlendFactor = MTLBlendFactorSourceAlpha;
            desc.colorAttachments[0].destinationRGBBlendFactor = MTLBlendFactorZero;
         }
         MTL4RenderPipelineDynamicLinkingDescriptor *link = [MTL4RenderPipelineDynamicLinkingDescriptor new];
         link.fragmentLinkingDescriptor.binaryLinkedFunctions = @[binary];
         id<MTLRenderPipelineState> pso = [compiler newRenderPipelineStateWithDescriptor:desc
                                       dynamicLinkingDescriptor:link compilerTaskOptions:nil error:&error];
         require(pso != nil, @"linked PSO", error);
         id<MTLFunctionHandle> handle = [pso functionHandleWithBinaryFunction:binary stage:MTLRenderStageFragment];
         require(handle != nil, @"binary body handle", nil);
         MTLVisibleFunctionTableDescriptor *tableDesc = [MTLVisibleFunctionTableDescriptor visibleFunctionTableDescriptor];
         tableDesc.functionCount = 1;
         id<MTLVisibleFunctionTable> table = [pso newVisibleFunctionTableWithDescriptor:tableDesc stage:MTLRenderStageFragment];
         require(table != nil, @"function table", nil);
         [table setFunction:handle atIndex:0];
         MTLTextureDescriptor *texDesc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:format
                                                          width:4 height:4 mipmapped:NO];
         texDesc.storageMode = MTLStorageModeShared;
         texDesc.usage = MTLTextureUsageRenderTarget;
         id<MTLTexture> texture = [device newTextureWithDescriptor:texDesc];
         require(texture != nil, @"texture", nil);
         MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
         pass.colorAttachments[0].texture = texture;
         pass.colorAttachments[0].loadAction = MTLLoadActionClear;
         pass.colorAttachments[0].storeAction = MTLStoreActionStore;
         id<MTLCommandBuffer> command = [queue commandBuffer];
         id<MTLRenderCommandEncoder> encoder = [command renderCommandEncoderWithDescriptor:pass];
         require(encoder != nil, @"encoder", nil);
         [encoder setRenderPipelineState:pso];
         [encoder setFragmentVisibleFunctionTable:table atBufferIndex:0];
         [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
         [encoder endEncoding];
         [command commit];
         [command waitUntilCompleted];
         require(command.status == MTLCommandBufferStatusCompleted, @"GPU completion", command.error);
         unsigned char pixels[64];
         [texture getBytes:pixels bytesPerRow:16 fromRegion:MTLRegionMake2D(0,0,4,4) mipmapLevel:0];
         const int normal[4] = {191,128,64,128};
         const int blended[4] = {32,64,96,128};
         const int *expected = variant ? blended : normal;
         for (unsigned i = 0; i < sizeof(pixels); ++i)
            require(abs((int)pixels[i] - expected[i % 4]) <= 1, @"pixel reference", nil);
         printf("BINARY_GPL: variant=%u format=%lu blend=%u pixels=16 pass\n",
                variant, (unsigned long)format, variant);
      }
      puts("BINARY_GPL: source_libraries=2 binary_bodies=1 linked_psos=2; no timing claim");
   }
   return 0;
}
