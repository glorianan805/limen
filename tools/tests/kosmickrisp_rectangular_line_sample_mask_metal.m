#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

#include <math.h>
#include <stdint.h>
#include <string.h>

enum {
   WIDTH = 24,
   HEIGHT = 24,
   MAX_SAMPLES = 8,
};

typedef struct {
   double x;
   double y;
} sample_pos;

static const sample_pos standard_1[] = {{0.5, 0.5}};
static const sample_pos standard_2[] = {{0.75, 0.75}, {0.25, 0.25}};
static const sample_pos standard_4[] = {
   {0.375, 0.125}, {0.875, 0.375}, {0.125, 0.625}, {0.625, 0.875},
};
static const sample_pos standard_8[] = {
   {0.5625, 0.3125}, {0.4375, 0.6875}, {0.8125, 0.5625},
   {0.3125, 0.1875}, {0.1875, 0.8125}, {0.0625, 0.4375},
   {0.6875, 0.9375}, {0.9375, 0.0625},
};

static const sample_pos custom_2[] = {{0.0625, 0.9375}, {0.9375, 0.0625}};
static const sample_pos custom_4[] = {
   {0.0625, 0.0625}, {0.3125, 0.8125}, {0.6875, 0.1875}, {0.9375, 0.9375},
};
static const sample_pos custom_8[] = {
   {0.0625, 0.5625}, {0.1875, 0.0625}, {0.3125, 0.8125}, {0.4375, 0.3125},
   {0.5625, 0.6875}, {0.6875, 0.1875}, {0.8125, 0.9375}, {0.9375, 0.4375},
};

static void
fail(NSString *message)
{
   fprintf(stderr, "FAIL: %s\n", message.UTF8String);
   exit(1);
}

static id<MTLLibrary>
make_library(id<MTLDevice> device)
{
   NSString *source =
      @"#include <metal_stdlib>\n"
       "using namespace metal;\n"
       "constant uint kWidth = 24;\n"
       "constant uint kHeight = 24;\n"
       "struct VSOut { float4 position [[position]]; };\n"
       "vertex VSOut vs_main(uint vid [[vertex_id]], constant float4 *p [[buffer(0)]]) {\n"
       "  VSOut o; o.position = p[vid]; return o;\n"
       "}\n"
       "fragment float4 fs_main(VSOut in [[stage_in]], uint sid [[sample_id]],\n"
       "                        device atomic_uint *masks [[buffer(0)]]) {\n"
       "  uint x = min((uint)floor(in.position.x), kWidth - 1);\n"
       "  uint y = min((uint)floor(in.position.y), kHeight - 1);\n"
       "  atomic_fetch_or_explicit(&masks[y * kWidth + x], 1u << sid, memory_order_relaxed);\n"
       "  return float4(0.0);\n"
       "}\n";

   NSError *error = nil;
   id<MTLLibrary> lib = [device newLibraryWithSource:source options:nil error:&error];
   if (!lib)
      fail([NSString stringWithFormat:@"shader compile failed: %@", error]);
   return lib;
}

static id<MTLRenderPipelineState>
make_pipeline(id<MTLDevice> device, id<MTLLibrary> lib, NSUInteger samples)
{
   MTLRenderPipelineDescriptor *desc = [[MTLRenderPipelineDescriptor alloc] init];
   desc.vertexFunction = [lib newFunctionWithName:@"vs_main"];
   desc.fragmentFunction = [lib newFunctionWithName:@"fs_main"];
   desc.colorAttachments[0].pixelFormat = MTLPixelFormatBGRA8Unorm;
   desc.colorAttachments[0].writeMask = MTLColorWriteMaskNone;
   desc.rasterSampleCount = samples;

   NSError *error = nil;
   id<MTLRenderPipelineState> pipeline =
      [device newRenderPipelineStateWithDescriptor:desc error:&error];
   if (!pipeline)
      fail([NSString stringWithFormat:@"pipeline compile failed (%lu samples): %@",
                                      (unsigned long)samples, error]);
   return pipeline;
}

static id<MTLTexture>
make_target(id<MTLDevice> device, NSUInteger samples)
{
   MTLTextureDescriptor *td = nil;
   if (samples == 1) {
      td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
                                                             width:WIDTH
                                                            height:HEIGHT
                                                         mipmapped:NO];
   } else {
      td = [[MTLTextureDescriptor alloc] init];
      td.textureType = MTLTextureType2DMultisample;
      td.pixelFormat = MTLPixelFormatBGRA8Unorm;
      td.width = WIDTH;
      td.height = HEIGHT;
      td.sampleCount = samples;
   }

   td.usage = MTLTextureUsageRenderTarget;
   td.storageMode = MTLStorageModePrivate;
   id<MTLTexture> texture = [device newTextureWithDescriptor:td];
   if (!texture)
      fail([NSString stringWithFormat:@"failed to allocate %lu-sample target",
                                      (unsigned long)samples]);
   return texture;
}

static void
screen_to_clip(double sx, double sy, float out[4])
{
   /*
    * Metal viewport framebuffer Y grows down from originY.  Convert an explicit
    * framebuffer-space point back to clip coordinates with W=1.
    */
   out[0] = (float)(2.0 * sx / WIDTH - 1.0);
   out[1] = (float)(1.0 - 2.0 * sy / HEIGHT);
   out[2] = 0.5f;
   out[3] = 1.0f;
}

static void
make_line_triangles(double ax, double ay, double bx, double by, float out[6][4])
{
   const double dx = bx - ax;
   const double dy = by - ay;
   const double len = hypot(dx, dy);
   if (len == 0.0)
      fail(@"probe line unexpectedly degenerate");

   const double nx = dy / len;
   const double ny = -dx / len;
   const double half = 0.5;

   const double corners[4][2] = {
      {ax + nx * half, ay + ny * half},
      {ax - nx * half, ay - ny * half},
      {bx - nx * half, by - ny * half},
      {bx + nx * half, by + ny * half},
   };
   const unsigned indices[6] = {0, 1, 2, 0, 2, 3};

   for (unsigned i = 0; i < 6; ++i)
      screen_to_clip(corners[indices[i]][0], corners[indices[i]][1], out[i]);
}

static bool
reference_covered(double ax, double ay, double bx, double by, double sx, double sy)
{
   const double dx = bx - ax;
   const double dy = by - ay;
   const double len2 = dx * dx + dy * dy;
   if (len2 == 0.0)
      return false;

   const double px = sx - ax;
   const double py = sy - ay;
   const double t = (px * dx + py * dy) / len2;
   if (t < 0.0 || t > 1.0)
      return false;

   const double dist = (px * dy - py * dx) / sqrt(len2);
   return fabs(dist) <= 0.5;
}

static uint32_t
reference_mask(double ax, double ay, double bx, double by,
               unsigned px, unsigned py,
               const sample_pos *positions, unsigned samples)
{
   uint32_t mask = 0;
   for (unsigned s = 0; s < samples; ++s) {
      if (reference_covered(ax, ay, bx, by,
                            px + positions[s].x,
                            py + positions[s].y))
         mask |= 1u << s;
   }
   return mask;
}

static unsigned
verify_masks(const uint32_t *got,
             double ax, double ay, double bx, double by,
             const sample_pos *positions, unsigned samples,
             const char *label)
{
   unsigned touched = 0;
   for (unsigned y = 0; y < HEIGHT; ++y) {
      for (unsigned x = 0; x < WIDTH; ++x) {
         const uint32_t expected =
            reference_mask(ax, ay, bx, by, x, y, positions, samples);
         const uint32_t actual = got[y * WIDTH + x];
         if (actual != expected) {
            fprintf(stderr,
                    "FAIL: %s pixel (%u,%u) mask got 0x%x expected 0x%x\n",
                    label, x, y, actual, expected);
            exit(1);
         }
         if (actual)
            ++touched;
      }
   }

   if (!touched)
      fail([NSString stringWithFormat:@"%s touched no samples", label]);

   printf("PASS: %-28s exact masks (%u covered pixels)\n", label, touched);
   return touched;
}

static void
render_case(id<MTLDevice> device,
            id<MTLCommandQueue> queue,
            id<MTLLibrary> lib,
            unsigned samples,
            const sample_pos *expected_positions,
            const sample_pos *programmed_positions,
            const char *label)
{
   if (![device supportsTextureSampleCount:samples]) {
      printf("SKIP: %-28s device lacks %ux MSAA\n", label, samples);
      return;
   }

   /*
    * Keep every tested sample comfortably farther than one 8-bit line
    * subpixel quantum (1/256 pixel) from the four ideal rectangle boundaries.
    * Boundary-quantization tolerance belongs to CTS; this probe is intended to
    * compare unambiguous sample ownership exactly.
    */
   const double ax = 3.699;
   const double ay = 5.084;
   const double bx = 19.748;
   const double by = 13.123;

   float vertices[6][4];
   make_line_triangles(ax, ay, bx, by, vertices);

   id<MTLRenderPipelineState> pipeline = make_pipeline(device, lib, samples);
   id<MTLTexture> target = make_target(device, samples);
   id<MTLBuffer> vb =
      [device newBufferWithBytes:vertices
                          length:sizeof(vertices)
                         options:MTLResourceStorageModeShared];
   id<MTLBuffer> masks =
      [device newBufferWithLength:WIDTH * HEIGHT * sizeof(uint32_t)
                          options:MTLResourceStorageModeShared];
   memset(masks.contents, 0, masks.length);

   MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
   rp.colorAttachments[0].texture = target;
   rp.colorAttachments[0].loadAction = MTLLoadActionClear;
   rp.colorAttachments[0].storeAction = MTLStoreActionDontCare;
   rp.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 0);

   if (programmed_positions) {
      if (samples == 1)
         fail(@"Metal does not support programmable 1x sample positions");

      MTLSamplePosition positions[MAX_SAMPLES];
      for (unsigned i = 0; i < samples; ++i) {
         positions[i].x = programmed_positions[i].x;
         positions[i].y = programmed_positions[i].y;
      }
      [rp setSamplePositions:positions count:samples];
   }

   id<MTLCommandBuffer> cb = [queue commandBuffer];
   id<MTLRenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];
   [enc setViewport:(MTLViewport){
      .originX = 0.0,
      .originY = 0.0,
      .width = WIDTH,
      .height = HEIGHT,
      .znear = 0.0,
      .zfar = 1.0,
   }];
   [enc setRenderPipelineState:pipeline];
   [enc setCullMode:MTLCullModeNone];
   [enc setVertexBuffer:vb offset:0 atIndex:0];
   [enc setFragmentBuffer:masks offset:0 atIndex:0];
   [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:6];
   [enc endEncoding];

   [cb commit];
   [cb waitUntilCompleted];
   if (cb.status == MTLCommandBufferStatusError)
      fail([NSString stringWithFormat:@"%s command buffer failed: %@", label, cb.error]);

   verify_masks((const uint32_t *)masks.contents,
                ax, ay, bx, by, expected_positions, samples, label);
}

static const sample_pos *
standard_positions(unsigned samples)
{
   switch (samples) {
   case 1: return standard_1;
   case 2: return standard_2;
   case 4: return standard_4;
   case 8: return standard_8;
   default: return NULL;
   }
}

static const sample_pos *
custom_positions(unsigned samples)
{
   switch (samples) {
   case 2: return custom_2;
   case 4: return custom_4;
   case 8: return custom_8;
   default: return NULL;
   }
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
      if (!queue)
         fail(@"failed to create command queue");
      id<MTLLibrary> lib = make_library(device);

      /*
       * First verify Metal's default 1x/2x/4x/8x patterns against Vulkan's
       * standard sample locations.  This is required by Kosmic's existing
       * standardSampleLocations=true contract.
       */
      for (unsigned samples = 1; samples <= 8; samples *= 2) {
         char label[64];
         snprintf(label, sizeof(label), "default-%ux", samples);
         render_case(device, queue, lib, samples,
                     standard_positions(samples), NULL, label);
      }

      /*
       * Then program Kosmic-compatible 1/16-grid positions.  The expected mask
       * comes from the same analytic Vulkan rectangle but uses the custom
       * sample coordinates.  No MSAA color resolve is performed: fragment
       * sample_id atomically ORs directly into a shared readback buffer.
       */
      for (unsigned samples = 2; samples <= 8; samples *= 2) {
         char label[64];
         snprintf(label, sizeof(label), "programmable-%ux", samples);
         const sample_pos *positions = custom_positions(samples);
         render_case(device, queue, lib, samples, positions, positions, label);
      }

      printf("PASS: native Metal rectangular-line sample-mask proof complete\n");
   }

   return 0;
}
