#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

#include <math.h>
#include <stdint.h>

static void
die(NSString *message)
{
   fprintf(stderr, "FAIL: %s\n", message.UTF8String);
   exit(1);
}

static void
expect_close(const char *label, double got, double expected, double tolerance)
{
   if (fabs(got - expected) > tolerance) {
      fprintf(stderr, "FAIL: %s got %.12g expected %.12g (tol %.3g)\n",
              label, got, expected, tolerance);
      exit(1);
   }
   printf("PASS: %s got %.12g\n", label, got);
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
       "vertex VSOut vs_main(uint vid [[vertex_id]],\n"
       "                     constant float4 *p [[buffer(0)]]) {\n"
       "  VSOut o;\n"
       "  o.position = p[vid];\n"
       "  o.point_size = 1.0;\n"
       "  return o;\n"
       "}\n"
       "fragment void fs_main() {}\n";

   NSError *error = nil;
   id<MTLLibrary> lib = [device newLibraryWithSource:source options:nil error:&error];
   if (!lib)
      die([NSString stringWithFormat:@"shader compile failed: %@", error]);
   return lib;
}

static id<MTLRenderPipelineState>
make_pipeline(id<MTLDevice> device, id<MTLLibrary> lib, MTLPixelFormat format)
{
   MTLRenderPipelineDescriptor *desc = [[MTLRenderPipelineDescriptor alloc] init];
   desc.vertexFunction = [lib newFunctionWithName:@"vs_main"];
   desc.fragmentFunction = [lib newFunctionWithName:@"fs_main"];
   desc.depthAttachmentPixelFormat = format;
   if (format == MTLPixelFormatDepth32Float_Stencil8)
      desc.stencilAttachmentPixelFormat = format;

   NSError *error = nil;
   id<MTLRenderPipelineState> pipeline =
      [device newRenderPipelineStateWithDescriptor:desc error:&error];
   if (!pipeline)
      die([NSString stringWithFormat:@"pipeline compile failed: %@", error]);
   return pipeline;
}

static id<MTLDepthStencilState>
make_depth_state(id<MTLDevice> device)
{
   MTLDepthStencilDescriptor *desc = [[MTLDepthStencilDescriptor alloc] init];
   desc.depthCompareFunction = MTLCompareFunctionAlways;
   desc.depthWriteEnabled = YES;
   return [device newDepthStencilStateWithDescriptor:desc];
}

static double
render_depth(id<MTLDevice> device,
             id<MTLCommandQueue> queue,
             id<MTLLibrary> lib,
             MTLPixelFormat format,
             MTLPrimitiveType primitive,
             const float (*vertices)[4],
             NSUInteger vertex_count,
             float constant_factor,
             float slope_factor,
             float clamp)
{
   MTLTextureDescriptor *td =
      [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:format
                                                         width:1
                                                        height:1
                                                     mipmapped:NO];
   td.usage = MTLTextureUsageRenderTarget;
   td.storageMode = MTLStorageModePrivate;
   id<MTLTexture> depth = [device newTextureWithDescriptor:td];
   if (!depth)
      die(@"failed to allocate depth texture");

   id<MTLRenderPipelineState> pipeline = make_pipeline(device, lib, format);
   id<MTLDepthStencilState> ds = make_depth_state(device);
   id<MTLBuffer> vb =
      [device newBufferWithBytes:vertices
                          length:vertex_count * sizeof(vertices[0])
                         options:MTLResourceStorageModeShared];

   MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
   rp.depthAttachment.texture = depth;
   rp.depthAttachment.loadAction = MTLLoadActionClear;
   rp.depthAttachment.storeAction = MTLStoreActionStore;
   rp.depthAttachment.clearDepth = 1.0;
   if (format == MTLPixelFormatDepth32Float_Stencil8) {
      rp.stencilAttachment.texture = depth;
      rp.stencilAttachment.loadAction = MTLLoadActionClear;
      rp.stencilAttachment.storeAction = MTLStoreActionDontCare;
      rp.stencilAttachment.clearStencil = 0;
   }

   id<MTLBuffer> readback =
      [device newBufferWithLength:256 options:MTLResourceStorageModeShared];

   id<MTLCommandBuffer> cb = [queue commandBuffer];
   id<MTLRenderCommandEncoder> enc =
      [cb renderCommandEncoderWithDescriptor:rp];
   [enc setViewport:(MTLViewport){
      .originX = 0.0,
      .originY = 0.0,
      .width = 1.0,
      .height = 1.0,
      .znear = 0.0,
      .zfar = 1.0,
   }];
   [enc setRenderPipelineState:pipeline];
   [enc setDepthStencilState:ds];
   [enc setVertexBuffer:vb offset:0 atIndex:0];
   [enc setDepthBias:constant_factor slopeScale:slope_factor clamp:clamp];
   [enc drawPrimitives:primitive vertexStart:0 vertexCount:vertex_count];
   [enc endEncoding];

   id<MTLBlitCommandEncoder> blit = [cb blitCommandEncoder];
   if (format == MTLPixelFormatDepth32Float_Stencil8) {
      [blit copyFromTexture:depth
                sourceSlice:0
                sourceLevel:0
               sourceOrigin:MTLOriginMake(0, 0, 0)
                 sourceSize:MTLSizeMake(1, 1, 1)
                   toBuffer:readback
          destinationOffset:0
     destinationBytesPerRow:256
   destinationBytesPerImage:256
                    options:MTLBlitOptionDepthFromDepthStencil];
   } else {
      [blit copyFromTexture:depth
                sourceSlice:0
                sourceLevel:0
               sourceOrigin:MTLOriginMake(0, 0, 0)
                 sourceSize:MTLSizeMake(1, 1, 1)
                   toBuffer:readback
          destinationOffset:0
     destinationBytesPerRow:256
   destinationBytesPerImage:256];
   }
   [blit endEncoding];

   [cb commit];
   [cb waitUntilCompleted];
   if (cb.status == MTLCommandBufferStatusError)
      die([NSString stringWithFormat:@"depth command buffer failed: %@", cb.error]);

   if (format == MTLPixelFormatDepth16Unorm) {
      uint16_t raw = *(const uint16_t *)readback.contents;
      return (double)raw / 65535.0;
   }

   if (format == MTLPixelFormatDepth32Float ||
       format == MTLPixelFormatDepth32Float_Stencil8)
      return (double)*(const float *)readback.contents;

   die(@"unsupported probe depth format");
   return NAN;
}

int
main(void)
{
   @autoreleasepool {
      id<MTLDevice> device = MTLCreateSystemDefaultDevice();
      if (!device)
         die(@"no Metal device");

      printf("Metal device: %s\n", device.name.UTF8String);
      id<MTLCommandQueue> queue = [device newCommandQueue];
      id<MTLLibrary> lib = make_library(device);

      const float flat_triangle[3][4] = {
         {-1.0f, -1.0f, 0.5f, 1.0f},
         { 3.0f, -1.0f, 0.5f, 1.0f},
         {-1.0f,  3.0f, 0.5f, 1.0f},
      };

      double d32_base =
         render_depth(device, queue, lib, MTLPixelFormatDepth32Float,
                      MTLPrimitiveTypeTriangle, flat_triangle, 3, 0, 0, 0);
      double d32_plus =
         render_depth(device, queue, lib, MTLPixelFormatDepth32Float,
                      MTLPrimitiveTypeTriangle, flat_triangle, 3, 1, 0, 0);
      double d32_minus =
         render_depth(device, queue, lib, MTLPixelFormatDepth32Float,
                      MTLPrimitiveTypeTriangle, flat_triangle, 3, -1, 0, 0);

      const double d32_r = ldexp(1.0, -24);
      expect_close("D32 triangle +constant uses r=2^-24",
                   d32_plus - d32_base, d32_r, d32_r * 0.01);
      expect_close("D32 triangle -constant uses r=2^-24",
                   d32_minus - d32_base, -d32_r, d32_r * 0.01);

      const float quarter_triangle[3][4] = {
         {-1.0f, -1.0f, 0.25f, 1.0f},
         { 3.0f, -1.0f, 0.25f, 1.0f},
         {-1.0f,  3.0f, 0.25f, 1.0f},
      };
      double quarter_base =
         render_depth(device, queue, lib, MTLPixelFormatDepth32Float,
                      MTLPrimitiveTypeTriangle, quarter_triangle, 3, 0, 0, 0);
      double quarter_plus =
         render_depth(device, queue, lib, MTLPixelFormatDepth32Float,
                      MTLPrimitiveTypeTriangle, quarter_triangle, 3, 1, 0, 0);
      const double quarter_r = ldexp(1.0, -25);
      expect_close("D32 exponent-dependent r at z=0.25 is 2^-25",
                   quarter_plus - quarter_base, quarter_r, quarter_r * 0.01);

      /*
       * One source vertex is beyond Metal/Vulkan's far clip plane.  With a
       * zero slope factor, a constant bias isolates r.  The clipped polygon
       * reaches zf=1 (e=0), so r must be 2^-23; using the unclipped z=2
       * source range would incorrectly produce 2^-22.
       */
      const float clipped_triangle[3][4] = {
         {-1.0f, -1.0f, 0.25f, 1.0f},
         { 3.0f, -1.0f, 0.50f, 1.0f},
         {-1.0f,  3.0f, 2.00f, 1.0f},
      };
      double clipped_base =
         render_depth(device, queue, lib, MTLPixelFormatDepth32Float,
                      MTLPrimitiveTypeTriangle, clipped_triangle, 3, 0, 0, 0);
      double clipped_plus =
         render_depth(device, queue, lib, MTLPixelFormatDepth32Float,
                      MTLPrimitiveTypeTriangle, clipped_triangle, 3, 1, 0, 0);
      const double clipped_r = ldexp(1.0, -23);
      expect_close("D32 r uses post-clip polygon exponent range",
                   clipped_plus - clipped_base, clipped_r, clipped_r * 0.01);

      double d16_base =
         render_depth(device, queue, lib, MTLPixelFormatDepth16Unorm,
                      MTLPrimitiveTypeTriangle, flat_triangle, 3, 0, 0, 0);
      double d16_plus =
         render_depth(device, queue, lib, MTLPixelFormatDepth16Unorm,
                      MTLPrimitiveTypeTriangle, flat_triangle, 3, 1, 0, 0);

      /*
       * D16 storage quantization is 1/65535.  A Vulkan/Metal constant factor of
       * one with canonical r=2^-16 must advance the stored value by one code.
       */
      expect_close("D16 triangle +constant advances one UNORM code",
                   d16_plus - d16_base, 1.0 / 65535.0, 1e-12);

      double d32s8_base =
         render_depth(device, queue, lib, MTLPixelFormatDepth32Float_Stencil8,
                      MTLPrimitiveTypeTriangle, flat_triangle, 3, 0, 0, 0);
      double d32s8_plus =
         render_depth(device, queue, lib, MTLPixelFormatDepth32Float_Stencil8,
                      MTLPrimitiveTypeTriangle, flat_triangle, 3, 1, 0, 0);
      expect_close("D32S8 triangle +constant uses D32 r=2^-24",
                   d32s8_plus - d32s8_base, d32_r, d32_r * 0.01);

      const float point[1][4] = {
         {0.0f, 0.0f, 0.5f, 1.0f},
      };
      double point_base =
         render_depth(device, queue, lib, MTLPixelFormatDepth32Float,
                      MTLPrimitiveTypePoint, point, 1, 0, 0, 0);
      double point_biased =
         render_depth(device, queue, lib, MTLPixelFormatDepth32Float,
                      MTLPrimitiveTypePoint, point, 1, 65536.0f, 8.0f, 0);
      expect_close("Metal native point ignores depth bias",
                   point_biased, point_base, 0.0);

      const float sloped_triangle[3][4] = {
         {-1.0f, -1.0f, 0.25f, 1.0f},
         { 3.0f, -1.0f, 0.50f, 1.0f},
         {-1.0f,  3.0f, 0.25f, 1.0f},
      };
      double slope_base =
         render_depth(device, queue, lib, MTLPixelFormatDepth32Float,
                      MTLPrimitiveTypeTriangle, sloped_triangle, 3, 0, 0, 0);
      double slope_plus =
         render_depth(device, queue, lib, MTLPixelFormatDepth32Float,
                      MTLPrimitiveTypeTriangle, sloped_triangle, 3, 0, 1, 0);
      double slope_clamped =
         render_depth(device, queue, lib, MTLPixelFormatDepth32Float,
                      MTLPrimitiveTypeTriangle, sloped_triangle, 3, 0, 1, 0.01f);

      expect_close("D32 triangle slope term m=0.125",
                   slope_plus - slope_base, 0.125, 2e-7);
      expect_close("D32 triangle positive depth-bias clamp",
                   slope_clamped - slope_base, 0.01, 2e-7);

      const float diagonal_slope_triangle[3][4] = {
         {-1.0f, -1.0f, 0.25f, 1.0f},
         { 3.0f, -1.0f, 0.50f, 1.0f},
         {-1.0f,  3.0f, 0.50f, 1.0f},
      };
      double diagonal_base =
         render_depth(device, queue, lib, MTLPixelFormatDepth32Float,
                      MTLPrimitiveTypeTriangle, diagonal_slope_triangle, 3,
                      0, 0, 0);
      double diagonal_plus =
         render_depth(device, queue, lib, MTLPixelFormatDepth32Float,
                      MTLPrimitiveTypeTriangle, diagonal_slope_triangle, 3,
                      0, 1, 0);
      expect_close("Metal slope approximation uses max(abs(dz/dx),abs(dz/dy))",
                   diagonal_plus - diagonal_base, 0.125, 2e-7);

      printf("PASS: Kosmic POINT depth-bias Metal proof complete\n");
   }
   return 0;
}
