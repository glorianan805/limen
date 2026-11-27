/* SPDX-License-Identifier: MIT. CPU-only cache concurrency and identity check. */
#define LIMEN_FLEXIBLE_BASE_CAPACITY 2
#define main metal_tasks_prior_main
#include "metal_compiler_tasks.m"
#undef main

@interface FlexibleTestCompiler : TestCompiler @end
@implementation FlexibleTestCompiler
- (id)newRenderPipelineStateBySpecializationWithDescriptor:(id)desc pipeline:(id)base error:(NSError **)error {
   (void)desc; (void)error; assert(base); return [TestPipeline new];
}
@end

static MTL4RenderPipelineDescriptor *flex_descriptor(unsigned family, unsigned variant)
{
   id library = [NSObject new];
   objc_setAssociatedObject(library, &limen_metal4_library_source_key, @"unit-source",
                            OBJC_ASSOCIATION_COPY_NONATOMIC);
   MTL4RenderPipelineDescriptor *desc = [[MTL4RenderPipelineDescriptor new] autorelease];
   MTL4LibraryFunctionDescriptor *fn = [MTL4LibraryFunctionDescriptor new];
   fn.library = library; fn.name = [NSString stringWithFormat:@"v%u", family];
   desc.vertexFunctionDescriptor = fn;
   fn.name = [NSString stringWithFormat:@"f%u", family]; desc.fragmentFunctionDescriptor = fn;
   [fn release]; [library release];
   desc.rasterizationEnabled = YES; desc.rasterSampleCount = 1;
   desc.inputPrimitiveTopology = MTLPrimitiveTopologyClassTriangle;
   desc.colorAttachments[0].pixelFormat = variant ? MTLPixelFormatBGRA8Unorm : MTLPixelFormatRGBA8Unorm;
   desc.colorAttachments[0].writeMask = variant ? MTLColorWriteMaskRed : MTLColorWriteMaskAll;
   return desc;
}

struct flexible_call { FlexibleTestCompiler *compiler; unsigned index; bool stress; };
static void *flexible_call(void *ptr)
{
   @autoreleasepool {
      struct flexible_call *call = ptr;
      for (unsigned i = 0; i < (call->stress ? 12u : 1u); i++) {
         MTL4RenderPipelineDescriptor *desc = flex_descriptor(call->stress ? (i + call->index) % 3 : 0, i % 2);
         BOOL handled = NO; NSError *error = nil;
         id pipeline = limen_flexible_render((id)call->compiler, desc, nil, @"archive-unit", &error, &handled);
         assert(handled && pipeline && !error); [pipeline release];
      }
   }
   return NULL;
}

int main(void)
{
   @autoreleasepool {
      setenv("LIMEN_KK_FLEXIBLE_PIPELINES", "1", 1);
      setenv("LIMEN_KK_METAL_ASYNC", "1", 1); setenv("LIMEN_KK_METAL_INFLIGHT", "2", 1);
      unsigned mask;
      MTL4RenderPipelineDescriptor *a = flex_descriptor(0, 0), *b = flex_descriptor(0, 1);
      NSString *key = limen_flexible_identity(a, &mask);
      assert(key && [key isEqual:limen_flexible_identity(b, &mask)]);
      b.rasterSampleCount = 2;
      assert(![key isEqual:limen_flexible_identity(b, &mask)]); b.rasterSampleCount = 1;
      b.vertexDescriptor.attributes[3].format = MTLVertexFormatFloat2;
      assert(![key isEqual:limen_flexible_identity(b, &mask)]);
      b = flex_descriptor(0, 0); b.vertexStaticLinkingDescriptor.groups = @{@"call": @[b.vertexFunctionDescriptor]};
      assert(!limen_flexible_identity(b, &mask));
      for (unsigned stress = 0; stress < 2; stress++) {
         FlexibleTestCompiler *compiler = [FlexibleTestCompiler new];
         pthread_t threads[8]; struct flexible_call calls[8];
         for (unsigned i = 0; i < 8; i++) {
            calls[i] = (struct flexible_call){compiler, i, stress};
            assert(!pthread_create(&threads[i], NULL, flexible_call, &calls[i]));
         }
         for (unsigned i = 0; i < 8; i++) assert(!pthread_join(threads[i], NULL));
         LimenFlexibleBases *state = limen_flexible_bases((id)compiler);
         assert(state->entries.count <= 2 && state->order.count == state->entries.count);
         assert(compiler->peak <= 2);
         if (!stress) assert(compiler->builds == 1);
         [compiler release]; assert(!atomic_load(&live_pipelines));
      }
   }
   puts("FLEXIBLE_BASES:identity, concurrent sharing, bounded eviction, ownership pass");
   return 0;
}
