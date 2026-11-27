// GPU scheduling research, no Vulkan feature/limit qualification.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <vector>
struct Record { uint64_t invocation; uint32_t primitive, instance, vertexOffset,
    instanceID; int32_t baseVertex; uint32_t ordinal; };
struct Status { uint64_t invocations,records,bytes,pages; uint32_t error,start,count,pad; };
static_assert(sizeof(Record)==32 && sizeof(Status)==48);
static id<MTLComputePipelineState> pipeline(id<MTLDevice> device,id<MTLLibrary> library,NSString* name) {
    NSError* error=nil; MTLComputePipelineDescriptor* desc=[MTLComputePipelineDescriptor new];
    desc.computeFunction=[library newFunctionWithName:name];
    desc.supportIndirectCommandBuffers=[name isEqualToString:@"xfbPageEmit"] || [name isEqualToString:@"xfbPageScatter"];
    id<MTLComputePipelineState> result=[device newComputePipelineStateWithDescriptor:desc options:0 reflection:nil error:&error];
    if(!result) {fprintf(stderr,"pipeline %s: %s\n",name.UTF8String,error.description.UTF8String);exit(2);}return result;
}
static uint32_t primitives(uint32_t n,uint32_t topology) {
    switch(topology) {
    case 0:return n;case 1:return n/2;case 2:return n>1?n-1:0;
    case 3:return n/3;case 4:case 5:return n>2?n-2:0;
    case 6:return n/4;case 7:return n>3?n-3:0;case 8:return n/6;
    case 9:return n>4?(n-4)/2:0;default:return 0;
    }
}
static id<MTLRenderPipelineState> meshPipeline(id<MTLDevice> device,id<MTLLibrary> library,NSString* name) {
    NSError* error=nil; auto desc=[MTLMeshRenderPipelineDescriptor new];
    desc.meshFunction=[library newFunctionWithName:name];
    desc.fragmentFunction=[library newFunctionWithName:@"xfbPageFragment"];
    desc.colorAttachments[0].pixelFormat=MTLPixelFormatRGBA8Unorm;
    desc.maxTotalThreadsPerMeshThreadgroup=1;
    desc.supportIndirectCommandBuffers=YES;
    auto result=[device newRenderPipelineStateWithMeshDescriptor:desc options:0 reflection:nil error:&error];
    if(!result){fprintf(stderr,"mesh pipeline: %s\n",error.description.UTF8String);exit(2);}return result;
}
int main(int argc,const char** argv) { @autoreleasepool {
    if(argc!=2 && argc!=3)return 2;
    bool mesh=argc==3 && !strcmp(argv[2],"--mesh");
    if(argc==3 && !mesh)return 2;
    id<MTLDevice> device=MTLCreateSystemDefaultDevice();NSError* error=nil;
    auto options=[MTLCompileOptions new];
    options.languageVersion=MTLLanguageVersion3_1;
    if(mesh)options.preprocessorMacros=@{@"XFB_MESH_PROTOTYPE":@1};
    id<MTLLibrary> library=[device newLibraryWithSource:[NSString stringWithContentsOfFile:@(argv[1]) encoding:NSUTF8StringEncoding error:&error] options:options error:&error];
    if(!library){fprintf(stderr,"MSL: %s\n",error.description.UTF8String);return 2;}
    auto writer=pipeline(device,library,@"xfbWriteArguments");
    auto scheduler=pipeline(device,library,@"xfbSchedule");
    id<MTLComputePipelineState> emit=nil,scatter=nil;
    id<MTLRenderPipelineState> meshEmit=nil,meshScatter=nil;
    if(mesh){meshEmit=meshPipeline(device,library,@"xfbPageEmit");meshScatter=meshPipeline(device,library,@"xfbPageScatter");}
    else {emit=pipeline(device,library,@"xfbPageEmit");scatter=pipeline(device,library,@"xfbPageScatter");}
    auto argumentEncoder=[[library newFunctionWithName:@"xfbSchedule"] newArgumentEncoderWithBufferIndex:3];
    id<MTLCommandQueue> queue=[device newCommandQueue];
    uint32_t passed=0;
    std::vector<uint8_t> fullCaptureFrames[10];
    // CPU supplies fixture parameters; only the writer creates draw arguments.
    // Read output/status after completion, never arguments or dispatch counts.
    for(uint32_t scenario=0;scenario<(mesh?13u:12u);++scenario) {
        uint32_t config[15]={1025,2,0,64,64,2,32,4352,5,3,uint32_t(-2),0,1,4096,0};
        uint32_t wantError=0;
        switch(scenario) {
        case 0:config[0]=0;break;
        case 1:config[0]=1;break;
        case 2:config[0]=64;break;
        case 3:config[0]=65;break;
        case 4:config[12]=2;break; // Many empty pages before late sparse output.
        case 5:config[12]=3;break; // Scratch cleared across empty pages.
        case 6:config[13]=1;config[14]=1;break; // Full output, input execution still runs.
        case 7:config[11]=1;break; // Indexed base vertex preserved.
        case 8:config[0]=UINT32_MAX;config[1]=UINT32_MAX;wantError=1;break;
        case 9:config[0]=1000000;config[1]=2;wantError=4;break;
        case 10:config[7]=1;wantError=3;break;
        case 11:config[3]=0;wantError=2;break;
        }
        for(uint32_t topology=0;topology<10;++topology) {
            config[2]=topology;
            // Huge products can fit for some topologies, but must still reject
            // excessive page pools. No test dispatches billions of threads.
            uint32_t expectedError=wantError;
            uint64_t total=uint64_t(primitives(config[0],topology))*config[1];
            if(scenario==8) {
                __uint128_t full=(__uint128_t)total*2*32+(__uint128_t)total*4;
                expectedError=full>UINT64_MAX?1:4;
            }
            auto make=[&](NSUInteger length){return [device newBufferWithLength:length options:MTLResourceStorageModeShared];};
            id<MTLBuffer> cfg=[device newBufferWithBytes:config length:sizeof(config) options:MTLResourceStorageModeShared];
            auto arguments=make(20),statusBuffer=make(sizeof(Status)),pages=make(64*40);
            auto lengths=make(64*4),scratch=make(64*2*sizeof(Record)),output=make((4096+2)*sizeof(Record)),counters=make(12);
            memset(output.contents,0xcd,output.length);
            uint32_t* counts=(uint32_t*)counters.contents;counts[0]=config[14];counts[1]=config[13];counts[2]=0;
            MTLIndirectCommandBufferDescriptor* desc=[MTLIndirectCommandBufferDescriptor new];
            desc.commandTypes=mesh?MTLIndirectCommandTypeDrawMeshThreadgroups:MTLIndirectCommandTypeConcurrentDispatchThreads;
            desc.inheritBuffers=NO;desc.inheritPipelineState=NO;desc.maxKernelBufferBindCount=5;
            if(mesh)desc.maxMeshBufferBindCount=5;
            auto icb=[device newIndirectCommandBufferWithDescriptor:desc maxCommandCount:128 options:0];
            auto engine=make(argumentEncoder.encodedLength);
            [argumentEncoder setArgumentBuffer:engine offset:0];
            [argumentEncoder setIndirectCommandBuffer:icb atIndex:0];
            if(mesh){[argumentEncoder setRenderPipelineState:meshEmit atIndex:1];[argumentEncoder setRenderPipelineState:meshScatter atIndex:2];}
            else {[argumentEncoder setComputePipelineState:emit atIndex:1];[argumentEncoder setComputePipelineState:scatter atIndex:2];}
            for(auto pair:std::vector<std::pair<id<MTLBuffer>,NSUInteger>>{{pages,3},{lengths,4},{scratch,5},{output,6},{counters,7}})
                [argumentEncoder setBuffer:pair.first offset:0 atIndex:pair.second];
            auto cb=[queue commandBuffer];auto compute=[cb computeCommandEncoder];
            [compute setComputePipelineState:writer];[compute setBuffer:cfg offset:0 atIndex:0];[compute setBuffer:arguments offset:0 atIndex:1];
            [compute dispatchThreads:MTLSizeMake(1,1,1) threadsPerThreadgroup:MTLSizeMake(1,1,1)];
            [compute memoryBarrierWithScope:MTLBarrierScopeBuffers];
            [compute setComputePipelineState:scheduler];[compute setBuffer:arguments offset:0 atIndex:0];[compute setBuffer:cfg offset:0 atIndex:1];
            [compute setBuffer:statusBuffer offset:0 atIndex:2];[compute setBuffer:engine offset:0 atIndex:3];
            for(auto resource:std::vector<id<MTLResource>>{pages,lengths,scratch,output,counters,icb})
                [compute useResource:resource usage:MTLResourceUsageRead|MTLResourceUsageWrite];
            [compute dispatchThreads:MTLSizeMake(1,1,1) threadsPerThreadgroup:MTLSizeMake(1,1,1)];[compute endEncoding];
            id<MTLTexture> target=nil;
            if(mesh){
                auto td=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:64 height:64 mipmapped:NO];
                td.usage=MTLTextureUsageRenderTarget;td.storageMode=MTLStorageModeShared;target=[device newTextureWithDescriptor:td];
                auto rp=[MTLRenderPassDescriptor new];rp.colorAttachments[0].texture=target;
                rp.colorAttachments[0].loadAction=MTLLoadActionClear;rp.colorAttachments[0].storeAction=MTLStoreActionStore;
                auto render=[cb renderCommandEncoderWithDescriptor:rp];
                for(auto resource:std::vector<id<MTLResource>>{pages,lengths,scratch,output,counters})
                    [render useResource:resource usage:MTLResourceUsageRead|MTLResourceUsageWrite stages:MTLRenderStageMesh];
                [render executeCommandsInBuffer:icb indirectBuffer:statusBuffer indirectBufferOffset:36];[render endEncoding];
            }else{
                compute=[cb computeCommandEncoder];
                for(auto resource:std::vector<id<MTLResource>>{pages,lengths,scratch,output,counters})
                    [compute useResource:resource usage:MTLResourceUsageRead|MTLResourceUsageWrite];
                [compute executeCommandsInBuffer:icb indirectBuffer:statusBuffer indirectBufferOffset:36];[compute endEncoding];
            }
            [cb commit];[cb waitUntilCompleted];
            if(cb.status!=MTLCommandBufferStatusCompleted){fprintf(stderr,"GPU error: %s\n",cb.error.description.UTF8String);return 1;}
            auto* status=(Status*)statusBuffer.contents;
            if(status->error!=expectedError){fprintf(stderr,"scenario %u topology %u status %u != %u\n",scenario,topology,status->error,expectedError);return 1;}
            if(expectedError) {
                if(status->count || counts[2] || counts[0]!=config[14])return 1;
                for(NSUInteger b=0;b<output.length;++b)if(((uint8_t*)output.contents)[b]!=0xcd)return 1;
            } else {
                if(status->invocations!=total || counts[2]!=total)return 1;
                std::vector<Record> want;
                for(uint64_t id=0;id<total;++id) {
                    uint32_t length=config[12]==0?2:config[12]==1?id%3:config[12]==2?id>=1024:0;
                    for(uint32_t v=0;v<length && want.size()+config[14]<config[13];++v)
                        want.push_back({id,uint32_t(id%primitives(config[0],topology)),uint32_t(id/primitives(config[0],topology)),config[8],
                            config[9]+uint32_t(id/primitives(config[0],topology)),config[11]?int32_t(config[10]):0,v});
                }
                if(counts[0]!=want.size()+config[14])return 1;
                if(!want.empty() && memcmp((Record*)output.contents+config[14],want.data(),want.size()*sizeof(Record))) {
                    fprintf(stderr,"ordered output mismatch scenario %u topology %u\n",scenario,topology);return 1;
                }
                auto* words=(uint8_t*)output.contents;
                for(NSUInteger b=0;b<config[14]*sizeof(Record);++b)if(words[b]!=0xcd)return 1;
                for(NSUInteger b=counts[0]*sizeof(Record);b<output.length;++b)if(words[b]!=0xcd)return 1;
            }
            if(mesh && (scenario==6 || scenario==12)) {
                std::vector<uint8_t> frame(64*64*4);
                [target getBytes:frame.data() bytesPerRow:64*4 fromRegion:MTLRegionMake2D(0,0,64,64) mipmapLevel:0];
                if(scenario==6)fullCaptureFrames[topology]=frame;
                else if(frame!=fullCaptureFrames[topology]){fprintf(stderr,"capture changed raster topology %u\n",topology);return 1;}
                bool visible=false;for(size_t b=0;b<frame.size();b+=4)visible|=frame[b+2]!=0;
                if(!visible)return 1;
            }
            ++passed;printf("PASS scenario=%u topology=%u error=%u\n",scenario,topology,expectedError);
        }
    }
    printf("GPU %s paging research: %u passed\n",mesh?"mesh":"compute",passed);return 0;
}}
