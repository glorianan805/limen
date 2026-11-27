/* SPDX-License-Identifier: MIT. Assisted-by: LLM.
 * Direct Metal 4 floor for draw_cost.c. Argument-table address updates are the
 * Metal equivalents, not Vulkan calls. Pixel readback is outside timing.
 */
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <time.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <errno.h>
static uint64_t ns(clockid_t c) { struct timespec t; if(clock_gettime(c,&t)) abort(); return (uint64_t)t.tv_sec*1000000000+t.tv_nsec; }
static unsigned number(const char *s,unsigned max) { char *e;errno=0;unsigned long n=strtoul(s,&e,10);if(errno||!*s||*e||n<1||n>max)exit(2);return (unsigned)n; }
#define REQUIRE(x) do { if(!(x)) {fprintf(stderr,"failed: %s\n",#x);exit(1);} } while(0)
int main(int argc,char **argv) { @autoreleasepool {
    if(argc!=6) {fprintf(stderr,"usage: %s variant draws frames command_buffers pipeline_period\n",argv[0]);return 2;}
    const char *names[]={"same","push","descriptor","vertex","pipeline","dynamic","indexed"};unsigned v=0;
    while(v<7&&strcmp(argv[1],names[v]))v++;if(v==7)return 2;
    unsigned draws=number(argv[2],100000),frames=number(argv[3],10000),cbs=number(argv[4],256),period=number(argv[5],100000);if(cbs>draws)return 2;
    id<MTLDevice> d=MTLCreateSystemDefaultDevice();REQUIRE(d);id<MTL4CommandQueue> q=[d newMTL4CommandQueue];REQUIRE(q);
    NSError *err=nil; id<MTL4Compiler> compiler=[d newCompilerWithDescriptor:[MTL4CompilerDescriptor new] error:&err];REQUIRE(compiler&&!err);
    MTL4LibraryDescriptor *ld=[MTL4LibraryDescriptor new];ld.source=@"#include <metal_stdlib>\nusing namespace metal;\n"
        "struct O { float4 position [[position]]; float4 color; };\n"
        "vertex O vert(device float2 *p [[buffer(0)]],constant float4 &c [[buffer(1)]],constant float &s [[buffer(2)]],uint i [[vertex_id]]) { return {float4(p[i]*s,0,1),c}; }\n"
        "fragment float4 frag(O o [[stage_in]]) {return o.color;}\n";
    id<MTLLibrary> lib=[compiler newLibraryWithDescriptor:ld error:&err];REQUIRE(lib&&!err);
    id<MTLRenderPipelineState> pipelines[2];
    for(unsigned i=0;i<2;i++) {MTL4RenderPipelineDescriptor *pd=[MTL4RenderPipelineDescriptor new];
        MTL4LibraryFunctionDescriptor *vs=[MTL4LibraryFunctionDescriptor new],*fs=[MTL4LibraryFunctionDescriptor new];
        vs.library=lib;vs.name=@"vert";fs.library=lib;fs.name=@"frag";pd.vertexFunctionDescriptor=vs;pd.fragmentFunctionDescriptor=fs;pd.colorAttachments[0].pixelFormat=MTLPixelFormatRGBA8Unorm;
        pd.colorAttachments[0].blendingState=i?MTL4BlendStateEnabled:MTL4BlendStateDisabled;
        pd.colorAttachments[0].sourceRGBBlendFactor=MTLBlendFactorOne;pd.colorAttachments[0].destinationRGBBlendFactor=MTLBlendFactorZero;
        pd.colorAttachments[0].sourceAlphaBlendFactor=MTLBlendFactorOne;pd.colorAttachments[0].destinationAlphaBlendFactor=MTLBlendFactorZero;
        pipelines[i]=[compiler newRenderPipelineStateWithDescriptor:pd compilerTaskOptions:nil error:&err];
        if(err)fprintf(stderr,"%s\n",err.localizedDescription.UTF8String);REQUIRE(pipelines[i]&&!err);[pd release];[vs release];[fs release];}
    id<MTLBuffer> b=[d newBufferWithLength:1024 options:MTLResourceStorageModeShared];REQUIRE(b);
    const float positions[]={-0.125f,-0.125f,0.125f,-0.125f,0,0.125f},color[]={0.25f,0.5f,0.75f,1};const uint32_t indices[]={0,1,2};
    memcpy(b.contents,positions,sizeof(positions));memcpy((char*)b.contents+64,positions,sizeof(positions));
    memcpy((char*)b.contents+128,color,sizeof(color));memcpy((char*)b.contents+192,color,sizeof(color));
    *(float*)((char*)b.contents+256)=1;*(float*)((char*)b.contents+320)=0.99f;memcpy((char*)b.contents+384,indices,sizeof(indices));
    MTLTextureDescriptor *td=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:64 height:64 mipmapped:NO];
    td.storageMode=MTLStorageModeShared;td.usage=MTLTextureUsageRenderTarget;id<MTLTexture> texture=[d newTextureWithDescriptor:td];REQUIRE(texture);
    MTLResidencySetDescriptor *rd=[MTLResidencySetDescriptor new];id<MTLResidencySet> rs=[d newResidencySetWithDescriptor:rd error:&err];REQUIRE(rs&&!err);
    [rs addAllocation:b];[rs addAllocation:texture];[rs commit];[q addResidencySet:rs];
    id<MTL4CommandAllocator> allocator=[d newCommandAllocator];REQUIRE(allocator);
    MTL4ArgumentTableDescriptor *ad=[MTL4ArgumentTableDescriptor new];ad.maxBufferBindCount=3;
    id<MTL4ArgumentTable> table=[d newArgumentTableWithDescriptor:ad error:&err];REQUIRE(table&&!err);
    id<MTLSharedEvent> event=[d newSharedEvent];REQUIRE(event);
    id<MTL4CommandBuffer> *commands=calloc(cbs,sizeof(*commands));uint64_t record=0,cpu=0,total=0;
    for(unsigned frame=0;frame<frames+3;frame++) { @autoreleasepool {
        [allocator reset];uint64_t start=ns(CLOCK_MONOTONIC),cpu_start=ns(CLOCK_THREAD_CPUTIME_ID);
        for(unsigned cb=0;cb<cbs;cb++) {
            id<MTL4CommandBuffer> cmd=[d newCommandBuffer];commands[cb]=cmd;[cmd beginCommandBufferWithAllocator:allocator];
            MTL4RenderPassDescriptor *rp=[MTL4RenderPassDescriptor new];rp.colorAttachments[0].texture=texture;rp.colorAttachments[0].loadAction=MTLLoadActionClear;rp.colorAttachments[0].storeAction=MTLStoreActionStore;rp.colorAttachments[0].clearColor=MTLClearColorMake(0,0,0,1);
            id<MTL4RenderCommandEncoder> enc=[cmd renderCommandEncoderWithDescriptor:rp];REQUIRE(enc);
            [table setAddress:b.gpuAddress atIndex:0];[table setAddress:b.gpuAddress+128 atIndex:1];[table setAddress:b.gpuAddress+256 atIndex:2];
            [enc setArgumentTable:table atStages:MTLRenderStageVertex];[enc setRenderPipelineState:pipelines[0]];[enc setViewport:(MTLViewport){0,0,64,64,0,1}];[enc setScissorRect:(MTLScissorRect){0,0,64,64}];
            unsigned first=(unsigned)((uint64_t)draws*cb/cbs),end=(unsigned)((uint64_t)draws*(cb+1)/cbs);
            for(unsigned i=first;i<end;i++) {
                if(v==1)[table setAddress:b.gpuAddress+((i&1)?256:320) atIndex:2];
                if(v==2)[table setAddress:b.gpuAddress+128+(i&1)*64 atIndex:1];
                if(v==3)[table setAddress:b.gpuAddress+(i&1)*64 atIndex:0];
                if(v>=1&&v<=3)[enc setArgumentTable:table atStages:MTLRenderStageVertex];
                if(v==4&&i%period==0)[enc setRenderPipelineState:pipelines[(i/period)&1]];
                if(v==5)[enc setScissorRect:(MTLScissorRect){0,0,64-(i&1),64}];
                if(v==6)[enc drawIndexedPrimitives:MTLPrimitiveTypeTriangle indexCount:3 indexType:MTLIndexTypeUInt32 indexBuffer:b.gpuAddress+384 indexBufferLength:12];
                else [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
            }
            [enc endEncoding];[cmd endCommandBuffer];[rp release];
        }
        uint64_t cpu_end=ns(CLOCK_THREAD_CPUTIME_ID),record_end=ns(CLOCK_MONOTONIC);
        MTL4CommitOptions *opts=[MTL4CommitOptions new];[opts addFeedbackHandler:^(id<MTL4CommitFeedback> f){if(f.error){fprintf(stderr,"%s\n",f.error.localizedDescription.UTF8String);abort();}}];
        [q commit:commands count:cbs options:opts];[q signalEvent:event value:frame+1];REQUIRE([event waitUntilSignaledValue:frame+1 timeoutMS:60000]);
        uint64_t end=ns(CLOCK_MONOTONIC);if(frame>=3){record+=record_end-start;cpu+=cpu_end-cpu_start;total+=end-start;}
        for(unsigned cb=0;cb<cbs;cb++)[commands[cb] release];[opts release];
    }}
    unsigned char pixel[4];[texture getBytes:pixel bytesPerRow:4 fromRegion:MTLRegionMake2D(32,32,1,1) mipmapLevel:0];unsigned char expected[]={64,128,191,255};BOOL good=YES;
    for(unsigned i=0;i<4;i++)if(abs((int)pixel[i]-expected[i])>1)good=NO;double n=(double)draws*frames;
    printf("{\"variant\":\"%s\",\"draws\":%u,\"frames\":%u,\"command_buffers\":%u,\"pipeline_period\":%u,\"record_ns_per_draw\":%.3f,\"cpu_ns_per_draw\":%.3f,\"drained_ns_per_draw\":%.3f,\"draws_per_second\":%.3f,\"pixel\":[%u,%u,%u,%u],\"output_verified\":%s}\n",names[v],draws,frames,cbs,period,record/n,cpu/n,total/n,1e9*n/total,pixel[0],pixel[1],pixel[2],pixel[3],good?"true":"false");
    free(commands);return good?0:1;
}}
