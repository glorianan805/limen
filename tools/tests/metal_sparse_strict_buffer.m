// Generated-by: LLM
// Direct Metal control for Vulkan's strict sparse-buffer requirement.
// This deliberately fails if an unbacked store can affect a later load.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

static void require(BOOL ok, NSString *message)
{
    if (!ok) {
        fprintf(stderr, "HARNESS_ERROR %s\n", message.UTF8String);
        exit(2);
    }
}

static BOOL run(id<MTLDevice> device, id<MTLComputePipelineState> writer,
                id<MTLComputePipelineState> reader, unsigned mode)
{
    const NSUInteger page = 65536;
    MTLHeapDescriptor *hd = [MTLHeapDescriptor new];
    hd.type = MTLHeapTypePlacement;
    hd.storageMode = MTLStorageModePrivate;
    hd.size = 2 * page;
    hd.maxCompatiblePlacementSparsePageSize = MTLSparsePageSize64;
    id<MTLHeap> heap = [device newHeapWithDescriptor:hd];
    id<MTLBuffer> data = [device newBufferWithLength:2 * page
        options:MTLResourceStorageModePrivate placementSparsePageSize:MTLSparsePageSize64];
    id<MTLBuffer> flush = [device newBufferWithLength:page
        options:MTLResourceStorageModePrivate placementSparsePageSize:MTLSparsePageSize64];
    id<MTLBuffer> out = [device newBufferWithLength:16 options:MTLResourceStorageModeShared];
    require(heap && data && flush && out, @"sparse allocations");

    NSError *error = nil;
    MTLResidencySetDescriptor *rd = [MTLResidencySetDescriptor new];
    rd.initialCapacity = 4;
    id<MTLResidencySet> residency = [device newResidencySetWithDescriptor:rd error:&error];
    require(residency != nil, error.description ?: @"residency set");
    [residency addAllocation:heap];
    [residency addAllocation:data];
    [residency addAllocation:flush];
    [residency addAllocation:out];
    [residency commit];
    [residency requestResidency];

    MTL4CommandQueueDescriptor *qd = [MTL4CommandQueueDescriptor new];
    id<MTL4CommandQueue> mapping = [device newMTL4CommandQueueWithDescriptor:qd error:&error];
    id<MTLCommandQueue> access = [device newCommandQueue];
    id<MTLEvent> event = [device newEvent];
    require(mapping && access && event, error.description ?: @"queues/event");
    [mapping addResidencySet:residency];
    [access addResidencySet:residency];

    MTL4UpdateSparseBufferMappingOperation op = {
        .mode = MTLSparseTextureMappingModeMap,
        .bufferRange = NSMakeRange(0, 1), .heapOffset = 0,
    };
    [mapping updateBufferMappings:data heap:heap operations:&op count:1];
    if (mode == 2) {
        op.bufferRange = NSMakeRange(1, 1);
        op.heapOffset = 1;
        [mapping updateBufferMappings:data heap:heap operations:&op count:1];
    }
    if (mode != 0) {
        op.mode = MTLSparseTextureMappingModeUnmap;
        op.bufferRange = NSMakeRange(1, 1);
        op.heapOffset = 0;
        [mapping updateBufferMappings:data heap:nil operations:&op count:1];
        // Same resident-page flush used by KK's 0054 unmap workaround.
        op.mode = MTLSparseTextureMappingModeMap;
        op.bufferRange = NSMakeRange(0, 1);
        op.heapOffset = 1;
        [mapping updateBufferMappings:flush heap:heap operations:&op count:1];
    }
    [mapping signalEvent:event value:1];

    memset(out.contents, 0xcc, 16);
    id<MTLCommandBuffer> cb = [access commandBuffer];
    [cb encodeWaitForEvent:event value:1];
    id<MTLComputeCommandEncoder> enc = [cb computeCommandEncoder];
    [enc setComputePipelineState:writer];
    [enc setBuffer:data offset:0 atIndex:0];
    [enc setBuffer:out offset:0 atIndex:1];
    [enc useHeap:heap];
    [enc dispatchThreads:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(1, 1, 1)];
    [enc endEncoding];
    enc = [cb computeCommandEncoder];
    [enc setComputePipelineState:reader];
    [enc setBuffer:data offset:0 atIndex:0];
    [enc setBuffer:out offset:0 atIndex:1];
    [enc useHeap:heap];
    [enc dispatchThreads:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(1, 1, 1)];
    [enc endEncoding];
    [cb commit];
    [cb waitUntilCompleted];
    require(cb.status == MTLCommandBufferStatusCompleted, cb.error.description ?: @"GPU completion");
    const uint32_t *v = out.contents;
    const BOOL control = v[3] == 0x2468ace0;
    const BOOL strict = control && v[0] == 0 && v[1] == 0 && v[2] == 0;
    printf("mode=%u before=%#x same_kernel_after=%#x next_kernel_after=%#x "
           "mapped_control=%#x strict=%s\n", mode, v[0], v[1], v[2], v[3], strict ? "pass" : "FAIL");
    require(control, @"mapped store/load control");
    [access removeResidencySet:residency];
    [mapping removeResidencySet:residency];
    [residency endResidency];
    return strict;
}

int main(void)
{
    @autoreleasepool {
        id<MTLDevice> device = MTLCreateSystemDefaultDevice();
        require(device != nil, @"Metal device");
        NSString *source = @"#include <metal_stdlib>\nusing namespace metal;\n"
            "kernel void writer(volatile device uint *p [[buffer(0)]], device uint *o [[buffer(1)]]) {"
            " o[0]=p[16384]; p[16384]=0x13579bdf; threadgroup_barrier(mem_flags::mem_device);"
            " o[1]=p[16384]; p[0]=0x2468ace0; o[3]=p[0]; }\n"
            "kernel void reader(volatile device uint *p [[buffer(0)]], device uint *o [[buffer(1)]]) {"
            " o[2]=p[16384]; }\n";
        NSError *error = nil;
        MTLCompileOptions *options = [MTLCompileOptions new];
        options.mathMode = MTLMathModeSafe;
        id<MTLLibrary> library = [device newLibraryWithSource:source options:options error:&error];
        require(library != nil, error.description ?: @"Metal compile");
        id<MTLComputePipelineState> writer = [device newComputePipelineStateWithFunction:
            [library newFunctionWithName:@"writer"] error:&error];
        id<MTLComputePipelineState> reader = [device newComputePipelineStateWithFunction:
            [library newFunctionWithName:@"reader"] error:&error];
        require(writer && reader, error.description ?: @"compute pipelines");
        printf("device=%s modes=0:never-bound,1:explicit-unmap,2:map-then-unmap\n", device.name.UTF8String);
        BOOL passed = YES;
        for (unsigned mode = 0; mode < 3; ++mode) passed &= run(device, writer, reader, mode);
        return passed ? 0 : 1;
    }
}
