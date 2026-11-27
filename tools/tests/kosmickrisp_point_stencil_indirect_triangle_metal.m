#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <simd/simd.h>

#include <math.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

enum {
   WIDTH = 8,
   HEIGHT = 8,
   PIXELS = WIDTH * HEIGHT,
};

static void
fail(NSString *message)
{
   fprintf(stderr, "FAIL: %s\n", message.UTF8String);
   exit(1);
}

static void
check_cb(id<MTLCommandBuffer> cb, const char *label)
{
   [cb waitUntilCompleted];
   if (cb.status == MTLCommandBufferStatusError) {
      fail([NSString stringWithFormat:@"%s command buffer failed: %@",
                                      label, cb.error]);
   }
}

static id<MTLLibrary>
make_library(id<MTLDevice> device)
{
   NSString *source =
      @"#include <metal_stdlib>\n"
       "using namespace metal;\n"
       "struct VSOut {\n"
       "  float4 position [[position]];\n"
       "  float point_size [[point_size]];\n"
       "};\n"
       "struct CoordOut {\n"
       "  float4 position [[position]];\n"
       "  float point_size [[point_size]];\n"
       "  float2 center_px [[user(locn0)]];\n"
       "};\n"
       "struct DrawArgs {\n"
       "  uint vertexCount;\n"
       "  uint instanceCount;\n"
       "  uint vertexStart;\n"
       "  uint baseInstance;\n"
       "};\n"
       "vertex VSOut vs_positions(uint vid [[vertex_id]],\n"
       "                          constant float2 *positions [[buffer(0)]]) {\n"
       "  VSOut o;\n"
       "  o.position = float4(positions[vid], 0.5, 1.0);\n"
       "  o.point_size = 1.0;\n"
       "  return o;\n"
       "}\n"
       "vertex CoordOut vs_coord(uint vid [[vertex_id]],\n"
       "                         constant float2 *positions [[buffer(0)]],\n"
       "                         constant float2 *center_px [[buffer(1)]]) {\n"
       "  CoordOut o;\n"
       "  o.position = float4(positions[vid], 0.5, 1.0);\n"
       "  o.point_size = 1.0;\n"
       "  o.center_px = *center_px;\n"
       "  return o;\n"
       "}\n"
       "fragment float4 fs_plain() { return float4(1.0); }\n"
       "fragment float4 fs_coverage(float4 pos [[position]],\n"
       "                            uint mask [[sample_mask]],\n"
       "                            device atomic_uint *coverage [[buffer(0)]]) {\n"
       "  uint2 p = uint2(pos.xy);\n"
       "  if (p.x < 8 && p.y < 8)\n"
       "    atomic_fetch_or_explicit(&coverage[p.y * 8 + p.x], mask,\n"
       "                             memory_order_relaxed);\n"
       "  return float4(1.0);\n"
       "}\n"
       "fragment float4 fs_native_point_coord(CoordOut in [[stage_in]],\n"
       "                                      float2 pc [[point_coord]],\n"
       "                                      uint sid [[sample_id]],\n"
       "                                      device float2 *coords [[buffer(0)]]) {\n"
       "  uint2 p = uint2(in.position.xy);\n"
       "  if (p.x < 8 && p.y < 8 && sid < 8)\n"
       "    coords[(p.y * 8 + p.x) * 8 + sid] = pc;\n"
       "  return float4(1.0);\n"
       "}\n"
       "fragment float4 fs_emulated_point_coord(CoordOut in [[stage_in]],\n"
       "                                        uint sid [[sample_id]],\n"
       "                                        device float2 *coords [[buffer(0)]]) {\n"
       "  uint2 p = uint2(in.position.xy);\n"
       "  float2 pc = in.position.xy - in.center_px + float2(0.5);\n"
       "  if (p.x < 8 && p.y < 8 && sid < 8)\n"
       "    coords[(p.y * 8 + p.x) * 8 + sid] = pc;\n"
       "  return float4(1.0);\n"
       "}\n"
       "kernel void build_ordered_quads(device float2 *positions [[buffer(0)]],\n"
       "                                device DrawArgs *args [[buffer(1)]],\n"
       "                                device uint *source_count [[buffer(2)]],\n"
       "                                uint tid [[thread_position_in_grid]]) {\n"
       "  if (tid != 0) return;\n"
       "  const uint count = 3;\n"
       "  *source_count = count;\n"
       "  const float2 center = float2(0.125, -0.125);\n"
       "  const float2 h = float2(1.0 / 8.0, 1.0 / 8.0);\n"
       "  const float2 bl = center + float2(-h.x, -h.y);\n"
       "  const float2 br = center + float2( h.x, -h.y);\n"
       "  const float2 tl = center + float2(-h.x,  h.y);\n"
       "  const float2 tr = center + float2( h.x,  h.y);\n"
       "  for (uint i = 0; i < count; ++i) {\n"
       "    bool source_front = (i != 1);\n"
       "    uint b = i * 6;\n"
       "    if (source_front) {\n"
       "      positions[b + 0] = bl; positions[b + 1] = br; positions[b + 2] = tl;\n"
       "      positions[b + 3] = br; positions[b + 4] = tr; positions[b + 5] = tl;\n"
       "    } else {\n"
       "      positions[b + 0] = bl; positions[b + 1] = tl; positions[b + 2] = br;\n"
       "      positions[b + 3] = br; positions[b + 4] = tl; positions[b + 5] = tr;\n"
       "    }\n"
       "  }\n"
       "  args->vertexCount = count * 6;\n"
       "  args->instanceCount = 1;\n"
       "  args->vertexStart = 0;\n"
       "  args->baseInstance = 0;\n"
       "}\n";

   NSError *error = nil;
   id<MTLLibrary> lib = [device newLibraryWithSource:source
                                             options:nil
                                               error:&error];
   if (!lib)
      fail([NSString stringWithFormat:@"Metal shader compile failed: %@", error]);
   return lib;
}

static id<MTLRenderPipelineState>
make_pipeline(id<MTLDevice> device, id<MTLLibrary> lib,
              NSString *fragment_name, NSUInteger sample_count,
              bool stencil)
{
   MTLRenderPipelineDescriptor *desc =
      [[MTLRenderPipelineDescriptor alloc] init];
   desc.vertexFunction = [lib newFunctionWithName:@"vs_positions"];
   desc.fragmentFunction = [lib newFunctionWithName:fragment_name];
   desc.colorAttachments[0].pixelFormat = MTLPixelFormatBGRA8Unorm;
   desc.colorAttachments[0].writeMask = MTLColorWriteMaskAll;
   desc.rasterSampleCount = sample_count;
   desc.supportIndirectCommandBuffers = YES;
   if (stencil)
      desc.stencilAttachmentPixelFormat = MTLPixelFormatStencil8;

   NSError *error = nil;
   id<MTLRenderPipelineState> pipeline =
      [device newRenderPipelineStateWithDescriptor:desc error:&error];
   if (!pipeline) {
      fail([NSString stringWithFormat:@"pipeline %@ (%lu samples) failed: %@",
                                      fragment_name,
                                      (unsigned long)sample_count, error]);
   }
   return pipeline;
}

static id<MTLRenderPipelineState>
make_coord_pipeline(id<MTLDevice> device, id<MTLLibrary> lib,
                    NSString *fragment_name, NSUInteger sample_count)
{
   MTLRenderPipelineDescriptor *desc =
      [[MTLRenderPipelineDescriptor alloc] init];
   desc.vertexFunction = [lib newFunctionWithName:@"vs_coord"];
   desc.fragmentFunction = [lib newFunctionWithName:fragment_name];
   desc.colorAttachments[0].pixelFormat = MTLPixelFormatBGRA8Unorm;
   desc.rasterSampleCount = sample_count;

   NSError *error = nil;
   id<MTLRenderPipelineState> pipeline =
      [device newRenderPipelineStateWithDescriptor:desc error:&error];
   if (!pipeline) {
      fail([NSString stringWithFormat:@"coord pipeline %@ (%lu samples) failed: %@",
                                      fragment_name,
                                      (unsigned long)sample_count, error]);
   }
   return pipeline;
}

static MTLStencilDescriptor *
make_stencil(MTLCompareFunction compare, MTLStencilOperation pass,
             uint32_t read_mask, uint32_t write_mask)
{
   MTLStencilDescriptor *s = [[MTLStencilDescriptor alloc] init];
   s.stencilCompareFunction = compare;
   s.stencilFailureOperation = MTLStencilOperationKeep;
   s.depthFailureOperation = MTLStencilOperationKeep;
   s.depthStencilPassOperation = pass;
   s.readMask = read_mask;
   s.writeMask = write_mask;
   return s;
}

static id<MTLDepthStencilState>
make_front_back_state(id<MTLDevice> device)
{
   MTLDepthStencilDescriptor *desc = [[MTLDepthStencilDescriptor alloc] init];
   desc.frontFaceStencil =
      make_stencil(MTLCompareFunctionAlways,
                   MTLStencilOperationIncrementClamp, 0xff, 0xff);
   desc.backFaceStencil =
      make_stencil(MTLCompareFunctionAlways,
                   MTLStencilOperationReplace, 0xff, 0xff);
   return [device newDepthStencilStateWithDescriptor:desc];
}

static id<MTLDepthStencilState>
make_verify_state(id<MTLDevice> device)
{
   MTLDepthStencilDescriptor *desc = [[MTLDepthStencilDescriptor alloc] init];
   MTLStencilDescriptor *s =
      make_stencil(MTLCompareFunctionEqual, MTLStencilOperationKeep, 0xff, 0);
   desc.frontFaceStencil = s;
   desc.backFaceStencil = s;
   return [device newDepthStencilStateWithDescriptor:desc];
}

static id<MTLTexture>
make_color(id<MTLDevice> device, NSUInteger sample_count)
{
   MTLTextureDescriptor *d = [[MTLTextureDescriptor alloc] init];
   d.textureType = sample_count == 1 ? MTLTextureType2D
                                     : MTLTextureType2DMultisample;
   d.pixelFormat = MTLPixelFormatBGRA8Unorm;
   d.width = WIDTH;
   d.height = HEIGHT;
   d.depth = 1;
   d.mipmapLevelCount = 1;
   d.arrayLength = 1;
   d.sampleCount = sample_count;
   d.storageMode = sample_count == 1 ? MTLStorageModeShared
                                     : MTLStorageModePrivate;
   d.usage = MTLTextureUsageRenderTarget;
   id<MTLTexture> tex = [device newTextureWithDescriptor:d];
   if (!tex)
      fail([NSString stringWithFormat:@"failed color texture (%lu samples)",
                                      (unsigned long)sample_count]);
   return tex;
}

static id<MTLTexture>
make_stencil_texture(id<MTLDevice> device)
{
   MTLTextureDescriptor *d =
      [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:
                               MTLPixelFormatStencil8
                                                    width:WIDTH
                                                   height:HEIGHT
                                                mipmapped:NO];
   d.storageMode = MTLStorageModePrivate;
   d.usage = MTLTextureUsageRenderTarget;
   id<MTLTexture> tex = [device newTextureWithDescriptor:d];
   if (!tex)
      fail(@"failed stencil texture");
   return tex;
}

static void
verify_center_white(id<MTLTexture> color, const char *label)
{
   uint8_t pixels[WIDTH * HEIGHT * 4] = {0};
   [color getBytes:pixels
       bytesPerRow:WIDTH * 4
        fromRegion:MTLRegionMake2D(0, 0, WIDTH, HEIGHT)
       mipmapLevel:0];

   const unsigned x = WIDTH / 2;
   const unsigned y = HEIGHT / 2;
   const uint8_t *p = &pixels[(y * WIDTH + x) * 4];
   if (p[0] != 0xff || p[1] != 0xff || p[2] != 0xff || p[3] != 0xff) {
      fprintf(stderr, "FAIL: %s center = {%u,%u,%u,%u}\n",
              label, p[0], p[1], p[2], p[3]);
      exit(1);
   }
}

static void
run_gpu_indirect_stencil_order(id<MTLDevice> device,
                               id<MTLCommandQueue> queue,
                               id<MTLLibrary> lib)
{
   id<MTLRenderPipelineState> write_pipeline =
      make_pipeline(device, lib, @"fs_plain", 1, true);
   id<MTLRenderPipelineState> verify_pipeline =
      make_pipeline(device, lib, @"fs_plain", 1, true);

   NSError *error = nil;
   id<MTLComputePipelineState> build =
      [device newComputePipelineStateWithFunction:
                 [lib newFunctionWithName:@"build_ordered_quads"]
                                      error:&error];
   if (!build)
      fail([NSString stringWithFormat:@"compute pipeline failed: %@", error]);

   id<MTLBuffer> vertices =
      [device newBufferWithLength:3 * 6 * sizeof(simd_float2)
                          options:MTLResourceStorageModeShared];
   id<MTLBuffer> args =
      [device newBufferWithLength:sizeof(MTLDrawPrimitivesIndirectArguments)
                          options:MTLResourceStorageModeShared];
   id<MTLBuffer> source_count =
      [device newBufferWithLength:sizeof(uint32_t)
                          options:MTLResourceStorageModeShared];

   memset(vertices.contents, 0xcd, vertices.length);
   memset(args.contents, 0xcd, args.length);
   *(uint32_t *)source_count.contents = 0xdeadbeef;

   id<MTLTexture> color = make_color(device, 1);
   id<MTLTexture> stencil = make_stencil_texture(device);

   id<MTLCommandBuffer> cb = [queue commandBuffer];

   id<MTLComputeCommandEncoder> c = [cb computeCommandEncoder];
   [c setComputePipelineState:build];
   [c setBuffer:vertices offset:0 atIndex:0];
   [c setBuffer:args offset:0 atIndex:1];
   [c setBuffer:source_count offset:0 atIndex:2];
   [c dispatchThreads:MTLSizeMake(1, 1, 1)
      threadsPerThreadgroup:MTLSizeMake(1, 1, 1)];
   [c endEncoding];

   MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
   rp.colorAttachments[0].texture = color;
   rp.colorAttachments[0].loadAction = MTLLoadActionClear;
   rp.colorAttachments[0].storeAction = MTLStoreActionStore;
   rp.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 0);
   rp.stencilAttachment.texture = stencil;
   rp.stencilAttachment.loadAction = MTLLoadActionClear;
   rp.stencilAttachment.storeAction = MTLStoreActionDontCare;
   rp.stencilAttachment.clearStencil = 0;

   id<MTLRenderCommandEncoder> enc =
      [cb renderCommandEncoderWithDescriptor:rp];
   [enc setRenderPipelineState:write_pipeline];
   [enc setDepthStencilState:make_front_back_state(device)];
   [enc setFrontFacingWinding:MTLWindingClockwise];
   [enc setCullMode:MTLCullModeNone];
   [enc setStencilFrontReferenceValue:0x31 backReferenceValue:0xa7];
   [enc setVertexBuffer:vertices offset:0 atIndex:0];

   /*
    * source order is FRONT, BACK, FRONT, all on one pixel:
    *   correct:          0 -> 1 -> 0xa7 -> 0xa8
    *   front grouped:    0 -> 1 -> 2    -> 0xa7
    *   back grouped:     0 -> 0xa7 -> 0xa8 -> 0xa9
    *
    * The source count and vertexCount are GPU-written; the CPU emits one
    * indirect draw and never loops over source primitives.
    */
   [enc drawPrimitives:MTLPrimitiveTypeTriangle
        indirectBuffer:args
  indirectBufferOffset:0];

   static const simd_float2 verify_position = {0.125f, -0.125f};
   id<MTLBuffer> verify_vertex =
      [device newBufferWithBytes:&verify_position
                          length:sizeof(verify_position)
                         options:MTLResourceStorageModeShared];

   [enc setRenderPipelineState:verify_pipeline];
   [enc setDepthStencilState:make_verify_state(device)];
   [enc setStencilReferenceValue:0xa8];
   [enc setVertexBuffer:verify_vertex offset:0 atIndex:0];
   [enc drawPrimitives:MTLPrimitiveTypePoint
           vertexStart:0
           vertexCount:1];
   [enc endEncoding];

   [cb commit];
   check_cb(cb, "GPU-indirect triangle stencil order");

   uint32_t observed_count = *(uint32_t *)source_count.contents;
   if (observed_count != 3)
      fail([NSString stringWithFormat:@"GPU source count = %u, expected 3",
                                      observed_count]);

   verify_center_white(color, "GPU-indirect FRONT/BACK/FRONT");
   printf("PASS: GPU-generated source count/facing + one indirect triangle draw "
          "preserves FRONT->BACK->FRONT stencil order (0xa8)\n");
}

static void
fill_quad(simd_float2 *v, simd_float2 center)
{
   const float hx = 1.0f / (float)WIDTH;
   const float hy = 1.0f / (float)HEIGHT;
   const simd_float2 bl = {center.x - hx, center.y - hy};
   const simd_float2 br = {center.x + hx, center.y - hy};
   const simd_float2 tl = {center.x - hx, center.y + hy};
   const simd_float2 tr = {center.x + hx, center.y + hy};

   v[0] = bl; v[1] = br; v[2] = tl;
   v[3] = br; v[4] = tr; v[5] = tl;
}

static void
run_zero_length_unwritten_icb(id<MTLDevice> device,
                              id<MTLCommandQueue> queue,
                              id<MTLLibrary> lib)
{
   MTLIndirectCommandBufferDescriptor *desc =
      [[MTLIndirectCommandBufferDescriptor alloc] init];
   desc.commandTypes = MTLIndirectCommandTypeDraw;
   desc.inheritPipelineState = YES;
   desc.inheritBuffers = YES;

   enum { slots = 4 };
   id<MTLIndirectCommandBuffer> icb =
      [device newIndirectCommandBufferWithDescriptor:desc
                                    maxCommandCount:slots
                                            options:0];
   if (!icb)
      fail(@"failed to allocate public ICB for zero-range proof");

   MTLIndirectCommandBufferExecutionRange ranges[slots];
   for (uint32_t i = 0; i < slots; ++i)
      ranges[i] = (MTLIndirectCommandBufferExecutionRange){i, 0};

   id<MTLBuffer> range_buffer =
      [device newBufferWithBytes:ranges
                         length:sizeof(ranges)
                        options:MTLResourceStorageModeShared];

   id<MTLTexture> color = make_color(device, 1);
   MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
   rp.colorAttachments[0].texture = color;
   rp.colorAttachments[0].loadAction = MTLLoadActionClear;
   rp.colorAttachments[0].storeAction = MTLStoreActionDontCare;

   id<MTLRenderPipelineState> pipeline =
      make_pipeline(device, lib, @"fs_plain", 1, false);

   id<MTLCommandBuffer> cb = [queue commandBuffer];
   id<MTLRenderCommandEncoder> enc =
      [cb renderCommandEncoderWithDescriptor:rp];
   [enc setRenderPipelineState:pipeline];

   /*
    * No ICB slot is ever encoded.  Each valid slot is nevertheless named by
    * a GPU-readable execution range whose length is zero.
    */
   for (NSUInteger i = 0; i < slots; ++i) {
      [enc setStencilReferenceValue:(uint32_t)(0x10 + i)];
      [enc executeCommandsInBuffer:icb
                    indirectBuffer:range_buffer
              indirectBufferOffset:i * sizeof(ranges[0])];
   }

   [enc endEncoding];
   [cb commit];
   check_cb(cb, "zero-length unwritten ICB ranges");

   printf("PASS: public Metal validation accepts zero-length indirect ranges "
          "naming valid unwritten ICB slots\n");
}

static void
capture_coverage(id<MTLDevice> device, id<MTLCommandQueue> queue,
                 id<MTLRenderPipelineState> pipeline,
                 MTLPrimitiveType primitive, const simd_float2 *positions,
                 NSUInteger vertex_count, NSUInteger sample_count,
                 const MTLSamplePosition *sample_positions,
                 const MTLViewport *viewport, uint32_t out[PIXELS])
{
   id<MTLTexture> color = make_color(device, sample_count);
   id<MTLBuffer> pos =
      [device newBufferWithBytes:positions
                         length:vertex_count * sizeof(*positions)
                        options:MTLResourceStorageModeShared];
   id<MTLBuffer> coverage =
      [device newBufferWithLength:PIXELS * sizeof(uint32_t)
                          options:MTLResourceStorageModeShared];
   memset(coverage.contents, 0, coverage.length);

   MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
   rp.colorAttachments[0].texture = color;
   rp.colorAttachments[0].loadAction = MTLLoadActionClear;
   rp.colorAttachments[0].storeAction = MTLStoreActionDontCare;
   rp.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 0);
   if (sample_positions)
      [rp setSamplePositions:sample_positions count:sample_count];

   id<MTLCommandBuffer> cb = [queue commandBuffer];
   id<MTLRenderCommandEncoder> enc =
      [cb renderCommandEncoderWithDescriptor:rp];
   [enc setRenderPipelineState:pipeline];
   if (viewport)
      [enc setViewport:*viewport];
   [enc setVertexBuffer:pos offset:0 atIndex:0];
   [enc setFragmentBuffer:coverage offset:0 atIndex:0];
   [enc drawPrimitives:primitive vertexStart:0 vertexCount:vertex_count];
   [enc endEncoding];
   [cb commit];
   check_cb(cb, "coverage");

   memcpy(out, coverage.contents, coverage.length);
}

static void
dump_coverage(const uint32_t cov[PIXELS])
{
   for (unsigned y = 0; y < HEIGHT; ++y) {
      fprintf(stderr, "  ");
      for (unsigned x = 0; x < WIDTH; ++x)
         fprintf(stderr, "%08x%s", cov[y * WIDTH + x],
                 x + 1 == WIDTH ? "" : " ");
      fprintf(stderr, "\n");
   }
}

static void
compare_point_quad_coverage(id<MTLDevice> device, id<MTLCommandQueue> queue,
                            id<MTLLibrary> lib, NSUInteger sample_count,
                            const MTLSamplePosition *sample_positions,
                            const char *sample_label)
{
   id<MTLRenderPipelineState> pipeline =
      make_pipeline(device, lib, @"fs_coverage", sample_count, false);

   /*
    * Include half-pixel cases deliberately: these put sample positions on
    * primitive boundaries and are where a polygon surrogate is most likely
    * to differ from point-square coverage.
    */
   static const float offsets[][2] = {
      { 0.000f,  0.000f},
      { 0.125f,  0.000f},
      {-0.125f,  0.000f},
      { 0.250f,  0.250f},
      {-0.250f, -0.250f},
      { 0.375f, -0.375f},
      {-0.375f,  0.375f},
      { 0.500f,  0.000f},
      { 0.000f,  0.500f},
      {-0.500f,  0.000f},
      { 0.000f, -0.500f},
   };

   for (unsigned i = 0; i < sizeof(offsets) / sizeof(offsets[0]); ++i) {
      const float px = WIDTH * 0.5f + offsets[i][0];
      const float py = HEIGHT * 0.5f + offsets[i][1];

      /*
       * Only the relative subpixel displacement matters.  Metal's viewport
       * maps NDC over the attachment; y may be inverted, but the square is
       * symmetric and both primitives receive the same center.
       */
      simd_float2 center = {
         (2.0f * px / (float)WIDTH) - 1.0f,
         (2.0f * py / (float)HEIGHT) - 1.0f,
      };
      simd_float2 point[1] = {center};
      simd_float2 quad[6];
      fill_quad(quad, center);

      uint32_t point_cov[PIXELS], quad_cov[PIXELS];
      capture_coverage(device, queue, pipeline, MTLPrimitiveTypePoint,
                       point, 1, sample_count, sample_positions, NULL, point_cov);
      capture_coverage(device, queue, pipeline, MTLPrimitiveTypeTriangle,
                       quad, 6, sample_count, sample_positions, NULL, quad_cov);

      if (memcmp(point_cov, quad_cov, sizeof(point_cov)) != 0) {
         fprintf(stderr,
                 "FAIL: point/quad coverage mismatch: %s samples=%lu "
                 "offset=(%.3f,%.3f)\npoint:\n",
                 sample_label, (unsigned long)sample_count,
                 offsets[i][0], offsets[i][1]);
         dump_coverage(point_cov);
         fprintf(stderr, "quad:\n");
         dump_coverage(quad_cov);
         exit(2);
      }
   }

   printf("PASS: native 1px point coverage == 1px triangle-quad coverage "
          "(%s, %lu samples, %zu subpixel cases)\n",
          sample_label, (unsigned long)sample_count,
          sizeof(offsets) / sizeof(offsets[0]));
}

static void
run_viewport_edge_coverage_proof(id<MTLDevice> device,
                                 id<MTLCommandQueue> queue,
                                 id<MTLLibrary> lib,
                                 NSUInteger sample_count)
{
   id<MTLRenderPipelineState> pipeline =
      make_pipeline(device, lib, @"fs_coverage", sample_count, false);

   const MTLViewport vk_viewport = {2.0, 2.0, 4.0, 4.0, 0.0, 1.0};
   const MTLViewport meta_viewport = {0.0, 0.0, WIDTH, HEIGHT, 0.0, 1.0};

   /* Native point center lies exactly on the Vulkan viewport's left clip edge. */
   const simd_float2 point[1] = {{-1.0f, 0.0f}};

   /*
    * Naive surrogate: expand by half a pixel in the original viewport's clip
    * space.  The left half crosses x=-w and is clipped a second time by Metal.
    */
   const float ohx = 1.0f / 4.0f;
   const float ohy = 1.0f / 4.0f;
   const simd_float2 obl = {-1.0f - ohx, -ohy};
   const simd_float2 obr = {-1.0f + ohx, -ohy};
   const simd_float2 otl = {-1.0f - ohx,  ohy};
   const simd_float2 otr = {-1.0f + ohx,  ohy};
   const simd_float2 naive_quad[6] = {
      obl, obr, otl, obr, otr, otl,
   };

   /*
    * Correct surrogate: first bake the Vulkan viewport transform.  (-1,0)
    * in the 4x4 viewport at (2,2) is framebuffer center (2,4), which is
    * (-0.5,0) in an 8x8 meta viewport.  Expanding there avoids the original
    * clip edge while preserving the exact 1-pixel square in framebuffer space.
    */
   simd_float2 meta_quad[6];
   fill_quad(meta_quad, (simd_float2){-0.5f, 0.0f});

   uint32_t point_cov[PIXELS], naive_cov[PIXELS], meta_cov[PIXELS];
   capture_coverage(device, queue, pipeline, MTLPrimitiveTypePoint,
                    point, 1, sample_count, NULL, &vk_viewport, point_cov);
   capture_coverage(device, queue, pipeline, MTLPrimitiveTypeTriangle,
                    naive_quad, 6, sample_count, NULL, &vk_viewport, naive_cov);
   capture_coverage(device, queue, pipeline, MTLPrimitiveTypeTriangle,
                    meta_quad, 6, sample_count, NULL, &meta_viewport, meta_cov);

   MTLSamplePosition samples[8] = {{0}};
   [device getDefaultSamplePositions:samples count:sample_count];

   uint32_t expected[PIXELS] = {0};
   const float left = 1.5f, right = 2.5f;
   const float top = 3.5f, bottom = 4.5f;
   for (unsigned y = 0; y < HEIGHT; ++y) {
      for (unsigned x = 0; x < WIDTH; ++x) {
         for (unsigned s = 0; s < sample_count; ++s) {
            const float sx = x + samples[s].x;
            const float sy = y + samples[s].y;
            if (sx >= left && sx <= right && sy >= top && sy <= bottom)
               expected[y * WIDTH + x] |= 1u << s;
         }
      }
   }

   if (memcmp(meta_cov, expected, sizeof(expected)) != 0) {
      fprintf(stderr, "FAIL: meta-viewport surrogate mismatches Vulkan 1px-square oracle at viewport edge\n");
      fprintf(stderr, "expected:\n");
      dump_coverage(expected);
      fprintf(stderr, "meta:\n");
      dump_coverage(meta_cov);
      exit(4);
   }

   const bool native_matches_oracle =
      memcmp(point_cov, expected, sizeof(expected)) == 0;
   const bool naive_matches_oracle =
      memcmp(naive_cov, expected, sizeof(expected)) == 0;

   printf("PASS: meta-viewport triangle surrogate matches Vulkan 1px-square "
          "sample oracle across original viewport clip edge (%lu samples); "
          "native Metal point=%s, original-viewport triangle=%s\n",
          (unsigned long)sample_count,
          native_matches_oracle ? "matches" : "clips differently",
          naive_matches_oracle ? "matches" : "clips differently");
}

static void
capture_point_coords(id<MTLDevice> device, id<MTLCommandQueue> queue,
                     id<MTLRenderPipelineState> pipeline,
                     MTLPrimitiveType primitive,
                     const simd_float2 *positions, NSUInteger vertex_count,
                     simd_float2 center_px, NSUInteger sample_count,
                     const MTLSamplePosition *sample_positions,
                     simd_float2 out[PIXELS * 8])
{
   id<MTLTexture> color = make_color(device, sample_count);
   id<MTLBuffer> pos =
      [device newBufferWithBytes:positions
                         length:vertex_count * sizeof(*positions)
                        options:MTLResourceStorageModeShared];
   id<MTLBuffer> center =
      [device newBufferWithBytes:&center_px
                         length:sizeof(center_px)
                        options:MTLResourceStorageModeShared];
   id<MTLBuffer> coords =
      [device newBufferWithLength:PIXELS * 8 * sizeof(simd_float2)
                          options:MTLResourceStorageModeShared];

   simd_float2 *mapped = coords.contents;
   for (unsigned i = 0; i < PIXELS * 8; ++i)
      mapped[i] = (simd_float2){-999.0f, -999.0f};

   MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
   rp.colorAttachments[0].texture = color;
   rp.colorAttachments[0].loadAction = MTLLoadActionClear;
   rp.colorAttachments[0].storeAction = MTLStoreActionDontCare;
   rp.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 0);
   if (sample_positions)
      [rp setSamplePositions:sample_positions count:sample_count];

   id<MTLCommandBuffer> cb = [queue commandBuffer];
   id<MTLRenderCommandEncoder> enc =
      [cb renderCommandEncoderWithDescriptor:rp];
   [enc setRenderPipelineState:pipeline];
   [enc setVertexBuffer:pos offset:0 atIndex:0];
   [enc setVertexBuffer:center offset:0 atIndex:1];
   [enc setFragmentBuffer:coords offset:0 atIndex:0];
   [enc drawPrimitives:primitive vertexStart:0 vertexCount:vertex_count];
   [enc endEncoding];
   [cb commit];
   check_cb(cb, "point coord");

   memcpy(out, coords.contents, coords.length);
}

static void
compare_point_coord_emulation(id<MTLDevice> device, id<MTLCommandQueue> queue,
                              id<MTLLibrary> lib, NSUInteger sample_count,
                              const MTLSamplePosition *sample_positions,
                              const char *sample_label)
{
   id<MTLRenderPipelineState> point_pipeline =
      make_coord_pipeline(device, lib, @"fs_native_point_coord", sample_count);
   id<MTLRenderPipelineState> quad_pipeline =
      make_coord_pipeline(device, lib, @"fs_emulated_point_coord", sample_count);

   static const float offsets[][2] = {
      {0.0f, 0.0f},
      {0.25f, -0.25f},
      {0.5f, 0.0f},
      {-0.5f, 0.5f},
   };

   for (unsigned i = 0; i < sizeof(offsets) / sizeof(offsets[0]); ++i) {
      const float px = WIDTH * 0.5f + offsets[i][0];
      const float py = HEIGHT * 0.5f + offsets[i][1];
      simd_float2 center_ndc = {
         (2.0f * px / (float)WIDTH) - 1.0f,
         (2.0f * py / (float)HEIGHT) - 1.0f,
      };
      simd_float2 center_px = {
         (center_ndc.x + 1.0f) * 0.5f * WIDTH,
         (1.0f - center_ndc.y) * 0.5f * HEIGHT,
      };
      simd_float2 point[1] = {center_ndc};
      simd_float2 quad[6];
      fill_quad(quad, center_ndc);

      simd_float2 native[PIXELS * 8], emulated[PIXELS * 8];
      capture_point_coords(device, queue, point_pipeline, MTLPrimitiveTypePoint,
                           point, 1, center_px, sample_count, sample_positions,
                           native);
      capture_point_coords(device, queue, quad_pipeline,
                           MTLPrimitiveTypeTriangle, quad, 6, center_px,
                           sample_count, sample_positions, emulated);

      for (unsigned j = 0; j < PIXELS * 8; ++j) {
         const bool native_empty = native[j].x == -999.0f;
         const bool emu_empty = emulated[j].x == -999.0f;
         if (native_empty != emu_empty ||
             (!native_empty &&
              (fabsf(native[j].x - emulated[j].x) > 1e-5f ||
               fabsf(native[j].y - emulated[j].y) > 1e-5f))) {
            fprintf(stderr,
                    "FAIL: PointCoord mismatch %s samples=%lu offset=(%.3f,%.3f) "
                    "slot=%u native=(%.6f,%.6f) emu=(%.6f,%.6f)\n",
                    sample_label, (unsigned long)sample_count,
                    offsets[i][0], offsets[i][1], j,
                    native[j].x, native[j].y,
                    emulated[j].x, emulated[j].y);
            exit(3);
         }
      }
   }

   printf("PASS: native Metal point_coord == triangle emulation from "
          "FragCoord/flat center (%s, %lu samples)\n",
          sample_label, (unsigned long)sample_count);
}

int
main(void)
{
   @autoreleasepool {
      id<MTLDevice> device = MTLCreateSystemDefaultDevice();
      if (!device)
         fail(@"no Metal device");

      printf("Metal device: %s\n", device.name.UTF8String);
      id<MTLCommandQueue> queue = [device newCommandQueue];
      id<MTLLibrary> lib = make_library(device);

      run_gpu_indirect_stencil_order(device, queue, lib);
      run_zero_length_unwritten_icb(device, queue, lib);

      const NSUInteger counts[] = {1, 2, 4, 8};
      for (unsigned i = 0; i < sizeof(counts) / sizeof(counts[0]); ++i) {
         NSUInteger n = counts[i];
         if (![device supportsTextureSampleCount:n]) {
            printf("SKIP: sample count %lu unsupported\n", (unsigned long)n);
            continue;
         }
         compare_point_quad_coverage(device, queue, lib, n, NULL, "default");
         if (n == 1 || n == 4)
            compare_point_coord_emulation(device, queue, lib, n, NULL, "default");
      }

      if ([device supportsTextureSampleCount:4])
         run_viewport_edge_coverage_proof(device, queue, lib, 4);

      if (device.programmableSamplePositionsSupported &&
          [device supportsTextureSampleCount:4]) {
         const MTLSamplePosition custom[4] = {
            {0.125f, 0.125f},
            {0.875f, 0.125f},
            {0.125f, 0.875f},
            {0.875f, 0.875f},
         };
         compare_point_quad_coverage(device, queue, lib, 4, custom, "custom");
         compare_point_coord_emulation(device, queue, lib, 4, custom, "custom");
      } else {
         printf("SKIP: programmable 4x sample positions unsupported\n");
      }

      printf("PASS: indirect POINT triangle-surrogate proof complete\n");
   }
   return 0;
}
