// Generated-by: LLM
// Assisted-by: LLM
// Public-API sparse texture control. Input is VKD3D-Proton's checked-in DXC
// texture_feedback_ld DXIL, with its matching HLSL retained in the manifest.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <metal_irconverter/metal_irconverter.h>
#define IR_PRIVATE_IMPLEMENTATION
#include <metal_irconverter_runtime/metal_irconverter_runtime.h>
#include <dlfcn.h>
#include <cmath>
#include <cstdio>
#include <cstdlib>

static void require(bool ok, const char *what, NSError *error = nil) {
    if (!ok) {
        fprintf(stderr, "FAIL %s: %s\n", what, error ? error.description.UTF8String : "(none)");
        exit(1);
    }
}
static void finish(id<MTLCommandBuffer> command) {
    [command commit];
    [command waitUntilCompleted];
    require(command.status == MTLCommandBufferStatusCompleted, "GPU completion", command.error);
}
static id<MTLLibrary> converted(id<MTLDevice> device, NSString *inputPath, NSString *outputPath,
                                IRGPUFamily family, const char *deployment, IRCompatibilityFlags flags) {
    Dl_info loaded = {};
    require(dladdr((void *)IRCompilerCreate, &loaded) && loaded.dli_fname, "converter dladdr");
    fprintf(stderr, "converter_loaded=%s\n", loaded.dli_fname);
    NSData *dxil = [NSData dataWithContentsOfFile:inputPath];
    require(dxil.length > 0, "public DXC bytecode");
    IRCompiler *compiler = IRCompilerCreate();
    require(compiler, "compiler");
    IRCompilerSetMinimumGPUFamily(compiler, family);
    if (strcmp(deployment, "default") != 0)
        IRCompilerSetMinimumDeploymentTarget(compiler, IROperatingSystem_macOS, deployment);
    IRCompilerSetCompatibilityFlags(compiler, flags);
    fprintf(stderr, "public_target family=%u macOS=%s compatibility_flags=%u\n", family, deployment, flags);
    IRCompilerSetEntryPointName(compiler, "public_texture_feedback");
    IRDescriptorRange1 ranges[2] = {};
    ranges[0].RangeType = IRDescriptorRangeTypeSRV;
    ranges[0].NumDescriptors = 1;
    ranges[1].RangeType = IRDescriptorRangeTypeCBV;
    ranges[1].NumDescriptors = 1;
    ranges[1].OffsetInDescriptorsFromTableStart = 1;
    IRRootParameter1 parameter = {};
    parameter.ParameterType = IRRootParameterTypeDescriptorTable;
    parameter.DescriptorTable.NumDescriptorRanges = 2;
    parameter.DescriptorTable.pDescriptorRanges = ranges;
    IRVersionedRootSignatureDescriptor descriptor = {};
    descriptor.version = IRRootSignatureVersion_1_1;
    descriptor.desc_1_1.NumParameters = 1;
    descriptor.desc_1_1.pParameters = &parameter;
    IRError *error = NULL;
    IRRootSignature *root = IRRootSignatureCreateFromDescriptor(&descriptor, &error);
    require(root && !error, "public root signature");
    IRCompilerSetGlobalRootSignature(compiler, root);
    IRObject *input = IRObjectCreateFromDXIL((const uint8_t *)dxil.bytes, dxil.length, IRBytecodeOwnershipNone);
    require(input, "DXIL input");
    IRObject *output = IRCompilerAllocCompileAndLink(compiler, NULL, input, &error);
    if (error) {
        fprintf(stderr, "converter_error=%u payload=%s\n", IRErrorGetCode(error), (const char *)IRErrorGetPayload(error));
        IRErrorDestroy(error);
    }
    require(output, "public converter output");
    require(IRObjectSerialize(outputPath.UTF8String, output, IRShaderStageFragment), "serialize metallib");
    IRObjectDestroy(output);
    IRObjectDestroy(input);
    IRRootSignatureDestroy(root);
    IRCompilerDestroy(compiler);
    NSError *metalError = nil;
    id<MTLLibrary> library = [device newLibraryWithURL:[NSURL fileURLWithPath:outputPath] error:&metalError];
    require(library, "converted Metal library", metalError);
    fprintf(stderr, "converted_functions=%s\n", library.functionNames.description.UTF8String);
    return library;
}
static id<MTLRenderPipelineState> pipeline(id<MTLDevice> device, id<MTLFunction> vertex,
                                           id<MTLFunction> fragment) {
    require(vertex && fragment, "pipeline entry points");
    MTLRenderPipelineDescriptor *desc = [MTLRenderPipelineDescriptor new];
    desc.vertexFunction = vertex;
    desc.fragmentFunction = fragment;
    desc.colorAttachments[0].pixelFormat = MTLPixelFormatRGBA32Float;
    desc.colorAttachments[1].pixelFormat = MTLPixelFormatR32Uint;
    NSError *error = nil;
    id<MTLRenderPipelineState> state = [device newRenderPipelineStateWithDescriptor:desc error:&error];
    require(state, "render pipeline", error);
    return state;
}
static NSDictionary *run(id<MTLDevice> device, id<MTLCommandQueue> queue,
                         id<MTLRenderPipelineState> state, id<MTLTexture> input,
                         NSUInteger split, bool msc, const char *caseName) {
    NSUInteger width = input.width;
    id<MTLTexture> targets[2];
    for (NSUInteger index = 0; index < 2; index++) {
        MTLTextureDescriptor *desc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:
            (index ? MTLPixelFormatR32Uint : MTLPixelFormatRGBA32Float) width:width height:1 mipmapped:NO];
        desc.storageMode = MTLStorageModePrivate;
        desc.usage = MTLTextureUsageRenderTarget;
        targets[index] = [device newTextureWithDescriptor:desc];
        require(targets[index], "output texture");
    }
    id<MTLBuffer> values = [device newBufferWithLength:width * 16 options:MTLResourceStorageModeShared];
    id<MTLBuffer> status = [device newBufferWithLength:width * 4 options:MTLResourceStorageModeShared];
    id<MTLBuffer> lod = [device newBufferWithLength:256 options:MTLResourceStorageModeShared];
    memset(lod.contents, 0, lod.length);
    id<MTLBuffer> table = [device newBufferWithLength:2 * sizeof(IRDescriptorTableEntry)
                                             options:MTLResourceStorageModeShared];
    IRDescriptorTableEntry *entries = (IRDescriptorTableEntry *)table.contents;
    IRDescriptorTableSetTexture(&entries[0], input, 0.0f, 0);
    IRDescriptorTableSetBuffer(&entries[1], lod.gpuAddress, 256);
    uint64_t rootAddress = table.gpuAddress;
    id<MTLCommandBuffer> command = [queue commandBuffer];
    MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
    for (NSUInteger index = 0; index < 2; index++) {
        pass.colorAttachments[index].texture = targets[index];
        pass.colorAttachments[index].loadAction = MTLLoadActionClear;
        pass.colorAttachments[index].storeAction = MTLStoreActionStore;
        pass.colorAttachments[index].clearColor = MTLClearColorMake(9, 9, 9, 9);
    }
    id<MTLRenderCommandEncoder> encoder = [command renderCommandEncoderWithDescriptor:pass];
    [encoder setRenderPipelineState:state];
    [encoder setCullMode:MTLCullModeNone];
    if (msc) {
        [encoder setFragmentBytes:&rootAddress length:sizeof(rootAddress) atIndex:kIRArgumentBufferBindPoint];
        [encoder useResource:table usage:MTLResourceUsageRead stages:MTLRenderStageFragment];
        [encoder useResource:lod usage:MTLResourceUsageRead stages:MTLRenderStageFragment];
        [encoder useResource:input usage:MTLResourceUsageRead stages:MTLRenderStageFragment];
    } else {
        [encoder setFragmentTexture:input atIndex:0];
    }
    [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    [encoder endEncoding];
    id<MTLBlitCommandEncoder> blit = [command blitCommandEncoder];
    [blit copyFromTexture:targets[0] sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0, 0, 0)
               sourceSize:MTLSizeMake(width, 1, 1) toBuffer:values destinationOffset:0
               destinationBytesPerRow:width * 16 destinationBytesPerImage:width * 16];
    [blit copyFromTexture:targets[1] sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0, 0, 0)
               sourceSize:MTLSizeMake(width, 1, 1) toBuffer:status destinationOffset:0
               destinationBytesPerRow:width * 4 destinationBytesPerImage:width * 4];
    [blit endEncoding];
    finish(command);
    const float *color = (const float *)values.contents;
    const uint32_t *resident = (const uint32_t *)status.contents;
    NSMutableArray *readValues = [NSMutableArray array];
    NSMutableArray *readStatus = [NSMutableArray array];
    NSUInteger valueMismatches = 0, residencyMismatches = 0;
    bool dense = strcmp(caseName, "dense") == 0;
    for (NSUInteger i = 0; i < width; i++) {
        [readValues addObject:@(color[4*i])];
        [readStatus addObject:@(resident[i])];
        float expectedValue = i < split ? 0.375f : (dense ? 0.625f : 0.0f);
        uint32_t expectedResident = dense || i < split ? 1 : 0;
        valueMismatches += !(std::abs(color[4*i] - expectedValue) < 1e-6f);
        residencyMismatches += resident[i] != expectedResident;
    }
    NSDictionary *row = @{@"mode":msc ? @"msc-public-dxc" : @"msl-reference",
        @"case":@(caseName), @"width":@(width), @"split":@(split),
        @"first_value":@(color[0]), @"second_value":@(color[4*split]),
        @"first_resident":@(resident[0]), @"second_resident":@(resident[split]),
        @"values":readValues, @"resident":readStatus,
        @"value_mismatches":@(valueMismatches), @"residency_mismatches":@(residencyMismatches)};
    return row;
}
int main(int argc, const char **argv) {
    if (argc != 3 && argc != 6) return 1;
    const char *familyName = argc == 6 ? argv[3] : "Metal3";
    const char *deployment = argc == 6 ? argv[4] : "default";
    const char *flagName = argc == 6 ? argv[5] : "driver";
    require(strcmp(familyName, "Metal3") == 0 || strcmp(familyName, "Apple10") == 0, "declared GPU family");
    require(strcmp(deployment, "default") == 0 || strcmp(deployment, "26.0.0") == 0 ||
            strcmp(deployment, "27.0.0") == 0, "declared deployment control");
    require(strcmp(flagName, "driver") == 0 || strcmp(flagName, "none") == 0, "compatibility control");
    IRGPUFamily family = strcmp(familyName, "Apple10") == 0 ? IRGPUFamilyApple10 : IRGPUFamilyMetal3;
    IRCompatibilityFlags flags = strcmp(flagName, "none") == 0 ? IRCompatibilityFlagNone :
        (IRCompatibilityFlags)(IRCompatibilityFlagBoundsCheck | IRCompatibilityFlagTextureMinLODClamp |
            IRCompatibilityFlagSamplerLODBias | IRCompatibilityFlagDisableNanInfOptimization);
    @autoreleasepool {
        id<MTLDevice> device = MTLCreateSystemDefaultDevice();
        require(device && [device supportsFamily:MTLGPUFamilyApple6], "sparse-capable Apple GPU");
        if (family == IRGPUFamilyApple10)
            require([device supportsFamily:MTLGPUFamilyApple10], "Apple10 GPU control");
        id<MTLCommandQueue> queue = [device newCommandQueue];
        NSString *outputDir = @(argv[2]);
        id<MTLLibrary> convertedLibrary = converted(device, @(argv[1]),
            [outputDir stringByAppendingPathComponent:@"public-texture-feedback.metallib"],
            family, deployment, flags);
        NSString *source = @"#include <metal_stdlib>\nusing namespace metal;\n"
            "struct V { float4 position [[position]]; };\n"
            "struct O { float4 value [[color(0)]]; uint resident [[color(1)]]; };\n"
            "vertex V full_triangle(uint i [[vertex_id]]) { const float2 p[3]={float2(-1,-1),float2(3,-1),float2(-1,3)}; return {float4(p[i],0,1)}; }\n"
            "fragment O sparse_reference(V in [[stage_in]], texture2d<float> image [[texture(0)]]) { auto r=image.sparse_read(uint2(in.position.xy)); return {r.value(),uint(r.resident())}; }\n";
        NSError *error = nil;
        MTLCompileOptions *options = [MTLCompileOptions new];
        options.languageVersion = MTLLanguageVersion3_1;
        id<MTLLibrary> referenceLibrary = [device newLibraryWithSource:source options:options error:&error];
        require(referenceLibrary, "MSL reference library", error);
        [source writeToFile:[outputDir stringByAppendingPathComponent:@"reference.metal"]
                atomically:YES encoding:NSUTF8StringEncoding error:nil];
        id<MTLFunction> vertex = [referenceLibrary newFunctionWithName:@"full_triangle"];
        id<MTLRenderPipelineState> states[2] = {
            pipeline(device, vertex, [referenceLibrary newFunctionWithName:@"sparse_reference"]),
            pipeline(device, vertex, [convertedLibrary newFunctionWithName:@"public_texture_feedback"])
        };
        MTLSize tile = [device sparseTileSizeWithTextureType:MTLTextureType2D
                                               pixelFormat:MTLPixelFormatRGBA32Float sampleCount:1];
        require(tile.width && tile.height, "sparse tile geometry");
        NSUInteger width = 2 * tile.width, height = tile.height;
        MTLTextureDescriptor *desc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:
            MTLPixelFormatRGBA32Float width:width height:height mipmapped:NO];
        desc.storageMode = MTLStorageModePrivate;
        desc.usage = MTLTextureUsageShaderRead;
        id<MTLTexture> dense = [device newTextureWithDescriptor:desc];
        MTLHeapDescriptor *heapDesc = [MTLHeapDescriptor new];
        heapDesc.type = MTLHeapTypeSparse;
        heapDesc.storageMode = MTLStorageModePrivate;
        heapDesc.hazardTrackingMode = MTLHazardTrackingModeTracked;
        heapDesc.size = device.sparseTileSizeInBytes * 4;
        id<MTLHeap> heap = [device newHeapWithDescriptor:heapDesc];
        require(dense && heap, "dense texture and sparse heap");
        id<MTLTexture> sparse = [heap newTextureWithDescriptor:desc];
        require(sparse, "sparse texture");
        id<MTLCommandBuffer> map = [queue commandBuffer];
        id<MTLResourceStateCommandEncoder> mapping = [map resourceStateCommandEncoder];
        [mapping updateTextureMapping:sparse mode:MTLSparseTextureMappingModeMap
                               region:MTLRegionMake2D(0, 0, 1, 1) mipLevel:0 slice:0];
        [mapping endEncoding];
        finish(map);
        id<MTLBuffer> upload = [device newBufferWithLength:width * height * 16 options:MTLResourceStorageModeShared];
        float *data = (float *)upload.contents;
        for (NSUInteger y = 0; y < height; y++)
            for (NSUInteger x = 0; x < width; x++) {
                NSUInteger offset = (y * width + x) * 4;
                data[offset] = x < tile.width ? 0.375f : 0.625f;
                data[offset+1] = 0.25f; data[offset+2] = 0.5f; data[offset+3] = 1.0f;
            }
        id<MTLCommandBuffer> fill = [queue commandBuffer];
        id<MTLBlitCommandEncoder> blit = [fill blitCommandEncoder];
        [blit copyFromBuffer:upload sourceOffset:0 sourceBytesPerRow:width * 16
          sourceBytesPerImage:width * height * 16 sourceSize:MTLSizeMake(width, height, 1)
                   toTexture:dense destinationSlice:0 destinationLevel:0 destinationOrigin:MTLOriginMake(0, 0, 0)];
        [blit copyFromBuffer:upload sourceOffset:0 sourceBytesPerRow:width * 16
          sourceBytesPerImage:width * height * 16 sourceSize:MTLSizeMake(tile.width, height, 1)
                   toTexture:sparse destinationSlice:0 destinationLevel:0 destinationOrigin:MTLOriginMake(0, 0, 0)];
        [blit endEncoding];
        finish(fill);
        NSMutableArray *rows = [NSMutableArray array];
        for (unsigned mode = 0; mode < 2; mode++) {
            [rows addObject:run(device, queue, states[mode], dense, tile.width, mode != 0, "dense")];
            [rows addObject:run(device, queue, states[mode], sparse, tile.width, mode != 0, "mapped-and-hole")];
        }
        bool referencePassed = true, converterValuesPassed = true, converterResidencyPassed = true;
        for (NSDictionary *row in rows) {
            bool valuesPassed = [row[@"value_mismatches"] unsignedIntegerValue] == 0;
            bool residencyPassed = [row[@"residency_mismatches"] unsignedIntegerValue] == 0;
            if ([row[@"mode"] isEqual:@"msl-reference"]) referencePassed &= valuesPassed && residencyPassed;
            else { converterValuesPassed &= valuesPassed; converterResidencyPassed &= residencyPassed; }
        }
        bool passed = referencePassed && converterValuesPassed && converterResidencyPassed;
        NSDictionary *configuration = @{@"minimum_gpu_family":@(familyName),
            @"minimum_macOS":@(deployment), @"compatibility_flags_name":@(flagName),
            @"compatibility_flags_value":@(flags)};
        NSDictionary *result = @{@"device":device.name, @"tile_width":@(tile.width),
            @"converter_configuration":configuration,
            @"tile_height":@(tile.height), @"tile_bytes":@(device.sparseTileSizeInBytes), @"rows":rows,
            @"reference_control_passed":@(referencePassed),
            @"converter_values_passed":@(converterValuesPassed),
            @"converter_residency_passed":@(converterResidencyPassed), @"passed":@(passed),
            @"scope":@"Public DXC bytecode through frozen Apple MSC and direct Metal; no Vulkan or Dozen"};
        NSData *json = [NSJSONSerialization dataWithJSONObject:result options:NSJSONWritingPrettyPrinted error:&error];
        require(json, "serialize result", error);
        require([json writeToFile:[outputDir stringByAppendingPathComponent:@"gpu-results.json"] atomically:YES], "write result");
        for (NSDictionary *row in rows) {
            NSMutableDictionary *brief = [row mutableCopy];
            [brief removeObjectForKey:@"values"]; [brief removeObjectForKey:@"resident"];
            NSData *line = [NSJSONSerialization dataWithJSONObject:brief options:0 error:nil];
            puts([[NSString alloc] initWithData:line encoding:NSUTF8StringEncoding].UTF8String);
        }
        return !referencePassed ? 1 : (passed ? 0 : 2);
    }
}
