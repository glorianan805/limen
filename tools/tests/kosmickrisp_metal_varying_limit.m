/* Reproduce the fragment helper-lane varying overhead without Vulkan.
 * Pipeline creation is a capability check; no timings are collected.
 */
#import <Metal/Metal.h>
#include <stdio.h>

int main(void)
{
   @autoreleasepool {
      id<MTLDevice> device = MTLCreateSystemDefaultDevice();
      NSError *error = nil;
      id<MTL4Compiler> compiler = [device newCompilerWithDescriptor:[MTL4CompilerDescriptor new] error:&error];
      if (!compiler) {
         fprintf(stderr, "compiler: %s\n", error.localizedDescription.UTF8String);
         return 1;
      }
      printf("device=%s os=%s\n", device.name.UTF8String,
             NSProcessInfo.processInfo.operatingSystemVersionString.UTF8String);
      for (unsigned helper = 0; helper < 2; ++helper) {
         for (unsigned count = 120; count <= 124; ++count) {
            NSMutableString *source = [NSMutableString stringWithString:
               @"#include <metal_stdlib>\nusing namespace metal;\nstruct V {float4 p [[position]];\n"];
            for (unsigned i = 0; i < count; i += 4) {
               unsigned n = MIN(4, count-i);
               [source appendFormat:@"uint%@ a%u [[user(a%u)]];\n", n == 1 ? @"" : [@(n) stringValue], i/4, i/4];
            }
            [source appendString:@"}; vertex V vs(uint i [[vertex_id]], device const uint *data [[buffer(0)]]) {\n"
                                  " V o; o.p=as_type<float4>(((device const uint4 *)data)[i]);\n"];
            for (unsigned i = 0; i < count; i += 4) {
               unsigned n = MIN(4, count-i);
               [source appendFormat:@"o.a%u=uint%@(\n", i/4, n == 1 ? @"" : [@(n) stringValue]];
               for (unsigned c = 0; c < n; ++c)
                  [source appendFormat:@"%@data[i+%u]", c ? @"," : @"", i+c];
               [source appendString:@");\n"];
            }
            [source appendString:@"return o;}\nfragment float4 fs(V v [[stage_in]],\n"
                                  " device atomic_uint *counter [[buffer(1)]]) {uint sum=0;\n"];
            if (helper)
               [source appendString:@"if(!simd_is_helper_thread()) {uint n=simd_sum(1u);\n"
                                     " if(simd_is_first()) atomic_fetch_add_explicit(counter,n,memory_order_relaxed);}\n"];
            for (unsigned i = 0; i < count; i += 4) {
               unsigned n = MIN(4, count-i);
               for (unsigned c = 0; c < n; ++c)
                  [source appendFormat:@"sum+=v.a%u%@;\n", i/4,
                     n == 1 ? @"" : @[@".x", @".y", @".z", @".w"][c]];
            }
            [source appendString:@"return float4(sum);}\n"];
            MTL4LibraryDescriptor *ld = [MTL4LibraryDescriptor new];
            ld.source = source;
            ld.options = [MTLCompileOptions new];
            ld.options.languageVersion = MTLLanguageVersion4_0;
            error = nil;
            id<MTLLibrary> lib = [compiler newLibraryWithDescriptor:ld error:&error];
            if (!lib) {
               fprintf(stderr, "source count=%u helper=%u: %s\n", count, helper, error.localizedDescription.UTF8String);
               return 1;
            }
            MTL4LibraryFunctionDescriptor *vs = [MTL4LibraryFunctionDescriptor new];
            MTL4LibraryFunctionDescriptor *fs = [MTL4LibraryFunctionDescriptor new];
            vs.library = fs.library = lib;
            vs.name = @"vs";
            fs.name = @"fs";
            MTL4RenderPipelineDescriptor *pd = [MTL4RenderPipelineDescriptor new];
            pd.vertexFunctionDescriptor = vs;
            pd.fragmentFunctionDescriptor = fs;
            pd.colorAttachments[0].pixelFormat = MTLPixelFormatRGBA8Unorm;
            pd.inputPrimitiveTopology = MTLPrimitiveTopologyClassTriangle;
            error = nil;
            id<MTLRenderPipelineState> pipeline = [compiler newRenderPipelineStateWithDescriptor:pd compilerTaskOptions:nil error:&error];
            printf("user_components=%u helper=%u pipeline=%s error=%s\n", count, helper,
                   pipeline ? "pass" : "fail", error ? error.localizedDescription.UTF8String : "");
            if (!pipeline && count <= 123)
               return 1;
         }
      }
   }
   return 0;
}
