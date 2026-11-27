/* A binary body calls a small AIR interpolation helper using a function table. */
#import <Metal/Metal.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "../limen_metal4_cache.h"

static unsigned sources, binaries;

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
   desc.source = [@"#include <metal_stdlib>\nusing namespace metal;\n" stringByAppendingString:source];
   desc.options = [MTLCompileOptions new];
   desc.options.languageVersion = MTLLanguageVersion4_0;
   NSError *error = nil;
   ++sources;
   id<MTLLibrary> lib = [compiler newLibraryWithDescriptor:desc error:&error];
   limen_metal4_tag_library(lib, desc.source, desc.options);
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

int main(int argc, char **argv)
{
   bool metal4 = false, linear = false, corrupt = false;
   const char *cacheDirectory = NULL;
   for (int i = 1; i < argc; ++i) {
      if (!strcmp(argv[i], "--metal4")) metal4 = true;
      else if (!strcmp(argv[i], "--linear")) linear = true;
      else if (!strcmp(argv[i], "--corrupt-result")) corrupt = true;
      else if (!strcmp(argv[i], "--cache") && i+1<argc) cacheDirectory=argv[++i];
      else return 2;
   }
   @autoreleasepool {
      id<MTLDevice> device = MTLCreateSystemDefaultDevice();
      require(device != nil, @"device", nil);
      NSError *error = nil;
      MTL4CompilerDescriptor *compilerDesc = [MTL4CompilerDescriptor new];
      LimenMetal4Cache *cache = nil;
      if (cacheDirectory) {
         setenv("LIMEN_KK_METAL_CACHE_DIR",cacheDirectory,1);
         cache = [[LimenMetal4Cache alloc] initWithDevice:device descriptor:compilerDesc];
      }
      id<MTL4Compiler> compiler = [device newCompilerWithDescriptor:compilerDesc error:&error];
      require(compiler != nil, @"compiler", error);
      if (cache) objc_setAssociatedObject(compiler,&limen_metal4_cache_key,cache,OBJC_ASSOCIATION_RETAIN_NONATOMIC);
      printf("AIR_CALLBACK_DEVICE name=%s os=%s metal4=%u linear=%u\n",device.name.UTF8String,
             NSProcessInfo.processInfo.operatingSystemVersionString.UTF8String,metal4,linear);
      NSString *types = @"using I = interpolant<float4,interpolation::perspective>;\n"
         "using Callback = visible_function_table<float4(I,float2,uint,uint)>;\n";
      if (linear) types = [types stringByReplacingOccurrencesOfString:@"interpolation::perspective"
                                                                   withString:@"interpolation::no_perspective"];
      if (corrupt) types = [types stringByAppendingString:@"constant float corrupt=0.1f;\n"];
      else types = [types stringByAppendingString:@"constant float corrupt=0.0f;\n"];
      id<MTLLibrary> bodyLibrary = library(compiler, [types stringByAppendingString:
         @"[[visible]] float4 body(I input, Callback callbacks, uint2 p, uint flat) {\n"
          " float2 offset=(float2((p*uint2(7,13))&15u)+.3f)/16.0f;\n"
          " uint mode=(p.x+p.y)%4; uint sample=(p.x*3+p.y)%4;\n"
          " return callbacks[0](input,offset,mode,sample)+float(flat)/16.0f+corrupt; }\n"]);
      MTL4BinaryFunctionDescriptor *bd = [MTL4BinaryFunctionDescriptor new];
      bd.name = @"body";
      bd.functionDescriptor = function(bodyLibrary, @"body");
      bd.options = MTL4BinaryFunctionOptionPipelineIndependent;
      ++binaries;
      id<MTL4BinaryFunction> binary = cache ? limen_metal4_binary(compiler,bd,&error) :
         [compiler newBinaryFunctionWithDescriptor:bd compilerTaskOptions:nil error:&error];
      require(binary != nil, @"binary body with opaque interpolant and callback", error);
      id<MTLLibrary> wrappers = library(compiler, [types stringByAppendingString:
         @"[[visible]] float4 interpolate(I input,float2 offset,uint mode,uint sample) {\n"
          " if(mode==0) return input.interpolate_at_offset(offset);\n"
          " if(mode==1) return input.interpolate_at_sample(sample);\n"
          " if(mode==2) return input.interpolate_at_centroid();\n"
          " return input.interpolate_at_center(); }\n"
          "struct V { float4 p [[position]]; float4 value [[user(value)]]; uint flat [[user(flat)]]; };\n"
          "struct F { float4 p [[position]]; I value [[user(value)]]; uint flat [[user(flat),flat]]; };\n"
          "vertex V vs(uint i [[vertex_id]]) {\n"
          " float2 p[3]={float2(-1,-1),float2(3,-1),float2(-1,3)}; float w[3]={1,2,4};\n"
          " float4 c[3]={float4(.1,.9,-1,3),float4(.8,.2,2,-2),float4(.3,.6,5,1)};\n"
          " return V{float4(p[i]*w[i],0,w[i]),c[i],23u+i}; }\n"
          "struct Record { float4 actual, expected; uint flat, written; };\n"
          "fragment float4 fs(F in [[stage_in]], uint s [[sample_id]],\n"
          " visible_function_table<float4(I,Callback,uint2,uint)> bodies [[buffer(0)]],\n"
          " Callback callbacks [[buffer(1)]],device Record *records [[buffer(2)]]) {\n"
          " uint2 p=uint2(in.p.xy);\n"
          " float4 actual=bodies[0](in.value,callbacks,p,in.flat);\n"
          " float2 offset=(float2((p*uint2(7,13))&15u)+.3f)/16.0f;\n"
          " float4 expected=interpolate(in.value,offset,(p.x+p.y)%4,(p.x*3+p.y)%4)+float(in.flat)/16.0f;\n"
          " if(!simd_is_helper_thread()) records[(p.y*16+p.x)*4+s]=Record{actual,expected,in.flat,1};\n"
          " return actual; }\n"]);
      unsigned beforeSources = sources, beforeBinaries = binaries;
      MTL4RenderPipelineDescriptor *desc = [MTL4RenderPipelineDescriptor new];
      desc.vertexFunctionDescriptor = function(wrappers, @"vs");
      desc.fragmentFunctionDescriptor = function(wrappers, @"fs");
      desc.fragmentStaticLinkingDescriptor.functionDescriptors = @[function(wrappers, @"interpolate")];
      desc.colorAttachments[0].pixelFormat = MTLPixelFormatRGBA32Float;
      desc.rasterSampleCount = 4;
      MTL4RenderPipelineDynamicLinkingDescriptor *link = [MTL4RenderPipelineDynamicLinkingDescriptor new];
      link.fragmentLinkingDescriptor.binaryLinkedFunctions = @[binary];
      link.fragmentLinkingDescriptor.maxCallStackDepth = 2;
      id<MTLRenderPipelineState> pso = cache ? limen_metal4_render_linked(compiler,desc,link,&error) :
         [compiler newRenderPipelineStateWithDescriptor:desc dynamicLinkingDescriptor:link compilerTaskOptions:nil error:&error];
      require(pso != nil, @"AIR callback and binary body linked PSO", error);
      MTLVisibleFunctionTableDescriptor *td = [MTLVisibleFunctionTableDescriptor visibleFunctionTableDescriptor];
      td.functionCount = 1;
      id<MTLVisibleFunctionTable> bodies = [pso newVisibleFunctionTableWithDescriptor:td stage:MTLRenderStageFragment];
      id<MTLVisibleFunctionTable> callbacks = [pso newVisibleFunctionTableWithDescriptor:td stage:MTLRenderStageFragment];
      id<MTLFunctionHandle> bh = [pso functionHandleWithBinaryFunction:binary stage:MTLRenderStageFragment];
      id<MTLFunctionHandle> ch = [pso functionHandleWithName:@"interpolate" stage:MTLRenderStageFragment];
      require(bodies && callbacks && bh && ch, @"function tables and handles", nil);
      [bodies setFunction:bh atIndex:0];
      [callbacks setFunction:ch atIndex:0];
      struct Record { float actual[4], expected[4]; uint32_t flat, written, padding[2]; };
      id<MTLBuffer> records = [device newBufferWithLength:16*16*4*sizeof(struct Record) options:MTLResourceStorageModeShared];
      require(records != nil, @"record buffer", nil);
      memset(records.contents,0,records.length);
      MTLTextureDescriptor *textureDesc = [MTLTextureDescriptor new];
      textureDesc.textureType = MTLTextureType2DMultisample;
      textureDesc.pixelFormat = MTLPixelFormatRGBA32Float;
      textureDesc.width = textureDesc.height = 16;
      textureDesc.sampleCount = 4;
      textureDesc.storageMode = MTLStorageModePrivate;
      textureDesc.usage = MTLTextureUsageRenderTarget;
      id<MTLTexture> target = [device newTextureWithDescriptor:textureDesc];
      require(target != nil, @"target", nil);
      MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
      pass.colorAttachments[0].texture = target;
      pass.colorAttachments[0].loadAction = MTLLoadActionClear;
      pass.colorAttachments[0].storeAction = MTLStoreActionDontCare;
      if (metal4) {
         id<MTL4CommandQueue> queue = [device newMTL4CommandQueue];
         MTL4ArgumentTableDescriptor *ad = [MTL4ArgumentTableDescriptor new];
         ad.maxBufferBindCount = 3;
         id<MTL4ArgumentTable> args = [device newArgumentTableWithDescriptor:ad error:&error];
         require(queue && args, @"Metal 4 queue/arguments", error);
         [args setResource:bodies.gpuResourceID atBufferIndex:0];
         [args setResource:callbacks.gpuResourceID atBufferIndex:1];
         [args setAddress:records.gpuAddress atIndex:2];
         MTLResidencySetDescriptor *rd = [MTLResidencySetDescriptor new];
         rd.initialCapacity = 4;
         id<MTLResidencySet> residency = [device newResidencySetWithDescriptor:rd error:&error];
         require(residency != nil, @"residency", error);
         [residency addAllocations:(id<MTLAllocation>[]){bodies,callbacks,records,target} count:4];
         [residency commit];
         [queue addResidencySet:residency];
         id<MTL4CommandAllocator> allocator = [device newCommandAllocator];
         id<MTL4CommandBuffer> command = [device newCommandBuffer];
         [command beginCommandBufferWithAllocator:allocator];
         MTL4RenderPassDescriptor *pass4 = [MTL4RenderPassDescriptor new];
         pass4.colorAttachments[0].texture = target;
         pass4.colorAttachments[0].loadAction = MTLLoadActionClear;
         pass4.colorAttachments[0].storeAction = MTLStoreActionDontCare;
         id<MTL4RenderCommandEncoder> encoder = [command renderCommandEncoderWithDescriptor:pass4];
         require(encoder != nil, @"Metal 4 encoder", nil);
         [encoder setRenderPipelineState:pso];
         [encoder setArgumentTable:args atStages:MTLRenderStageFragment];
         [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
         [encoder endEncoding];
         [command endCommandBuffer];
         dispatch_semaphore_t completed = dispatch_semaphore_create(0);
         __block NSError *gpuError;
         MTL4CommitOptions *options = [MTL4CommitOptions new];
         [options addFeedbackHandler:^(id<MTL4CommitFeedback> feedback) {
            gpuError = [feedback.error retain];
            dispatch_semaphore_signal(completed);
         }];
         [queue commit:&command count:1 options:options];
         require(dispatch_semaphore_wait(completed,dispatch_time(DISPATCH_TIME_NOW,30*NSEC_PER_SEC))==0,
                 @"Metal 4 completion",nil);
         require(gpuError==nil,@"Metal 4 execution",gpuError);
         [gpuError release];
         [queue removeResidencySet:residency];
      } else {
         id<MTLCommandQueue> queue = [device newCommandQueue];
         id<MTLCommandBuffer> command = [queue commandBuffer];
         id<MTLRenderCommandEncoder> encoder = [command renderCommandEncoderWithDescriptor:pass];
         require(encoder != nil, @"encoder", nil);
         [encoder setRenderPipelineState:pso];
         [encoder setFragmentVisibleFunctionTable:bodies atBufferIndex:0];
         [encoder setFragmentVisibleFunctionTable:callbacks atBufferIndex:1];
         [encoder setFragmentBuffer:records offset:0 atIndex:2];
         [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
         [encoder endEncoding];
         [command commit];
         [command waitUntilCompleted];
         require(command.status==MTLCommandBufferStatusCompleted,@"GPU completion",command.error);
      }
      float maximum=0;
      const struct Record *r = records.contents;
      for(unsigned i=0;i<16*16*4;++i) {
         require(r[i].written==1 && r[i].flat==23,@"GPU coverage/flat",nil);
         for (unsigned c=0;c<4;++c) {
            float e=fabsf(r[i].actual[c]-r[i].expected[c]);
            if (!isfinite(r[i].actual[c]) || !isfinite(r[i].expected[c]) || e>=.0001f)
               fprintf(stderr,"GPU_REFERENCE_MISMATCH sample=%u component=%u actual=%.9g expected=%.9g error=%.9g\n",
                       i,c,r[i].actual[c],r[i].expected[c],e);
            require(isfinite(r[i].actual[c]) && isfinite(r[i].expected[c]) && e<.0001f,@"GPU reference",nil);
            maximum=fmaxf(maximum,e);
         }
      }
      require(sources==beforeSources && binaries==beforeBinaries,@"link counters",nil);
      printf("AIR_CALLBACK_OK samples=1024 components=4096 max_error=%.9g sources_before_link=%u binaries_before_link=%u link_source_requests=0 link_binary_requests=0\n",maximum,sources,binaries);
      [cache flush];
      [compiler release];
      [cache release];
   }
   return 0;
}
