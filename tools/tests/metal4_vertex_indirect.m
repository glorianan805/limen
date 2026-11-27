/* SPDX-License-Identifier: MIT. Assisted-by: LLM. */
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <stdio.h>

int main(void)
{
   @autoreleasepool {
      id<MTLDevice> d = MTLCreateSystemDefaultDevice();
      id<MTL4CommandQueue> q = [d newMTL4CommandQueue];
      NSError *err = nil;
      id<MTL4Compiler> c = [d newCompilerWithDescriptor:[MTL4CompilerDescriptor new] error:&err];
      assert(c && !err);
      NSString *src = @"#include <metal_stdlib>\nusing namespace metal;\n"
         "vertex void produce(device uint *b [[buffer(0)]], uint i [[vertex_id]]) { if(i==0) { b[0]=3; b[1]=1; b[2]=0; b[3]=0; } }\n"
         "vertex void consume(device uint *b [[buffer(0)]], uint i [[vertex_id]]) { atomic_fetch_add_explicit((device atomic_uint *)(b+4),1,memory_order_relaxed); }\n";
      MTL4LibraryDescriptor *ld = [MTL4LibraryDescriptor new]; ld.source=src;
      id<MTLLibrary> l = [c newLibraryWithDescriptor:ld error:&err];
      assert(l && !err);
      id<MTLRenderPipelineState> p[2];
      for (int i=0;i<2;i++) {
         MTL4RenderPipelineDescriptor *pd=[MTL4RenderPipelineDescriptor new];
         MTL4LibraryFunctionDescriptor *fd=[MTL4LibraryFunctionDescriptor new];
         fd.library=l; fd.name=i?@"consume":@"produce";
         pd.vertexFunctionDescriptor=fd; pd.rasterizationEnabled=NO;
         p[i]=[c newRenderPipelineStateWithDescriptor:pd compilerTaskOptions:nil error:&err];
         if(err) fprintf(stderr,"%s\n",err.localizedDescription.UTF8String);
         assert(p[i] && !err);
      }
      id<MTLBuffer> b=[d newBufferWithLength:4096 options:MTLResourceStorageModeShared];
      id<MTL4CommandAllocator> a=[d newCommandAllocator];
      MTLResidencySetDescriptor *rd=[MTLResidencySetDescriptor new];
      id<MTLResidencySet> rs=[d newResidencySetWithDescriptor:rd error:&err];
      [rs addAllocation:b];[rs commit];[q addResidencySet:rs];
      MTL4ArgumentTableDescriptor *td=[MTL4ArgumentTableDescriptor new];td.maxBufferBindCount=1;
      id<MTL4ArgumentTable> t=[d newArgumentTableWithDescriptor:td error:&err];
      [t setAddress:b.gpuAddress atIndex:0];
      id<MTLSharedEvent> e=[d newSharedEvent];
      for(unsigned n=0;n<1000;n++) {
         memset(b.contents,0,4096);
         id<MTL4CommandBuffer> cb=[d newCommandBuffer];
         [cb beginCommandBufferWithAllocator:a];
         MTL4RenderPassDescriptor *rp=[MTL4RenderPassDescriptor new];
         rp.renderTargetWidth=1;rp.renderTargetHeight=1;rp.defaultRasterSampleCount=1;
         id<MTL4RenderCommandEncoder> en=[cb renderCommandEncoderWithDescriptor:rp];
         [en setArgumentTable:t atStages:MTLRenderStageVertex];
         [en setRenderPipelineState:p[0]];
         [en drawPrimitives:MTLPrimitiveTypePoint vertexStart:0 vertexCount:1];
         [en barrierAfterEncoderStages:MTLStageVertex beforeEncoderStages:MTLStageVertex visibilityOptions:MTL4VisibilityOptionResourceAlias];
         [en setRenderPipelineState:p[1]];
         [en drawPrimitives:MTLPrimitiveTypeTriangle indirectBuffer:b.gpuAddress];
         [en endEncoding];[cb endCommandBuffer];
         MTL4CommitOptions *o=[MTL4CommitOptions new];
         [o addFeedbackHandler:^(id<MTL4CommitFeedback> f){if(f.error){fprintf(stderr,"%s\n",f.error.localizedDescription.UTF8String);abort();}}];
         [q commit:&cb count:1 options:o];[q signalEvent:e value:n+1];
         assert([e waitUntilSignaledValue:n+1 timeoutMS:30000]);
         if(((unsigned *)b.contents)[4]!=3){fprintf(stderr,"FAIL n=%u count=%u\n",n,((unsigned *)b.contents)[4]);return 1;}
         [a reset];[cb release];[rp release];[o release];
      }
      puts("VERTEX_INDIRECT_PASS:1000 submissions, 3000 invocations, one render encoder per submission");
   }
}
