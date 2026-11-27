// Offscreen domain-generation research; not a Vulkan capture implementation.
struct DomainConfig { uint domain, spacing, points, ccw, patches, capacity; };
static inline poly_tess_params domainParams(device float* factors, device uint* counts,
 device uint* indices, device poly_tess_point* coords, device uint* allocs,
 device uint* pointCounts, constant DomainConfig& c) {
 return {factors,counts,indices,allocs,pointCounts,coords,6,c.points,
     poly_tess_partitioning(c.spacing)};
}
static inline void domainRun(thread const poly_tess_params* p, uint patch,
 uint domain, poly_tess_mode mode) {
 if(domain==0) poly_tess_tri_process(p,patch,mode);
 else if(domain==1) poly_tess_quad_process(p,patch,mode);
 else poly_tess_isoline_process(p,patch,mode);
}
kernel void domainCount(device float* f [[buffer(0)]], device uint* counts [[buffer(1)]],
 device uint* ix [[buffer(2)]], device poly_tess_point* coords [[buffer(3)]],
 device uint* allocs [[buffer(4)]], device uint* points [[buffer(5)]],
 constant DomainConfig& c [[buffer(6)]], uint patch [[thread_position_in_grid]]) {
 if(patch>=c.patches)return;
 auto p=domainParams(f,counts,ix,coords,allocs,points,c);
 domainRun(&p,patch,c.domain,POLY_TESS_MODE_COUNT);
}
kernel void domainPrefix(device uint* counts [[buffer(1)]],
 constant DomainConfig& c [[buffer(6)]], device uint* status [[buffer(7)]]) {
 ulong total=0;
 for(uint i=0;i<c.patches;++i) {total+=counts[i];
   if(total>c.capacity || total>uint(-1)) {status[0]=1;status[4]=0;return;}
   counts[i]=uint(total);
 }
 status[0]=0;status[1]=uint(total);
 status[4]=uint(total)/(c.points?1u:c.domain==2?2u:3u);
 status[5]=status[6]=1;
}
kernel void domainEmit(device float* f [[buffer(0)]], device uint* counts [[buffer(1)]],
 device uint* ix [[buffer(2)]], device poly_tess_point* coords [[buffer(3)]],
 device uint* allocs [[buffer(4)]], device uint* points [[buffer(5)]],
 constant DomainConfig& c [[buffer(6)]], device uint* status [[buffer(7)]],
 uint patch [[thread_position_in_grid]]) {
 if(patch>=c.patches || status[0])return;
 auto p=domainParams(f,counts,ix,coords,allocs,points,c);
 domainRun(&p,patch,c.domain,POLY_TESS_MODE_WITH_COUNTS);
}
struct NativeVertex { float4 position [[position]]; float2 uv; };
static inline NativeVertex nativeRecord(float3 uv, uint patch, device atomic_uint* counter,
 device float4* records) {
 uint slot=atomic_fetch_add_explicit(counter,1u,memory_order_relaxed);
 if(slot<8192)records[slot]=float4(uv,float(patch));
 return {float4(uv.xy*2-1,0,1),uv.xy};
}
[[patch(triangle,3)]] vertex NativeVertex nativeTriangle(float3 uv [[position_in_patch]],
 uint patch [[patch_id]], device atomic_uint* counter [[buffer(0)]],
 device float4* records [[buffer(1)]]) {return nativeRecord(uv,patch,counter,records);}
[[patch(quad,4)]] vertex NativeVertex nativeQuad(float2 uv [[position_in_patch]],
 uint patch [[patch_id]], device atomic_uint* counter [[buffer(0)]],
 device float4* records [[buffer(1)]]) {return nativeRecord(float3(uv,0),patch,counter,records);}
[[patch(triangle,3)]] vertex NativeVertex nativeTrianglePlain(float3 uv [[position_in_patch]]) {
 return {float4(uv.xy*2-1,0,1),uv.xy};
}
[[patch(quad,4)]] vertex NativeVertex nativeQuadPlain(float2 uv [[position_in_patch]]) {
 return {float4(uv*2-1,0,1),uv};
}
struct CornerMap { float4 ab [[color(0)]]; float4 c [[color(1)]]; };
static inline CornerMap cornerMap(float2 uv,float3 bary) {
 float2 bx=dfdx(bary.xy), by=dfdy(bary.xy), ux=dfdx(uv),uy=dfdy(uv);
 float determinant=bx.x*by.y-bx.y*by.x;
 float2 corners[3];
 for(uint i=0;i<3;++i) {
  float2 target=float2(i==0,i==1)-bary.xy;
  float2 delta=float2(target.x*by.y-target.y*by.x,bx.x*target.y-bx.y*target.x)/determinant;
  corners[i]=uv+ux*delta.x+uy*delta.y;
 }
 return {float4(corners[0],corners[1]),float4(corners[2],1,1)};
}
fragment CornerMap nativeFragment(NativeVertex v [[stage_in]],float3 bary [[barycentric_coord]]) {
 return cornerMap(v.uv,bary);
}
struct DomainVertex { float4 position [[position]]; float2 uv; };
using DomainMesh=metal::mesh<DomainVertex,void,3,1,metal::topology::triangle>;
[[mesh]] void domainMesh(device uint* indices [[buffer(2)]],
 device poly_tess_point* coords [[buffer(3)]], device uint* allocs [[buffer(4)]],
 constant DomainConfig& c [[buffer(6)]], uint3 group [[threadgroup_position_in_grid]],
 DomainMesh output) {
 // Single-patch raster oracle. Multi-patch indices require patch lookup first.
 for(uint i=0;i<3;++i) {
   uint ordinal=!c.ccw && i ? 3-i : i;
   auto uv=coords[allocs[0]+indices[group.x*3+ordinal]];
   float2 xy=float2(uv.u,uv.v)/65536.0;
   output.set_vertex(i,{float4(xy*2-1,0,1),xy});
   output.set_index(i,i);
 }
 output.set_primitive_count(1);
}
fragment CornerMap domainFragment(DomainVertex v [[stage_in]],float3 bary [[barycentric_coord]]) {
 return cornerMap(v.uv,bary);
}
