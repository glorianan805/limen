/* Does the Apple GPU price per-draw data by how the vertex shader reaches it?
 *
 * Draws one dense grid mesh several times per frame, depth only, with the same
 * per-draw matrix math in every variant. Only the route to the scene and
 * instance data changes:
 *
 *   direct   buffers bound at their own Metal buffer slots
 *   argbuf   one argument buffer holding the buffer pointers (MoltenVK style)
 *   chase    a bound table whose entries hold a pointer to a descriptor table,
 *            whose entries hold the data pointer (converter style)
 *   checked  chase, plus a size check that selects the data or zero
 *
 * PROBE_HEAVY=N adds N pairs of matrix products that depend only on per-draw
 * data, to show whether the GPU computes them once per draw or once per vertex.
 * Every variant produces the same positions. Prints the median GPU time per
 * frame for each variant, in rotated order.
 *
 *   xcrun clang -O2 -fobjc-arc -framework Metal -framework Foundation \
 *       metal_uniform_path.m -o metal_uniform_path
 *   ./metal_uniform_path [frames] [draws] [grid] [vertex variant]
 *
 * With a vertex variant (0-3) given, the vertex shader stays fixed and the
 * fragment shader declaration varies instead: empty, an unused read-write
 * buffer in a raster order group inside an argument buffer (what the shader
 * converter emits), the same buffer bound directly, an unused read-write
 * buffer without a raster order group, eight extra float4 vertex outputs with
 * an empty fragment shader, and the same outputs declared as fragment inputs.
 *
 * With "loads" as the fourth argument, the vertex shader reads 16, 64 or 128
 * floats per vertex at an address that depends on the instance id (or, with
 * PROBE_PER_VERTEX=1, on the vertex id), either as float4 vectors or one float
 * at a time.
 */
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <simd/simd.h>

static NSString *const kSource = @R"MSL(
#include <metal_stdlib>
using namespace metal;

struct Scene { float4x4 proj; float4x4 view; float4x4 inv_view; float4 misc; };
struct Instance { float4x4 transform; float4 flags; };
struct Push { uint index; uint pad[3]; };

struct VIn { float3 pos [[attribute(0)]]; };
#ifndef NVARY
#define NVARY 0
#endif
struct VOut {
    float4 pos [[position]];
    float3 normal;
#if NVARY
    float4 extra0; float4 extra1; float4 extra2; float4 extra3;
    float4 extra4; float4 extra5; float4 extra6; float4 extra7;
#endif
};

#ifndef HEAVY
#define HEAVY 0
#endif
static VOut shade(float3 pos, float4x4 proj, float4x4 view, float4x4 inv_view, float4x4 model, float scale) {
    // Uniform-only work, as an engine vertex shader does per instance. HEAVY
    // adds that many matrix products that depend only on per-draw data and
    // leave the result unchanged (inv_view * view is the identity).
    for (int k = 0; k < HEAVY; k++)
        model = inv_view * (view * model);
    float4x4 modelview = view * model;
    float3x3 m3 = float3x3(modelview[0].xyz, modelview[1].xyz, modelview[2].xyz);
    float3 c0 = cross(m3[1], m3[2]), c1 = cross(m3[2], m3[0]), c2 = cross(m3[0], m3[1]);
    float det = dot(m3[0], c0);
    float3x3 normal_matrix = float3x3(c0 / det, c1 / det, c2 / det);
    float4x4 mvp = proj * modelview;
    VOut o;
    o.pos = mvp * float4(pos * scale, 1.0);
    o.normal = normal_matrix * float3(0.0, 0.0, 1.0);
#if NVARY
    o.extra0 = o.pos.xyzw; o.extra1 = o.pos.yzwx; o.extra2 = o.pos.zwxy; o.extra3 = o.pos.wxyz;
    o.extra4 = float4(pos, 1.0); o.extra5 = float4(pos.yzx, 2.0); o.extra6 = float4(pos.zxy, 3.0);
    o.extra7 = float4(o.normal, 4.0);
#endif
    return o;
}

#if VARIANT == 10
// Per-vertex loads that depend on the instance id, so they cannot be hoisted
// out of the vertex shader: LOADS floats, read as float4 vectors or as scalars.
vertex VOut vs(VIn in [[stage_in]], constant Scene &scene [[buffer(1)]], const device float *f [[buffer(2)]],
               const device float4 *f4 [[buffer(4)]], constant Push &pc [[buffer(3)]], uint iid [[instance_id]],
               uint vid [[vertex_id]]) {
    uint index = pc.index + iid;
#if PER_VERTEX
    uint xindex = (index + vid) & 127u;
#else
    uint xindex = index;
#endif
    float4x4 model;
    float extra = 0.0;
#if VEC
    model = float4x4(f4[index * 5u], f4[index * 5u + 1u], f4[index * 5u + 2u], f4[index * 5u + 3u]);
    for (uint i = 4u; i < uint(LOADS) / 4u; i++) {
        float4 t = f4[xindex * 5u + i];
        extra += t.x + t.y + t.z + t.w;
    }
#else
    uint base = index * 20u;
    for (uint c = 0u; c < 4u; c++)
        for (uint r = 0u; r < 4u; r++)
            model[c][r] = f[base + c * 4u + r];
    for (uint i = 16u; i < uint(LOADS); i++)
        extra += f[xindex * 20u + i];
#endif
    VOut o = shade(in.pos, scene.proj, scene.view, scene.inv_view, model, scene.misc.x);
    o.pos.x += extra * scene.misc.y;
    return o;
}
#elif VARIANT == 0
vertex VOut vs(VIn in [[stage_in]], constant Scene &scene [[buffer(1)]], const device Instance *inst [[buffer(2)]],
               constant Push &pc [[buffer(3)]]) {
    return shade(in.pos, scene.proj, scene.view, scene.inv_view, inst[pc.index].transform, scene.misc.x);
}
#elif VARIANT == 1
struct Args {
    constant Scene *scene [[id(0)]];
    const device Instance *inst [[id(1)]];
    constant Push *pc [[id(2)]];
};
vertex VOut vs(VIn in [[stage_in]], constant Args &args [[buffer(1)]]) {
    return shade(in.pos, args.scene->proj, args.scene->view, args.scene->inv_view,
                 args.inst[args.pc->index].transform, args.scene->misc.x);
}
#else
struct SceneEntry { const device Scene *data; ulong texture; ulong size; };
struct InstanceEntry { const device Instance *data; ulong texture; ulong size; };
struct PushEntry { const device Push *data; ulong texture; ulong size; };
struct Tables {
    const device SceneEntry *scene;
    const device InstanceEntry *inst;
    const device PushEntry *pc;
};
vertex VOut vs(VIn in [[stage_in]], const device Tables &top [[buffer(1)]]) {
    const device Scene *scene = top.scene[0].data;
    const device Instance *inst = top.inst[0].data;
    const device Push *pc = top.pc[0].data;
#if VARIANT == 3
    uint index = top.pc[0].size >= 16 ? pc->index : 0u;
    float4x4 zero = float4x4(0.0);
    float4x4 proj = top.scene[0].size >= 64 ? scene->proj : zero;
    float4x4 view = top.scene[0].size >= 128 ? scene->view : zero;
    float4x4 inv_view = top.scene[0].size >= 192 ? scene->inv_view : zero;
    float scale = top.scene[0].size >= 208 ? scene->misc.x : 0.0;
    float4x4 model = top.inst[0].size >= ulong(index + 1u) * 80ul ? inst[index].transform : zero;
    return shade(in.pos, proj, view, inv_view, model, scale);
#else
    return shade(in.pos, scene->proj, scene->view, scene->inv_view, inst[pc->index].transform, scene->misc.x);
#endif
}
#endif

#if FRAGMENT == 0
fragment void fs() {}
#elif FRAGMENT == 1
// An unused read-write buffer in a raster order group, reached through an
// argument buffer: what the shader converter declares on every fragment shader.
struct FragUniforms { device float *bufROG [[id(0), raster_order_group(4)]]; };
fragment void fs(constant FragUniforms &u [[buffer(5)]]) {}
#elif FRAGMENT == 2
fragment void fs(device float *bufROG [[buffer(5), raster_order_group(4)]]) {}
#elif FRAGMENT == 3
struct FragUniforms { device float *buf [[id(0)]]; };
fragment void fs(constant FragUniforms &u [[buffer(5)]]) {}
#elif FRAGMENT == 4
fragment void fs() {}
#else
fragment void fs(VOut in [[stage_in]]) {}
#endif
)MSL";

typedef struct { simd_float4x4 proj, view, inv_view; simd_float4 misc; } Scene;
typedef struct { simd_float4x4 transform; simd_float4 flags; } Instance;
typedef struct { uint32_t index, pad[3]; } Push;
typedef struct { uint64_t data, texture, size; } Entry;

static int compare(const void *a, const void *b) {
    double x = *(const double *)a, y = *(const double *)b;
    return x < y ? -1 : x > y;
}

int main(int argc, char **argv) {
    @autoreleasepool {
        int frames = argc > 1 ? atoi(argv[1]) : 200, draws = argc > 2 ? atoi(argv[2]) : 16,
            grid = argc > 3 ? atoi(argv[3]) : 1024;
        /* With a fourth argument N, hold the vertex variant at N and vary the
         * fragment shader declaration instead. */
        const int loads_mode = argc > 4 && !strcmp(argv[4], "loads");
        const int vertex_variant = loads_mode ? 10 : argc > 4 ? atoi(argv[4]) : -1;
        static const int load_counts[6] = {16, 16, 64, 64, 128, 128};
        id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
        id<MTLCommandQueue> queue = [dev newCommandQueue];
        const NSUInteger W = 1280, H = 720;
        MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatDepth32Float
                                                                                     width:W
                                                                                    height:H
                                                                                 mipmapped:NO];
        /* PROBE_LAYERED=1: render as a driver that treats every target as an
         * array does: a one-slice 2D array texture and renderTargetArrayLength 1. */
        /* PROBE_AMPLIFY=N: also set the pipeline's maximum vertex amplification
         * count to N and call setVertexAmplificationCount:1 with one view
         * mapping on every encoder (implies PROBE_LAYERED). PROBE_DEPTH_BOUNDS=1
         * sets the depth test bounds to [0, 1] on every encoder. */
        const int amplify = getenv("PROBE_AMPLIFY") ? atoi(getenv("PROBE_AMPLIFY")) : 0;
        const int depth_bounds = getenv("PROBE_DEPTH_BOUNDS") != NULL;
        const int layered = getenv("PROBE_LAYERED") != NULL || amplify;
        if (layered) {
            td.textureType = MTLTextureType2DArray;
            td.arrayLength = 1;
        }
        td.usage = MTLTextureUsageRenderTarget;
        td.storageMode = MTLStorageModePrivate;
        id<MTLTexture> depth = [dev newTextureWithDescriptor:td];

        /* Mesh. */
        /* PROBE_SOUP=1: every triangle gets its own three vertices, so vertex
         * shading (not triangle binning) limits the frame. */
        const int soup = getenv("PROBE_SOUP") != NULL;
        const size_t ni = (size_t)(grid - 1) * (grid - 1) * 6, nv = soup ? ni : (size_t)grid * grid;
        id<MTLBuffer> vb = [dev newBufferWithLength:nv * 12 options:MTLResourceStorageModeShared];
        id<MTLBuffer> ib = [dev newBufferWithLength:ni * 4 options:MTLResourceStorageModeShared];
        float *v = vb.contents;
        for (int y = 0; y < grid; y++)
            for (int x = 0; x < grid; x++) {
                if (((size_t)y * grid + x) >= nv)
                    break;
                float *p = v + ((size_t)y * grid + x) * 3;
                p[0] = 2.0f * x / (grid - 1) - 1.0f;
                p[1] = 2.0f * y / (grid - 1) - 1.0f;
                p[2] = 0.05f * sinf(x * 0.05f) * cosf(y * 0.05f);
            }
        uint32_t *idx = ib.contents;
        for (int y = 0; y < grid - 1; y++)
            for (int x = 0; x < grid - 1; x++) {
                uint32_t a = y * grid + x, b = a + 1, c = a + grid, d = c + 1;
                *idx++ = a; *idx++ = b; *idx++ = c; *idx++ = b; *idx++ = d; *idx++ = c;
            }
        if (soup) {
            float *grid_v = malloc((size_t)grid * grid * 12);
            memcpy(grid_v, v, (size_t)grid * grid * 12);
            idx = ib.contents;
            for (size_t i = 0; i < ni; i++) {
                memcpy(v + i * 3, grid_v + (size_t)idx[i] * 3, 12);
                idx[i] = (uint32_t)i;
            }
            free(grid_v);
        }

        /* Scene, instances, one push record per draw. */
        id<MTLBuffer> scene_buf = [dev newBufferWithLength:sizeof(Scene) options:MTLResourceStorageModeShared];
        id<MTLBuffer> inst_buf = [dev newBufferWithLength:sizeof(Instance) * 256 options:MTLResourceStorageModeShared];
        id<MTLBuffer> push_buf = [dev newBufferWithLength:sizeof(Push) * 256 options:MTLResourceStorageModeShared];
        Scene *scene = scene_buf.contents;
        const float f = 1.0f / tanf(0.6f), zn = 0.1f, zf = 100.0f;
        scene->proj = (simd_float4x4){{{f * H / W, 0, 0, 0}, {0, f, 0, 0}, {0, 0, zf / (zn - zf), -1},
                                       {0, 0, zn * zf / (zn - zf), 0}}};
        scene->view = matrix_identity_float4x4;
        scene->view.columns[3] = (simd_float4){0, 0, -2.2f, 1};
        scene->inv_view = simd_inverse(scene->view);
        scene->misc = (simd_float4){1, 0, 0, 0};
        Instance *inst = inst_buf.contents;
        Push *push = push_buf.contents;
        for (int i = 0; i < 256; i++) {
            float a = 0.02f * i, s = 1.0f - 0.002f * i;
            inst[i].transform = (simd_float4x4){{{s * cosf(a), s * sinf(a), 0, 0}, {-s * sinf(a), s * cosf(a), 0, 0},
                                                 {0, 0, s, 0}, {0, 0, -0.01f * i, 1}}};
            push[i].index = i;
        }

        /* Argument buffers and pointer tables, one per draw so the push pointer changes. */
        id<MTLBuffer> args_buf = [dev newBufferWithLength:24 * 256 options:MTLResourceStorageModeShared];
        id<MTLBuffer> entries = [dev newBufferWithLength:sizeof(Entry) * (2 + 256) options:MTLResourceStorageModeShared];
        id<MTLBuffer> tables = [dev newBufferWithLength:24 * 256 options:MTLResourceStorageModeShared];
        /* PROBE_VISIBILITY=1: attach an occlusion-query result buffer to every
         * pass, with visibility counting left disabled. */
        id<MTLBuffer> visibility = getenv("PROBE_VISIBILITY")
                                       ? [dev newBufferWithLength:65536 options:MTLResourceStorageModeShared]
                                       : nil;
        id<MTLBuffer> frag_buf = [dev newBufferWithLength:4096 options:MTLResourceStorageModeShared];
        id<MTLBuffer> frag_target = [dev newBufferWithLength:4096 options:MTLResourceStorageModeShared];
        *(uint64_t *)frag_buf.contents = frag_target.gpuAddress;
        uint64_t *args = args_buf.contents, *top = tables.contents;
        Entry *e = entries.contents;
        e[0] = (Entry){scene_buf.gpuAddress, 0, sizeof(Scene)};
        e[1] = (Entry){inst_buf.gpuAddress, 0, sizeof(Instance) * 256};
        for (int i = 0; i < 256; i++) {
            e[2 + i] = (Entry){push_buf.gpuAddress + sizeof(Push) * i, 0, sizeof(Push)};
            args[3 * i] = scene_buf.gpuAddress;
            args[3 * i + 1] = inst_buf.gpuAddress;
            args[3 * i + 2] = push_buf.gpuAddress + sizeof(Push) * i;
            top[3 * i] = entries.gpuAddress;
            top[3 * i + 1] = entries.gpuAddress + sizeof(Entry);
            top[3 * i + 2] = entries.gpuAddress + sizeof(Entry) * (2 + i);
        }

        const char *vertex_names[4] = {"direct", "argbuf", "chase", "checked"};
        const char *fragment_names[6] = {"empty", "rog-arg", "rog-buf", "rw-arg", "8vary", "8vary-in"};
        const char *load_names[6] = {"vec-16", "scalar-16", "vec-64", "scalar-64", "vec-128", "scalar-128"};
        const char **names = vertex_variant < 0 ? vertex_names : loads_mode ? load_names : fragment_names;
        const int nvariant = vertex_variant < 0 ? 4 : 6;
        id<MTLRenderPipelineState> pipes[6];
        MTLDepthStencilDescriptor *dsd = [MTLDepthStencilDescriptor new];
        dsd.depthCompareFunction = MTLCompareFunctionLess;
        dsd.depthWriteEnabled = YES;
        id<MTLDepthStencilState> ds = [dev newDepthStencilStateWithDescriptor:dsd];
        for (int variant = 0; variant < nvariant; variant++) {
            MTLCompileOptions *opts = [MTLCompileOptions new];
            opts.preprocessorMacros = @{@"VARIANT" : @(vertex_variant < 0 ? variant : vertex_variant),
                                        @"FRAGMENT" : @(vertex_variant < 0 || loads_mode ? 0 : variant),
                                        @"NVARY" : @(vertex_variant >= 0 && !loads_mode && variant >= 4),
                                        @"VEC" : @(variant % 2 == 0),
                                        @"PER_VERTEX" : @(getenv("PROBE_PER_VERTEX") != NULL),
                                        @"HEAVY" : @(getenv("PROBE_HEAVY") ? atoi(getenv("PROBE_HEAVY")) : 0),
                                        @"LOADS" : @(load_counts[variant % 6])};
            NSError *err = nil;
            id<MTLLibrary> lib = [dev newLibraryWithSource:kSource options:opts error:&err];
            if (!lib) {
                fprintf(stderr, "%s: %s\n", names[variant], err.description.UTF8String);
                return 1;
            }
            MTLRenderPipelineDescriptor *pd = [MTLRenderPipelineDescriptor new];
            pd.vertexFunction = [lib newFunctionWithName:@"vs"];
            pd.fragmentFunction = [lib newFunctionWithName:@"fs"];
            /* PROBE_FRAGMENT_LIB=FILE[:NAME]: take the fragment function from a
             * compiled Metal library instead, for example the empty fragment
             * shader a driver's shader converter produced. PROBE_NO_FRAGMENT=1
             * builds the pipeline without a fragment function. */
            if (getenv("PROBE_NO_FRAGMENT"))
                pd.fragmentFunction = nil;
            if (getenv("PROBE_FRAGMENT_LIB")) {
                NSArray<NSString *> *parts = [@(getenv("PROBE_FRAGMENT_LIB")) componentsSeparatedByString:@":"];
                NSData *blob = [NSData dataWithContentsOfFile:parts[0]];
                dispatch_data_t dd = dispatch_data_create(blob.bytes, blob.length, nil, DISPATCH_DATA_DESTRUCTOR_DEFAULT);
                id<MTLLibrary> flib = [dev newLibraryWithData:dd error:&err];
                if (!flib) {
                    fprintf(stderr, "fragment library: %s\n", err.description.UTF8String);
                    return 1;
                }
                pd.fragmentFunction = [flib newFunctionWithName:parts.count > 1 ? parts[1] : flib.functionNames[0]];
                if (!pd.fragmentFunction)
                    return 1;
            }
            pd.depthAttachmentPixelFormat = MTLPixelFormatDepth32Float;
            if (layered)
                pd.inputPrimitiveTopology = MTLPrimitiveTopologyClassTriangle;
            if (amplify)
                pd.maxVertexAmplificationCount = amplify;
            MTLVertexDescriptor *vd = [MTLVertexDescriptor vertexDescriptor];
            vd.attributes[0].format = MTLVertexFormatFloat3;
            vd.attributes[0].bufferIndex = 0;
            vd.layouts[0].stride = 12;
            pd.vertexDescriptor = vd;
            pipes[variant] = [dev newRenderPipelineStateWithDescriptor:pd error:&err];
            if (!pipes[variant]) {
                fprintf(stderr, "%s: %s\n", names[variant], err.description.UTF8String);
                return 1;
            }
        }

        static double samples[6][4096];
        int counts[6] = {0};
        if (frames > 4096)
            frames = 4096;
        const int rounds = 4, per_round = frames / rounds;
        for (int round = 0; round < rounds; round++) {
            for (int k = 0; k < nvariant; k++) {
                const int variant = (k + round) % nvariant;
                id<MTLCommandBuffer> previous = nil;
                NSMutableArray<id<MTLCommandBuffer>> *all = [NSMutableArray array];
                for (int frame = 0; frame < per_round + 8; frame++) {
                    @autoreleasepool {
                        id<MTLCommandBuffer> cb = [queue commandBuffer];
                        MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
                        rp.depthAttachment.texture = depth;
                        rp.depthAttachment.loadAction = MTLLoadActionClear;
                        rp.depthAttachment.storeAction = MTLStoreActionStore;
                        rp.depthAttachment.clearDepth = 1.0;
                        if (visibility)
                            rp.visibilityResultBuffer = visibility;
                        if (layered)
                            rp.renderTargetArrayLength = 1;
                        id<MTLRenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];
                        [enc setRenderPipelineState:pipes[variant]];
                        [enc setDepthStencilState:ds];
                        [enc setCullMode:MTLCullModeNone];
                        if (amplify) {
                            MTLVertexAmplificationViewMapping mapping = {0, 0};
                            [enc setVertexAmplificationCount:1 viewMappings:&mapping];
                        }
                        if (depth_bounds)
                            [enc setDepthTestMinBound:0.0f maxBound:1.0f];
                        [enc setVertexBuffer:vb offset:0 atIndex:0];
                        [enc useResource:scene_buf usage:MTLResourceUsageRead stages:MTLRenderStageVertex];
                        [enc useResource:inst_buf usage:MTLResourceUsageRead stages:MTLRenderStageVertex];
                        [enc useResource:push_buf usage:MTLResourceUsageRead stages:MTLRenderStageVertex];
                        [enc useResource:entries usage:MTLResourceUsageRead stages:MTLRenderStageVertex];
                        const int variant_v = vertex_variant < 0 ? variant : vertex_variant;
                        if (loads_mode)
                            [enc setVertexBuffer:inst_buf offset:0 atIndex:4];
                        if (vertex_variant >= 0 && !loads_mode && variant >= 1 && variant <= 3)
                            [enc setFragmentBuffer:frag_buf offset:0 atIndex:5];
                        if (variant_v == 0 || variant_v == 10) {
                            [enc setVertexBuffer:scene_buf offset:0 atIndex:1];
                            [enc setVertexBuffer:inst_buf offset:0 atIndex:2];
                            [enc setVertexBuffer:push_buf offset:0 atIndex:3];
                        } else {
                            [enc setVertexBuffer:variant_v == 1 ? args_buf : tables offset:0 atIndex:1];
                        }
                        for (int d = 0; d < draws; d++) {
                            const int slot = d % 256;
                            if (variant_v == 0 || variant_v == 10)
                                [enc setVertexBufferOffset:sizeof(Push) * slot atIndex:3];
                            else
                                [enc setVertexBufferOffset:24 * slot atIndex:1];
                            [enc drawIndexedPrimitives:MTLPrimitiveTypeTriangle
                                            indexCount:ni
                                             indexType:MTLIndexTypeUInt32
                                           indexBuffer:ib
                                     indexBufferOffset:0];
                        }
                        [enc endEncoding];
                        [cb commit];
                        [all addObject:cb];
                        /* Keep two frames in flight so the GPU never idles. */
                        [previous waitUntilCompleted];
                        previous = cb;
                    }
                }
                [previous waitUntilCompleted];
                for (NSUInteger i = 8; i < all.count; i++)
                    samples[variant][counts[variant]++] = (all[i].GPUEndTime - all[i].GPUStartTime) * 1000.0;
            }
        }
        printf("grid %d, %zu triangles per draw, %d draws per frame\n", grid, ni / 3, draws);
        for (int variant = 0; variant < nvariant; variant++) {
            qsort(samples[variant], counts[variant], sizeof(double), compare);
            printf("%-8s median %.3f ms  p10 %.3f  p90 %.3f  (%d frames)\n", names[variant],
                   samples[variant][counts[variant] / 2], samples[variant][counts[variant] / 10],
                   samples[variant][counts[variant] * 9 / 10], counts[variant]);
        }
    }
    return 0;
}
