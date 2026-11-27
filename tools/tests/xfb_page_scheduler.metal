// Research engine for ordered XFB paging. Not selected by the Vulkan runtime.
// GPU arguments, full invocation ranges and scratch are independent of XFB
// output capacity. The consumer stages are replaceable by mesh/tessellation.
#include <metal_stdlib>
#include <metal_command_buffer>
using namespace metal;
struct Page { ulong first; uint length; uint primitives; uint firstVertex;
              uint firstInstance; int baseVertex; uint mode; uint capacity; };
struct Record { ulong invocation; uint primitive; uint instance; uint vertexOffset;
                uint instanceID; int baseVertex; uint ordinal; };
struct Status { ulong invocations; ulong records; ulong bytes; ulong pages;
                uint error; uint commandStart; uint commandCount; uint pad; };
struct Engine {
    command_buffer commands [[id(0)]];
#ifdef XFB_MESH_PROTOTYPE
    render_pipeline_state emit [[id(1)]];
    render_pipeline_state scatter [[id(2)]];
#else
    compute_pipeline_state emit [[id(1)]];
    compute_pipeline_state scatter [[id(2)]];
#endif
    device Page* pages [[id(3)]];
    device uint* lengths [[id(4)]];
    device Record* scratch [[id(5)]];
    device Record* output [[id(6)]];
    device uint* counters [[id(7)]]; // written, capacity, visited invocations
};
bool mulChecked(ulong a, ulong b, thread ulong& value) {
    // All multipliers come from 32-bit Vulkan draw/layout fields. Two wide
    // partial products avoid a variable 64-bit division in every check.
    if (b > UINT_MAX) return false;
    ulong low = ulong(uint(a)) * uint(b);
    ulong high = (a >> 32) * uint(b);
    ulong carry = (low >> 32) + uint(high);
    if ((high >> 32) || (carry >> 32)) return false;
    value = (carry << 32) | uint(low); return true;
}
bool addChecked(ulong a, ulong b, thread ulong& value) {
    if (a > ULONG_MAX - b) return false;
    value = a + b; return true;
}
uint primitiveCount(uint vertices, uint topology) {
    switch (topology) {
    case 0: return vertices;
    case 1: return vertices / 2;
    case 2: return vertices > 1 ? vertices - 1 : 0;
    case 3: return vertices / 3;
    case 4: case 5: return vertices > 2 ? vertices - 2 : 0;
    case 6: return vertices / 4;
    case 7: return vertices > 3 ? vertices - 3 : 0;
    case 8: return vertices / 6;
    case 9: return vertices > 4 ? (vertices - 4) / 2 : 0;
    default: return 0;
    }
}
// Fixture producer writes the indirect command on GPU. No consumer reads it
// on the CPU. Config: vertices, instances, topology, pageSize, maxPages,
// maxVertices, stride, scratchBytes, firstVertex, firstInstance, baseVertex,
// indexed, emissionMode, outputCapacity, initialCounter.
kernel void xfbWriteArguments(constant uint* config [[buffer(0)]],
                             device uint* arguments [[buffer(1)]]) {
    arguments[0]=config[0]; arguments[1]=config[1]; arguments[2]=config[8];
    arguments[3]=config[11] ? config[10] : config[9]; arguments[4]=config[9];
}
kernel void xfbSchedule(const device uint* arguments [[buffer(0)]],
                        constant uint* config [[buffer(1)]],
                        device Status& status [[buffer(2)]],
                        device Engine& engine [[buffer(3)]]) {
    status = {};
    uint primitives=primitiveCount(arguments[0],config[2]);
    ulong invocations,records,bytes,countBytes;
    // 1=arithmetic overflow, 2=invalid configuration, 3=scratch exhaustion,
    // 4=command/page pool exhaustion. Never publish a partial execute range.
    if (!config[3] || !config[5] || config[5]>2 || !config[6] || config[4]>UINT_MAX/2) {
        status.error=2; return;
    }
    if (!mulChecked(primitives,arguments[1],invocations) ||
        !mulChecked(invocations,config[5],records) ||
        !mulChecked(records,config[6],bytes) ||
        !mulChecked(invocations,sizeof(uint),countBytes) ||
        !addChecked(bytes,countBytes,bytes)) {status.error=1;return;}
    status.invocations=invocations;status.records=records;status.bytes=bytes;
    ulong pages=invocations/config[3]+(invocations%config[3]!=0);
    status.pages=pages;
    ulong pageRecords,pageBytes,pageCounts;
    if (!mulChecked(config[3],config[5],pageRecords) ||
        !mulChecked(pageRecords,sizeof(Record),pageBytes) ||
        !mulChecked(config[3],sizeof(uint),pageCounts) ||
        !addChecked(pageBytes,pageCounts,pageBytes)) {status.error=1;return;}
    if (pageBytes>config[7]) {status.error=3;return;}
    if (pages>config[4]) {status.error=4;return;}
    for (uint page=0;page<uint(pages);++page) {
        ulong first=ulong(page)*config[3];
        engine.pages[page]={first,uint(min(ulong(config[3]),invocations-first)),primitives,
            arguments[2],config[11]?arguments[4]:arguments[3],
            config[11]?int(arguments[3]):0,config[12],config[3]};
#ifdef XFB_MESH_PROTOTYPE
        render_command emit(engine.commands,page*2);
        emit.set_render_pipeline_state(engine.emit);
        emit.set_mesh_buffer(engine.pages+page,0);
        emit.set_mesh_buffer(engine.lengths,1);
        emit.set_mesh_buffer(engine.scratch,2);
        emit.set_mesh_buffer(engine.counters,3);
        emit.draw_mesh_threadgroups(uint3(engine.pages[page].length,1,1),uint3(1),uint3(1));
        emit.set_barrier();
        render_command scatter(engine.commands,page*2+1);
        scatter.set_render_pipeline_state(engine.scatter);
        scatter.set_mesh_buffer(engine.pages+page,0);
        scatter.set_mesh_buffer(engine.lengths,1);
        scatter.set_mesh_buffer(engine.scratch,2);
        scatter.set_mesh_buffer(engine.output,3);
        scatter.set_mesh_buffer(engine.counters,4);
        scatter.draw_mesh_threadgroups(uint3(1),uint3(1),uint3(1));
        scatter.set_barrier();
#else
        compute_command emit(engine.commands,page*2);
        emit.set_compute_pipeline_state(engine.emit);
        emit.set_kernel_buffer(engine.pages+page,0);
        emit.set_kernel_buffer(engine.lengths,1);
        emit.set_kernel_buffer(engine.scratch,2);
        emit.set_kernel_buffer(engine.counters,3);
        emit.concurrent_dispatch_threads(uint3(engine.pages[page].length,1,1),uint3(1));
        emit.set_barrier();
        compute_command scatter(engine.commands,page*2+1);
        scatter.set_compute_pipeline_state(engine.scatter);
        scatter.set_kernel_buffer(engine.pages+page,0);
        scatter.set_kernel_buffer(engine.lengths,1);
        scatter.set_kernel_buffer(engine.scratch,2);
        scatter.set_kernel_buffer(engine.output,3);
        scatter.set_kernel_buffer(engine.counters,4);
        scatter.concurrent_dispatch_threads(uint3(1),uint3(1));
        scatter.set_barrier();
#endif
    }
    status.commandCount=uint(pages)*2;
}
// Diagnostic emission: 0=two records, 1=variable, 2=late sparse, 3=empty.
// IDs are global; scratch addresses are page-local. No output capacity check
// belongs here: full capture never suppresses later input execution.
#ifdef XFB_MESH_PROTOTYPE
struct RasterVertex { float4 position [[position]]; float4 color; float pointSize [[point_size]]; };
using RasterMesh = metal::mesh<RasterVertex,void,2,2,metal::topology::point>;
fragment float4 xfbPageFragment(RasterVertex v [[stage_in]]) { return v.color; }
[[mesh]] void xfbPageEmit(const device Page& page [[buffer(0)]],
                       device uint* lengths [[buffer(1)]],
                       device Record* scratch [[buffer(2)]],
                       device atomic_uint* counters [[buffer(3)]],
                       uint3 group [[threadgroup_position_in_grid]], RasterMesh raster) {
    uint local=group.x;
#else
kernel void xfbPageEmit(const device Page& page [[buffer(0)]],
                       device uint* lengths [[buffer(1)]],
                       device Record* scratch [[buffer(2)]],
                       device atomic_uint* counters [[buffer(3)]],
                       uint local [[thread_position_in_grid]]) {
#endif
    ulong id=page.first+local;
    uint length=page.mode==0?2:page.mode==1?uint(id%3):page.mode==2?uint(id>=1024):0;
    lengths[local]=length; // Reset empty invocations, including reused pages.
    atomic_fetch_add_explicit(counters+2,1,memory_order_relaxed);
    for(uint v=0;v<length;++v)
        scratch[local*2+v]={id,uint(id%page.primitives),uint(id/page.primitives),
            page.firstVertex,page.firstInstance+uint(id/page.primitives),page.baseVertex,v};
#ifdef XFB_MESH_PROTOTYPE
    raster.set_primitive_count(length);
    for(uint v=0;v<length;++v) {
        RasterVertex rv;
        rv.position=float4((float(id%64)+0.5)/32-1,(float((id/64)%64)+0.5)/32-1,0,1);
        rv.color=float4(0.25,0.5,1,1);
        rv.pointSize=1;
        raster.set_vertex(v,rv);raster.set_index(v,v);
    }
#endif
}
#ifdef XFB_MESH_PROTOTYPE
[[mesh]] void xfbPageScatter(const device Page& page [[buffer(0)]],
                          const device uint* lengths [[buffer(1)]],
                          const device Record* scratch [[buffer(2)]],
                          device Record* output [[buffer(3)]],
                          device uint* counters [[buffer(4)]], RasterMesh raster) {
    raster.set_primitive_count(0);
#else
kernel void xfbPageScatter(const device Page& page [[buffer(0)]],
                          const device uint* lengths [[buffer(1)]],
                          const device Record* scratch [[buffer(2)]],
                          device Record* output [[buffer(3)]],
                          device uint* counters [[buffer(4)]]) {
#endif
    uint cursor=counters[0],capacity=counters[1];
    for(uint local=0;local<page.length;++local) {
        uint length=lengths[local];
        // Diagnostic output topology is points. Actual mesh integration must
        // assemble/clamp whole primitives here, including strip boundaries.
        for(uint v=0;v<length;++v) if(cursor<capacity)
            output[cursor++]=scratch[local*2+v];
    }
    counters[0]=cursor;
}
