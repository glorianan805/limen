#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

static void
die(NSString *message)
{
   fprintf(stderr, "FAIL: %s\n", message.UTF8String);
   exit(1);
}

static id<MTLLibrary>
make_library(id<MTLDevice> device)
{
   NSString *source = @"#include <metal_stdlib>\n"
                      "using namespace metal;\n"
                      "struct VSOut {\n"
                      "  float4 position [[position]];\n"
                      "  float point_size [[point_size]];\n"
                      "};\n"
                      "vertex VSOut vs_main(uint vid [[vertex_id]],\n"
                      "                     constant float2 *positions [[buffer(0)]]) {\n"
                      "  VSOut o;\n"
                      "  o.position = float4(positions[vid], 0.5, 1.0);\n"
                      "  o.point_size = 1.0;\n"
                      "  return o;\n"
                      "}\n"
                      "fragment float4 fs_main() { return float4(1.0); }\n"
                      "struct ExecRange { uint location; uint length; };\n"
                      "kernel void build_ranges(device ExecRange *ranges [[buffer(0)]],\n"
                      "                         uint tid [[thread_position_in_grid]]) {\n"
                       "  if (tid >= 3) return;\n"
                       "  bool is_front = (tid != 1);\n"
                      "  ranges[2 * tid + 0] = ExecRange{tid, is_front ? 1u : 0u};\n"
                      "  ranges[2 * tid + 1] = ExecRange{tid, is_front ? 0u : 1u};\n"
                      "}\n";

   NSError *error = nil;
   id<MTLLibrary> lib = [device newLibraryWithSource:source options:nil error:&error];
   if (!lib)
      die([NSString stringWithFormat:@"Metal shader compile failed: %@", error]);
   return lib;
}

static id<MTLRenderPipelineState>
make_pipeline(id<MTLDevice> device, id<MTLLibrary> lib, bool color_write)
{
   MTLRenderPipelineDescriptor *desc = [[MTLRenderPipelineDescriptor alloc] init];
   desc.vertexFunction = [lib newFunctionWithName:@"vs_main"];
   desc.fragmentFunction = [lib newFunctionWithName:@"fs_main"];
   desc.colorAttachments[0].pixelFormat = MTLPixelFormatBGRA8Unorm;
   desc.colorAttachments[0].writeMask =
      color_write ? MTLColorWriteMaskAll : MTLColorWriteMaskNone;
   desc.stencilAttachmentPixelFormat = MTLPixelFormatStencil8;
   desc.supportIndirectCommandBuffers = YES;

   NSError *error = nil;
   id<MTLRenderPipelineState> pipeline =
      [device newRenderPipelineStateWithDescriptor:desc error:&error];
   if (!pipeline)
      die([NSString stringWithFormat:@"render pipeline compile failed: %@", error]);
   return pipeline;
}

static MTLStencilDescriptor *
make_stencil_desc(MTLCompareFunction compare, MTLStencilOperation pass_op,
                  uint32_t write_mask)
{
   MTLStencilDescriptor *stencil = [[MTLStencilDescriptor alloc] init];
   stencil.stencilCompareFunction = compare;
   stencil.stencilFailureOperation = MTLStencilOperationKeep;
   stencil.depthFailureOperation = MTLStencilOperationKeep;
   stencil.depthStencilPassOperation = pass_op;
   stencil.readMask = 0xff;
   stencil.writeMask = write_mask;
   return stencil;
}

/*
 * POINT rasterization has no useful source-polygon facing in Metal.  Fold one
 * Vulkan face's stencil tuple into both Metal face slots so the final native
 * point cannot accidentally select the wrong tuple.
 */
static id<MTLDepthStencilState>
make_folded_state(id<MTLDevice> device, MTLCompareFunction compare,
                  MTLStencilOperation pass_op, uint32_t write_mask)
{
   MTLDepthStencilDescriptor *desc = [[MTLDepthStencilDescriptor alloc] init];
   MTLStencilDescriptor *stencil =
      make_stencil_desc(compare, pass_op, write_mask);
   desc.frontFaceStencil = stencil;
   desc.backFaceStencil = stencil;
   return [device newDepthStencilStateWithDescriptor:desc];
}

static id<MTLTexture>
make_texture(id<MTLDevice> device, MTLPixelFormat format,
             MTLTextureUsage usage, MTLStorageMode storage)
{
   MTLTextureDescriptor *desc =
      [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:format
                                                         width:4
                                                        height:1
                                                     mipmapped:NO];
   desc.usage = usage;
   desc.storageMode = storage;
   id<MTLTexture> tex = [device newTextureWithDescriptor:desc];
   if (!tex)
      die([NSString stringWithFormat:@"failed to allocate texture format %lu",
                                     (unsigned long)format]);
   return tex;
}

static void
verify_color(id<MTLTexture> color, const char *label)
{
   uint8_t pixels[4 * 4] = {0};
   MTLRegion region = MTLRegionMake2D(0, 0, 4, 1);
   [color getBytes:pixels
        bytesPerRow:sizeof(pixels)
         fromRegion:region
        mipmapLevel:0];

   for (unsigned pixel = 0; pixel < 2; pixel++) {
      const uint8_t *bgra = &pixels[pixel * 4];
      if (bgra[0] != 0xff || bgra[1] != 0xff ||
          bgra[2] != 0xff || bgra[3] != 0xff) {
         fprintf(stderr,
                 "FAIL: %s pixel %u verification color = "
                 "{%u,%u,%u,%u}, expected white\n",
                 label, pixel, bgra[0], bgra[1], bgra[2], bgra[3]);
         exit(1);
      }
   }

   const uint8_t *unused = &pixels[2 * 4];
   if (unused[0] || unused[1] || unused[2] || unused[3])
      die([NSString stringWithFormat:@"%s touched an unused pixel", label]);
}

static void
verify_single_color(id<MTLTexture> color, const char *label)
{
   uint8_t pixels[4 * 4] = {0};
   MTLRegion region = MTLRegionMake2D(0, 0, 4, 1);
   [color getBytes:pixels
        bytesPerRow:sizeof(pixels)
         fromRegion:region
        mipmapLevel:0];

   const uint8_t *first = &pixels[0];
   if (first[0] != 0xff || first[1] != 0xff ||
       first[2] != 0xff || first[3] != 0xff)
      die([NSString stringWithFormat:@"%s order-verification pixel is not white",
                                     label]);

   for (unsigned pixel = 1; pixel < 4; pixel++) {
      const uint8_t *unused = &pixels[pixel * 4];
      if (unused[0] || unused[1] || unused[2] || unused[3])
         die([NSString stringWithFormat:@"%s touched unused pixel %u",
                                        label, pixel]);
   }
}

static void
encode_source_face_pair(id<MTLRenderCommandEncoder> enc,
                        id<MTLIndirectCommandBuffer> icb,
                        id<MTLBuffer> ranges,
                        NSUInteger polygon_index,
                        id<MTLDepthStencilState> front_state,
                        id<MTLDepthStencilState> back_state,
                        uint32_t front_ref, uint32_t back_ref)
{
   const NSUInteger stride = sizeof(MTLIndirectCommandBufferExecutionRange);
   const NSUInteger front_offset = (polygon_index * 2 + 0) * stride;
   const NSUInteger back_offset = (polygon_index * 2 + 1) * stride;

   /*
    * Both face slots receive the selected Vulkan reference.  Exactly one of
    * these two indirect ranges has length 1; the other has length 0.  A GPU
    * primitive stage can therefore select the source face without CPU readback.
    */
   [enc setDepthStencilState:front_state];
   [enc setStencilReferenceValue:front_ref];
   [enc executeCommandsInBuffer:icb
                 indirectBuffer:ranges
           indirectBufferOffset:front_offset];

   [enc setDepthStencilState:back_state];
   [enc setStencilReferenceValue:back_ref];
   [enc executeCommandsInBuffer:icb
                 indirectBuffer:ranges
           indirectBufferOffset:back_offset];
}

static void
run_case(id<MTLDevice> device, id<MTLCommandQueue> queue,
         id<MTLRenderPipelineState> write_pipeline,
         id<MTLRenderPipelineState> verify_pipeline,
         id<MTLIndirectCommandBuffer> icb,
         id<MTLBuffer> positions,
         id<MTLBuffer> ranges,
         id<MTLDepthStencilState> front_state,
         id<MTLDepthStencilState> back_state,
         const uint8_t expected[2],
         uint32_t front_ref, uint32_t back_ref,
         const char *label)
{
   id<MTLTexture> color =
      make_texture(device, MTLPixelFormatBGRA8Unorm,
                   MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead,
                   MTLStorageModeShared);
   id<MTLTexture> stencil =
      make_texture(device, MTLPixelFormatStencil8,
                   MTLTextureUsageRenderTarget, MTLStorageModePrivate);

   MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
   rp.colorAttachments[0].texture = color;
   rp.colorAttachments[0].loadAction = MTLLoadActionClear;
   rp.colorAttachments[0].storeAction = MTLStoreActionStore;
   rp.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 0);
   rp.stencilAttachment.texture = stencil;
   rp.stencilAttachment.loadAction = MTLLoadActionClear;
   rp.stencilAttachment.storeAction = MTLStoreActionDontCare;
   rp.stencilAttachment.clearStencil = 0;

   id<MTLCommandBuffer> cb = [queue commandBuffer];
   id<MTLRenderCommandEncoder> enc =
      [cb renderCommandEncoderWithDescriptor:rp];

   [enc setRenderPipelineState:write_pipeline];
   [enc useResource:positions
               usage:MTLResourceUsageRead
              stages:MTLRenderStageVertex];

   encode_source_face_pair(enc, icb, ranges, 0, front_state, back_state,
                           front_ref, back_ref);
   encode_source_face_pair(enc, icb, ranges, 1, front_state, back_state,
                           front_ref, back_ref);

   id<MTLDepthStencilState> verify_state =
      make_folded_state(device, MTLCompareFunctionEqual,
                        MTLStencilOperationKeep, 0x00);
   [enc setRenderPipelineState:verify_pipeline];
   [enc setDepthStencilState:verify_state];
   [enc setVertexBuffer:positions offset:0 atIndex:0];

   for (NSUInteger i = 0; i < 2; i++) {
      [enc setStencilReferenceValue:expected[i]];
      [enc drawPrimitives:MTLPrimitiveTypePoint
              vertexStart:i
              vertexCount:1];
   }

   [enc endEncoding];
   [cb commit];
   [cb waitUntilCompleted];

   if (cb.status == MTLCommandBufferStatusError)
      die([NSString stringWithFormat:@"%s command buffer failed: %@",
                                     label, cb.error]);

   verify_color(color, label);
   printf("PASS: %s\n", label);
}

static void
run_order_case(id<MTLDevice> device, id<MTLCommandQueue> queue,
               id<MTLRenderPipelineState> write_pipeline,
               id<MTLRenderPipelineState> verify_pipeline,
               id<MTLIndirectCommandBuffer> icb,
               id<MTLBuffer> positions,
               id<MTLBuffer> ranges,
               id<MTLDepthStencilState> front_state,
               id<MTLDepthStencilState> back_state,
               uint32_t front_ref, uint32_t back_ref)
{
   id<MTLTexture> color =
      make_texture(device, MTLPixelFormatBGRA8Unorm,
                   MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead,
                   MTLStorageModeShared);
   id<MTLTexture> stencil =
      make_texture(device, MTLPixelFormatStencil8,
                   MTLTextureUsageRenderTarget, MTLStorageModePrivate);

   MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
   rp.colorAttachments[0].texture = color;
   rp.colorAttachments[0].loadAction = MTLLoadActionClear;
   rp.colorAttachments[0].storeAction = MTLStoreActionStore;
   rp.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 0);
   rp.stencilAttachment.texture = stencil;
   rp.stencilAttachment.loadAction = MTLLoadActionClear;
   rp.stencilAttachment.storeAction = MTLStoreActionDontCare;
   rp.stencilAttachment.clearStencil = 0;

   id<MTLCommandBuffer> cb = [queue commandBuffer];
   id<MTLRenderCommandEncoder> enc =
      [cb renderCommandEncoderWithDescriptor:rp];

   [enc setRenderPipelineState:write_pipeline];
   [enc useResource:positions
               usage:MTLResourceUsageRead
              stages:MTLRenderStageVertex];

   /*
    * The generated facing sequence is FRONT, BACK, FRONT.  All three commands
    * overlap one pixel.  Front Increment / back Replace(0xa7) produces:
    *
    *   source order:       0 -> 1 -> 0xa7 -> 0xa8
    *   front group first:  0 -> 1 -> 2    -> 0xa7
    *   back group first:   0 -> 0xa7 -> 0xa8 -> 0xa9
    *
    * Therefore neither whole-draw face grouping is semantically equivalent.
    */
   for (NSUInteger i = 0; i < 3; i++)
      encode_source_face_pair(enc, icb, ranges, i, front_state, back_state,
                              front_ref, back_ref);

   id<MTLDepthStencilState> verify_state =
      make_folded_state(device, MTLCompareFunctionEqual,
                        MTLStencilOperationKeep, 0x00);
   [enc setRenderPipelineState:verify_pipeline];
   [enc setDepthStencilState:verify_state];
   [enc setVertexBuffer:positions offset:0 atIndex:0];
   [enc setStencilReferenceValue:0xa8];
   [enc drawPrimitives:MTLPrimitiveTypePoint vertexStart:0 vertexCount:1];

   [enc endEncoding];
   [cb commit];
   [cb waitUntilCompleted];

   if (cb.status == MTLCommandBufferStatusError)
      die([NSString stringWithFormat:@"order case failed: %@", cb.error]);

   verify_single_color(color, "source-order stencil preservation");
   printf("PASS: source-facing selection preserves source primitive order\n");
}

/*
 * Diagnostic only: current Apple Silicon objects expose an undocumented
 * per-command stencil-reference selector even though Xcode 27's public
 * MTLIndirectRenderCommand protocol does not declare one.  Prove whether that
 * runtime selector is functional, but never make it part of the production
 * recommendation.
 */
static void
run_private_icb_reference_probe(id<MTLDevice> device, id<MTLCommandQueue> queue,
                                id<MTLRenderPipelineState> write_pipeline,
                                id<MTLRenderPipelineState> verify_pipeline,
                                id<MTLBuffer> positions,
                                id<MTLDepthStencilState> front_state,
                                id<MTLDepthStencilState> back_state,
                                uint32_t front_ref, uint32_t back_ref)
{
   SEL ref_sel = NSSelectorFromString(@"setStencilReferenceValue:");

   MTLIndirectCommandBufferDescriptor *desc =
      [[MTLIndirectCommandBufferDescriptor alloc] init];
   desc.commandTypes = MTLIndirectCommandTypeDraw;
   desc.inheritPipelineState = NO;
   desc.inheritBuffers = NO;
   desc.inheritDepthStencilState = NO;
   desc.maxVertexBufferBindCount = 1;

   SEL inherit_stencil_refs_sel =
      NSSelectorFromString(@"setInheritStencilReferenceValues:");
   if (![(id)desc respondsToSelector:inherit_stencil_refs_sel]) {
      printf("SKIP: runtime private ICB stencil-reference inheritance "
             "selector absent\n");
      return;
   }

   NSMethodSignature *inherit_signature =
      [(id)desc methodSignatureForSelector:inherit_stencil_refs_sel];
   if (!inherit_signature)
      die(@"runtime inheritance selector has no Objective-C method signature");
   NSInvocation *inherit_invocation =
      [NSInvocation invocationWithMethodSignature:inherit_signature];
   inherit_invocation.target = desc;
   inherit_invocation.selector = inherit_stencil_refs_sel;
   BOOL inherit_stencil_refs = NO;
   [inherit_invocation setArgument:&inherit_stencil_refs atIndex:2];
   [inherit_invocation invoke];

   id<MTLIndirectCommandBuffer> icb =
      [device newIndirectCommandBufferWithDescriptor:desc
                                     maxCommandCount:2
                                             options:MTLResourceStorageModeShared];
   if (!icb)
      die(@"failed to allocate private-selector probe ICB");

   const id<MTLDepthStencilState> states[2] = {front_state, back_state};
   const uint32_t refs[2] = {front_ref, back_ref};
   for (NSUInteger i = 0; i < 2; i++) {
      id<MTLIndirectRenderCommand> cmd =
         [icb indirectRenderCommandAtIndex:i];
      if (![cmd respondsToSelector:ref_sel]) {
         printf("SKIP: runtime private ICB stencil-reference selector absent\n");
         return;
      }

      [cmd setRenderPipelineState:write_pipeline];
      [cmd setDepthStencilState:states[i]];
      [cmd setVertexBuffer:positions offset:0 atIndex:0];

      NSMethodSignature *signature =
         [(id)cmd methodSignatureForSelector:ref_sel];
      if (!signature)
         die(@"runtime selector has no Objective-C method signature");
      NSInvocation *invocation =
         [NSInvocation invocationWithMethodSignature:signature];
      invocation.target = cmd;
      invocation.selector = ref_sel;
      uint32_t ref = refs[i];
      [invocation setArgument:&ref atIndex:2];
      [invocation invoke];

      [cmd drawPrimitives:MTLPrimitiveTypePoint
              vertexStart:i
              vertexCount:1
            instanceCount:1
             baseInstance:0];
   }

   id<MTLTexture> color =
      make_texture(device, MTLPixelFormatBGRA8Unorm,
                   MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead,
                   MTLStorageModeShared);
   id<MTLTexture> stencil =
      make_texture(device, MTLPixelFormatStencil8,
                   MTLTextureUsageRenderTarget, MTLStorageModePrivate);

   MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
   rp.colorAttachments[0].texture = color;
   rp.colorAttachments[0].loadAction = MTLLoadActionClear;
   rp.colorAttachments[0].storeAction = MTLStoreActionStore;
   rp.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 0);
   rp.stencilAttachment.texture = stencil;
   rp.stencilAttachment.loadAction = MTLLoadActionClear;
   rp.stencilAttachment.storeAction = MTLStoreActionDontCare;
   rp.stencilAttachment.clearStencil = 0;

   id<MTLCommandBuffer> cb = [queue commandBuffer];
   id<MTLRenderCommandEncoder> enc =
      [cb renderCommandEncoderWithDescriptor:rp];
   [enc useResource:positions
               usage:MTLResourceUsageRead
              stages:MTLRenderStageVertex];
   [enc executeCommandsInBuffer:icb withRange:NSMakeRange(0, 2)];

   id<MTLDepthStencilState> verify_state =
      make_folded_state(device, MTLCompareFunctionEqual,
                        MTLStencilOperationKeep, 0x00);
   [enc setRenderPipelineState:verify_pipeline];
   [enc setDepthStencilState:verify_state];
   [enc setVertexBuffer:positions offset:0 atIndex:0];
   for (NSUInteger i = 0; i < 2; i++) {
      [enc setStencilReferenceValue:refs[i]];
      [enc drawPrimitives:MTLPrimitiveTypePoint vertexStart:i vertexCount:1];
   }

   [enc endEncoding];
   [cb commit];
   [cb waitUntilCompleted];
   if (cb.status == MTLCommandBufferStatusError)
      die([NSString stringWithFormat:@"private-selector probe failed: %@",
                                     cb.error]);

   verify_color(color, "undocumented per-command stencil-reference selector");
   printf("PASS: undocumented runtime per-command stencil-reference selector "
          "is functional on this device (diagnostic only)\n");
}

int
main(void)
{
   @autoreleasepool {
      if (@available(macOS 26.0, *)) {
         id<MTLDevice> device = MTLCreateSystemDefaultDevice();
         if (!device)
            die(@"no Metal device");

         printf("Metal device: %s\n", device.name.UTF8String);

         id<MTLCommandQueue> queue = [device newCommandQueue];
         id<MTLLibrary> lib = make_library(device);
         id<MTLRenderPipelineState> write_pipeline =
            make_pipeline(device, lib, false);
         id<MTLRenderPipelineState> verify_pipeline =
            make_pipeline(device, lib, true);

          const float pos[3][2] = {
             {-0.75f, 0.0f},
             {-0.25f, 0.0f},
             { 0.25f, 0.0f},
         };
         id<MTLBuffer> positions =
            [device newBufferWithBytes:pos
                                length:sizeof(pos)
                               options:MTLResourceStorageModeShared];

         MTLIndirectCommandBufferDescriptor *icb_desc =
            [[MTLIndirectCommandBufferDescriptor alloc] init];
         icb_desc.commandTypes = MTLIndirectCommandTypeDraw;
         icb_desc.inheritPipelineState = NO;
         icb_desc.inheritBuffers = NO;
         icb_desc.inheritDepthStencilState = YES;
         icb_desc.maxVertexBufferBindCount = 1;
         icb_desc.maxFragmentBufferBindCount = 0;

          id<MTLIndirectCommandBuffer> icb =
             [device newIndirectCommandBufferWithDescriptor:icb_desc
                                           maxCommandCount:3
                                                   options:MTLResourceStorageModeShared];
         if (!icb)
            die(@"failed to allocate indirect command buffer");

          for (NSUInteger i = 0; i < 3; i++) {
            id<MTLIndirectRenderCommand> cmd =
               [icb indirectRenderCommandAtIndex:i];
            [cmd setRenderPipelineState:write_pipeline];
            [cmd setVertexBuffer:positions offset:0 atIndex:0];
            [cmd drawPrimitives:MTLPrimitiveTypePoint
                    vertexStart:i
                    vertexCount:1
                  instanceCount:1
                   baseInstance:0];
         }

         id<MTLIndirectRenderCommand> probe =
            [icb indirectRenderCommandAtIndex:0];
         SEL depth_state_sel = NSSelectorFromString(@"setDepthStencilState:");
         SEL stencil_ref_sel = NSSelectorFromString(@"setStencilReferenceValue:");
         SEL stencil_refs_sel =
            NSSelectorFromString(@"setStencilFrontReferenceValue:backReferenceValue:");
         if (![probe respondsToSelector:depth_state_sel])
            die(@"MTLIndirectRenderCommand lacks macOS 26 depth/stencil state");
         const BOOL has_single_ref =
            [probe respondsToSelector:stencil_ref_sel];
         const BOOL has_split_refs =
            [probe respondsToSelector:stencil_refs_sel];
         printf("ICB runtime selector probe: single-ref=%s split-ref=%s\n",
                has_single_ref ? "yes" : "no",
                has_split_refs ? "yes" : "no");
         printf("PASS: public Xcode 27 MTLIndirectRenderCommand surface has "
                "per-command depth/stencil state; stencil references remain "
                "parent-encoder state\n");

         const uint32_t front_ref = 0x31;
         const uint32_t back_ref = 0xa7;

          /*
           * Generate source-facing sideband on the GPU: polygon facing is
           * FRONT, BACK, FRONT.  For each polygon, one face range is active
           * and the other is empty.
           */
         static_assert(sizeof(MTLIndirectCommandBufferExecutionRange) == 8,
                       "Metal ICB execution range layout changed");
          id<MTLBuffer> ranges =
             [device newBufferWithLength:
                        6 * sizeof(MTLIndirectCommandBufferExecutionRange)
                               options:MTLResourceStorageModeShared];
         NSError *compute_error = nil;
         id<MTLComputePipelineState> build_ranges_pipeline =
            [device newComputePipelineStateWithFunction:
                       [lib newFunctionWithName:@"build_ranges"]
                                             error:&compute_error];
         if (!build_ranges_pipeline)
            die([NSString stringWithFormat:@"range kernel compile failed: %@",
                                            compute_error]);

         id<MTLCommandBuffer> range_cb = [queue commandBuffer];
         id<MTLComputeCommandEncoder> range_enc =
            [range_cb computeCommandEncoder];
         [range_enc setComputePipelineState:build_ranges_pipeline];
         [range_enc setBuffer:ranges offset:0 atIndex:0];
          [range_enc dispatchThreads:MTLSizeMake(3, 1, 1)
              threadsPerThreadgroup:MTLSizeMake(3, 1, 1)];
         [range_enc endEncoding];
         [range_cb commit];
         [range_cb waitUntilCompleted];
         if (range_cb.status == MTLCommandBufferStatusError)
            die([NSString stringWithFormat:@"range kernel failed: %@",
                                            range_cb.error]);
         printf("PASS: source-facing execution ranges generated on GPU\n");

         id<MTLDepthStencilState> front_replace =
            make_folded_state(device, MTLCompareFunctionAlways,
                              MTLStencilOperationReplace, 0xff);
         id<MTLDepthStencilState> back_increment =
            make_folded_state(device, MTLCompareFunctionAlways,
                              MTLStencilOperationIncrementClamp, 0xff);
         const uint8_t expected_ops[2] = {0x31, 0x01};
         run_case(device, queue, write_pipeline, verify_pipeline,
                  icb, positions, ranges, front_replace, back_increment,
                  expected_ops, front_ref, back_ref,
                  "source-facing front Replace vs back IncrementClamp");

         id<MTLDepthStencilState> back_replace =
            make_folded_state(device, MTLCompareFunctionAlways,
                              MTLStencilOperationReplace, 0xff);
         const uint8_t expected_refs[2] = {0x31, 0xa7};
          run_case(device, queue, write_pipeline, verify_pipeline,
                   icb, positions, ranges, front_replace, back_replace,
                   expected_refs, front_ref, back_ref,
                   "distinct dynamic front/back references without reordering");

           if (has_single_ref)
              run_private_icb_reference_probe(
                 device, queue, write_pipeline, verify_pipeline, positions,
                 front_replace, back_replace, front_ref, back_ref);

           float (*overlap)[2] = positions.contents;
           for (NSUInteger i = 0; i < 3; i++) {
              overlap[i][0] = -0.75f;
              overlap[i][1] = 0.0f;
           }
           id<MTLDepthStencilState> front_increment =
              make_folded_state(device, MTLCompareFunctionAlways,
                                MTLStencilOperationIncrementClamp, 0xff);
           run_order_case(device, queue, write_pipeline, verify_pipeline, icb,
                          positions, ranges, front_increment, back_replace,
                          front_ref, back_ref);

           printf("PASS: Kosmic POINT stencil backend proof complete\n");
      } else {
         die(@"macOS 26+ is required for ICB depth/stencil inheritance control");
      }
   }
   return 0;
}
