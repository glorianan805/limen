// Native Metal reference versus GPU domain generation. No driver support claim.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <algorithm>
#include <cmath>
#include <cstdio>
#include <vector>
struct Config { uint32_t domain,spacing,points,ccw,patches,capacity; };
struct DomainPoint { uint32_t u,v; };
static void require(bool condition,const char* message) {
 if(!condition){fprintf(stderr,"%s\n",message);exit(2);}
}
// XFB without provoking-vertex preservation permits cyclic rotation, not
// reflection. Cross-pipeline tessellation invariance is a separate exact-corner
// requirement: callers must not use this relaxed comparison for that check.
static bool sameTriangleCorners(const float* reference,const float* observed,bool exact) {
 for(int rotation=0;rotation<(exact?1:3);++rotation) {
  bool same=true;
  for(int vertex=0;vertex<3;++vertex)for(int component=0;component<2;++component)
   same=same && fabs(reference[vertex*2+component]-observed[((vertex+rotation)%3)*2+component])<.001f;
  if(same)return true;
 }
 return false;
}
static id<MTLComputePipelineState> compute(id<MTLDevice> d,id<MTLLibrary> l,NSString* n) {
 NSError* e=nil;auto p=[d newComputePipelineStateWithFunction:[l newFunctionWithName:n] error:&e];
 require(p!=nil,e.description.UTF8String);return p;
}
int main(int argc,const char** argv) { @autoreleasepool {
 if(argc!=2 && argc!=3)return 2;
 bool geometryOnly=argc==3 && !strcmp(argv[2],"--geometry-only");
 if(argc==3 && !geometryOnly)return 2;
 // All six permutations distinguish cyclic winding, provoking-vertex
 // preservation and different coordinates. These are oracle controls, not
 // driver capture tests (Vulkan vertexpostproc / CTS comparePrimitives).
 uint32_t contractControls=0;
 float reference[6]={0,0,1,0,0,1};
 int permutation[3]={0,1,2};
 do {
  float observed[6];
  for(int v=0;v<3;++v)for(int k=0;k<2;++k)observed[v*2+k]=reference[permutation[v]*2+k];
  bool cyclic=(permutation[1]==(permutation[0]+1)%3 && permutation[2]==(permutation[0]+2)%3);
  require(sameTriangleCorners(reference,observed,false)==cyclic,"XFB winding comparison accepted reflection or rejected rotation");++contractControls;
  require(sameTriangleCorners(reference,observed,true)==(permutation[0]==0 && permutation[1]==1),"exact/provoking comparison allowed rotation");++contractControls;
  observed[0]+=0.1f;
  require(!sameTriangleCorners(reference,observed,false),"XFB winding comparison ignored coordinate change");++contractControls;
 } while(std::next_permutation(permutation,permutation+3));
 auto device=MTLCreateSystemDefaultDevice();NSError* error=nil;
 auto library=[device newLibraryWithURL:[NSURL fileURLWithPath:@(argv[1])] error:&error];require(library!=nil,error.description.UTF8String);
 auto queue=[device newCommandQueue];
 auto count=compute(device,library,@"domainCount"), prefix=compute(device,library,@"domainPrefix"), emit=compute(device,library,@"domainEmit");
 std::vector<id<MTLBuffer>> buffers;
 size_t sizes[]={6*4,4,32768*4,8192*sizeof(DomainPoint),4,4,sizeof(Config),8*4};
 for(auto size:sizes)buffers.push_back([device newBufferWithLength:size options:MTLResourceStorageModeShared]);
 auto factors=[device newBufferWithLength:6*sizeof(_Float16) options:MTLResourceStorageModeShared];
 auto records=[device newBufferWithLength:8192*4*sizeof(float) options:MTLResourceStorageModeShared];
 auto counter=[device newBufferWithLength:4 options:MTLResourceStorageModeShared];
 auto td=[MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA32Float width:128 height:128 mipmapped:NO];
 td.storageMode=MTLStorageModeShared;td.usage=MTLTextureUsageRenderTarget;
 auto nativeTexture=[device newTextureWithDescriptor:td], meshTexture=[device newTextureWithDescriptor:td];
 auto nativeC=[device newTextureWithDescriptor:td],meshC=[device newTextureWithDescriptor:td];
 auto plainTexture=[device newTextureWithDescriptor:td],plainC=[device newTextureWithDescriptor:td];
 auto md=[MTLMeshRenderPipelineDescriptor new];md.meshFunction=[library newFunctionWithName:@"domainMesh"];
 md.fragmentFunction=[library newFunctionWithName:@"domainFragment"];md.colorAttachments[0].pixelFormat=MTLPixelFormatRGBA32Float;
 md.colorAttachments[1].pixelFormat=MTLPixelFormatRGBA32Float;md.maxTotalThreadsPerMeshThreadgroup=1;
 auto mesh=[device newRenderPipelineStateWithMeshDescriptor:md options:0 reflection:nil error:&error];require(mesh!=nil,error.description.UTF8String);
 uint32_t passed=0,failed=0,geometryPassed=0;
 for(uint32_t domain=0;domain<2;++domain)for(uint32_t spacing=0;spacing<3;++spacing)
 for(uint32_t ccw=0;ccw<2;++ccw)for(float level:{0.f,1.f,1.25f,2.f,3.5f,8.f}) {
  for(auto b:buffers)memset(b.contents,0,b.length);
  memset(counter.contents,0,4);memset(records.contents,0,records.length);
  Config c={domain,spacing,0,ccw,1,32768};memcpy(buffers[6].contents,&c,sizeof(c));
  for(int i=0;i<6;++i)reinterpret_cast<float*>(buffers[0].contents)[i]=level;
  auto half=reinterpret_cast<_Float16*>(factors.contents);
  for(int i=0;i<6;++i)half[i]=level;
  if(domain==0)half[3]=level; // triangle has three outer factors, then its inner.
  auto rd=[MTLRenderPipelineDescriptor new];rd.vertexFunction=[library newFunctionWithName:domain?@"nativeQuad":@"nativeTriangle"];
  rd.fragmentFunction=[library newFunctionWithName:@"nativeFragment"];rd.colorAttachments[0].pixelFormat=MTLPixelFormatRGBA32Float;
  rd.colorAttachments[1].pixelFormat=MTLPixelFormatRGBA32Float;
  rd.tessellationFactorFormat=MTLTessellationFactorFormatHalf;rd.tessellationFactorStepFunction=MTLTessellationFactorStepFunctionConstant;
  rd.maxTessellationFactor=64;rd.tessellationOutputWindingOrder=ccw?MTLWindingCounterClockwise:MTLWindingClockwise;
  rd.tessellationPartitionMode=spacing==0?MTLTessellationPartitionModeFractionalOdd:spacing==1?MTLTessellationPartitionModeFractionalEven:MTLTessellationPartitionModeInteger;
  auto native=[device newRenderPipelineStateWithDescriptor:rd error:&error];require(native!=nil,error.description.UTF8String);
  rd.vertexFunction=[library newFunctionWithName:domain?@"nativeQuadPlain":@"nativeTrianglePlain"];
  auto plain=[device newRenderPipelineStateWithDescriptor:rd error:&error];require(plain!=nil,error.description.UTF8String);
  auto cmd=[queue commandBuffer];
  for(auto pipeline:{count,prefix,emit}) {
   auto ce=[cmd computeCommandEncoder];[ce setComputePipelineState:pipeline];
   for(unsigned i=0;i<buffers.size();++i)[ce setBuffer:buffers[i] offset:0 atIndex:i];
   [ce dispatchThreads:MTLSizeMake(1,1,1) threadsPerThreadgroup:MTLSizeMake(1,1,1)];[ce endEncoding];
  }
  for(uint32_t variant=0;variant<3;++variant) {
   auto pass=[MTLRenderPassDescriptor renderPassDescriptor];pass.colorAttachments[0].texture=variant==2?plainTexture:variant?meshTexture:nativeTexture;
   pass.colorAttachments[0].loadAction=MTLLoadActionClear;pass.colorAttachments[0].storeAction=MTLStoreActionStore;
   pass.colorAttachments[1].texture=variant==2?plainC:variant?meshC:nativeC;pass.colorAttachments[1].loadAction=MTLLoadActionClear;pass.colorAttachments[1].storeAction=MTLStoreActionStore;
   auto re=[cmd renderCommandEncoderWithDescriptor:pass];[re setCullMode:MTLCullModeNone];
   if(variant!=1) {
    [re setRenderPipelineState:variant==2?plain:native];[re setVertexBuffer:counter offset:0 atIndex:0];[re setVertexBuffer:records offset:0 atIndex:1];
    [re setTessellationFactorBuffer:factors offset:0 instanceStride:0];
    [re drawPatches:domain?4:3 patchStart:0 patchCount:1 patchIndexBuffer:nil patchIndexBufferOffset:0 instanceCount:1 baseInstance:0];
   } else {
    [re setRenderPipelineState:mesh];for(unsigned i=0;i<buffers.size();++i)[re setMeshBuffer:buffers[i] offset:0 atIndex:i];
    [re drawMeshThreadgroupsWithIndirectBuffer:buffers[7] indirectBufferOffset:16 threadsPerObjectThreadgroup:MTLSizeMake(1,1,1) threadsPerMeshThreadgroup:MTLSizeMake(1,1,1)];
   }
   [re endEncoding];
  }
  [cmd commit];[cmd waitUntilCompleted];require(cmd.status==MTLCommandBufferStatusCompleted,cmd.error.description.UTF8String);
  uint32_t actual=*reinterpret_cast<uint32_t*>(counter.contents),expected=*reinterpret_cast<uint32_t*>(buffers[5].contents);
  // Writable native TES diagnostics disable vertex reuse: it may execute once
  // per primitive corner. Compare unique coordinates, not invocation counts.
  bool coordsOK=actual<=8192 && expected<=8192;auto points=reinterpret_cast<DomainPoint*>(buffers[3].contents);auto verts=reinterpret_cast<float*>(records.contents);
  if(actual>8192 || expected>8192)coordsOK=false;
  // Native vertex execution order is not primitive order. Compare coordinate sets,
  // then independently compare every primitive-ID raster pixel below.
  std::vector<bool> seen(expected,false);
  if(coordsOK)for(uint32_t i=0;i<actual;++i) {
   bool found=false;for(uint32_t j=0;j<expected;++j)if(
    fabs(verts[i*4]-points[j].u/65536.f)<.0001f && fabs(verts[i*4+1]-points[j].v/65536.f)<.0001f) {seen[j]=true;found=true;break;}
   if(!found)coordsOK=false;
  }
  coordsOK=coordsOK && std::all_of(seen.begin(),seen.end(),[](bool x){return x;});
  std::vector<float> n(128*128*4),m(n.size()),nc(n.size()),mc(n.size());
  [nativeTexture getBytes:n.data() bytesPerRow:128*16 fromRegion:MTLRegionMake2D(0,0,128,128) mipmapLevel:0];
  [meshTexture getBytes:m.data() bytesPerRow:128*16 fromRegion:MTLRegionMake2D(0,0,128,128) mipmapLevel:0];
  [nativeC getBytes:nc.data() bytesPerRow:128*16 fromRegion:MTLRegionMake2D(0,0,128,128) mipmapLevel:0];
  [meshC getBytes:mc.data() bytesPerRow:128*16 fromRegion:MTLRegionMake2D(0,0,128,128) mipmapLevel:0];
  std::vector<float> plainAB(n.size()),plainThird(n.size());
  [plainTexture getBytes:plainAB.data() bytesPerRow:128*16 fromRegion:MTLRegionMake2D(0,0,128,128) mipmapLevel:0];
  [plainC getBytes:plainThird.data() bytesPerRow:128*16 fromRegion:MTLRegionMake2D(0,0,128,128) mipmapLevel:0];
  bool diagnosticInvariant=n==plainAB && nc==plainThird;
  uint32_t coverage=0,order=0,connectivity=0,winding=0;
  for(size_t i=0;i<n.size();i+=4) {
   coverage+=(bool(nc[i+3])!=bool(mc[i+3]));if(!nc[i+3] || !mc[i+3])continue;
   float nativeCorners[6]={n[i],n[i+1],n[i+2],n[i+3],nc[i],nc[i+1]};
   float meshCorners[6]={m[i],m[i+1],m[i+2],m[i+3],mc[i],mc[i+1]};
   order+=!sameTriangleCorners(nativeCorners,meshCorners,true);
   bool sameSet=true;for(int k=0;k<3;++k) {bool found=false;for(int j=0;j<3;++j)
     found=found || (fabs(nativeCorners[k*2]-meshCorners[j*2])<.001f && fabs(nativeCorners[k*2+1]-meshCorners[j*2+1])<.001f);
    sameSet=sameSet && found;}
   connectivity+=!sameSet;
   winding+=!sameTriangleCorners(nativeCorners,meshCorners,false);
  }
  bool geometryOK=coordsOK && !coverage && !connectivity && !winding && diagnosticInvariant;
  geometryPassed+=geometryOK;
  bool ok=geometryOK && !order;
  printf("domain=%u spacing=%u ccw=%u level=%.2f nativeInvocations=%u gpuPoints=%u coord=%d coverageDiff=%u cornerOrderDiff=%u connectivityDiff=%u windingDiff=%u diagnosticInvariant=%d %s\n",domain,spacing,ccw,level,actual,expected,coordsOK,coverage,order,connectivity,winding,diagnosticInvariant,ok?"PASS":"FAIL");
  ok?++passed:++failed;
 }
 uint32_t controls=0;
 for(uint32_t domain=0;domain<3;++domain)for(uint32_t spacing=0;spacing<3;++spacing)
 for(uint32_t pointsMode=0;pointsMode<2;++pointsMode)for(float level:{0.f,1.25f,8.f}) {
  for(auto b:buffers)memset(b.contents,0,b.length);
  Config c={domain,spacing,pointsMode,0,1,32768};memcpy(buffers[6].contents,&c,sizeof(c));
  for(int i=0;i<6;++i)reinterpret_cast<float*>(buffers[0].contents)[i]=level;
  auto cmd=[queue commandBuffer];
  for(auto pipeline:{count,prefix,emit}) {
   auto ce=[cmd computeCommandEncoder];[ce setComputePipelineState:pipeline];
   for(unsigned i=0;i<buffers.size();++i)[ce setBuffer:buffers[i] offset:0 atIndex:i];
   [ce dispatchThreads:MTLSizeMake(1,1,1) threadsPerThreadgroup:MTLSizeMake(1,1,1)];[ce endEncoding];
  }
  [cmd commit];[cmd waitUntilCompleted];require(cmd.status==MTLCommandBufferStatusCompleted,"domain control command failed");
  auto status=reinterpret_cast<uint32_t*>(buffers[7].contents);auto indices=reinterpret_cast<uint32_t*>(buffers[2].contents);
  uint32_t pc=*reinterpret_cast<uint32_t*>(buffers[5].contents);bool ok=!status[0];
  if(!level)ok=ok && !status[1] && !pc;
  else {
   ok=ok && pc && status[1];
   for(uint32_t i=0;i<status[1];++i)ok=ok && indices[i]<pc;
   if(pointsMode) {ok=ok && status[1]==pc;for(uint32_t i=0;i<pc;++i)ok=ok && indices[i]==i;}
   if(domain==2) {
    uint32_t lines=uint32_t(ceil(level)),segments=uint32_t(ceil(level));
    if(spacing==0)segments|=1;else if(spacing==1)segments=(segments+1)&~1u;
    ok=ok && pc==lines*(segments+1) && status[1]==lines*(pointsMode?segments+1:segments*2);
   }
  }
  require(ok,"GPU domain count/index control failed");++controls;
 }
 // A rejected prefix must publish no dispatch or domain data. No partial output.
 for(auto b:buffers)memset(b.contents,0,b.length);
 Config small={1,2,0,0,1,1};memcpy(buffers[6].contents,&small,sizeof(small));
 for(int i=0;i<6;++i)reinterpret_cast<float*>(buffers[0].contents)[i]=8;
 auto exhausted=[queue commandBuffer];for(auto pipeline:{count,prefix,emit}) {
  auto ce=[exhausted computeCommandEncoder];[ce setComputePipelineState:pipeline];
  for(unsigned i=0;i<buffers.size();++i)[ce setBuffer:buffers[i] offset:0 atIndex:i];
  [ce dispatchThreads:MTLSizeMake(1,1,1) threadsPerThreadgroup:MTLSizeMake(1,1,1)];[ce endEncoding];
 }
 [exhausted commit];[exhausted waitUntilCompleted];require(exhausted.status==MTLCommandBufferStatusCompleted,"exhaustion command failed");
 auto status=reinterpret_cast<uint32_t*>(buffers[7].contents);
 require(status[0]==1 && status[4]==0 && *reinterpret_cast<uint32_t*>(buffers[5].contents)==0,"scratch exhaustion did not stop generation");
 for(unsigned bufferIndex:{2u,3u}) {auto words=reinterpret_cast<uint32_t*>(buffers[bufferIndex].contents);
  for(size_t i=0;i<buffers[bufferIndex].length/4;++i)require(words[i]==0,"exhaustion wrote partial domain data");}
 printf("RESULT cornerOrderPass=%u cornerOrderFail=%u geometryPass=%u total=%u GPUControls=%u windingContractControls=%u exhaustion=PASS\n",passed,failed,geometryPassed,passed+failed,controls,contractControls);
 return geometryOnly ? geometryPassed!=passed+failed : failed!=0;
} }
