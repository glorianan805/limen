/* SPDX-License-Identifier: MIT
 * Experimental shared flexible render bases. Assisted-by: LLM.
 * Included after the cache and task helpers in limen_metal4_cache.h.
 */
#ifndef LIMEN_FLEXIBLE_BASE_CAPACITY
#define LIMEN_FLEXIBLE_BASE_CAPACITY 128
#endif
@interface LimenFlexibleBase : NSObject {
@public
   id<MTLRenderPipelineState> pipeline;
   NSError *failure;
   BOOL pending;
}
@end
@implementation LimenFlexibleBase
- (void)dealloc { [pipeline release]; [failure release]; [super dealloc]; }
@end

@interface LimenFlexibleBases : NSObject {
@public
   NSCondition *gate;
   NSMutableDictionary *entries;
   NSMutableArray *order;
}
@end
@implementation LimenFlexibleBases
- (instancetype)init {
   self = [super init];
   if (self) {
      gate = [NSCondition new]; entries = [NSMutableDictionary new]; order = [NSMutableArray new];
   }
   return self;
}
- (void)dealloc { [gate release]; [entries release]; [order release]; [super dealloc]; }
@end
static char limen_flexible_bases_key;

static inline LimenFlexibleBases *limen_flexible_bases(id<MTL4Compiler> compiler)
{
   @synchronized (compiler) {
      LimenFlexibleBases *state = objc_getAssociatedObject(compiler, &limen_flexible_bases_key);
      if (!state) {
         state = [[LimenFlexibleBases new] autorelease];
         objc_setAssociatedObject(compiler, &limen_flexible_bases_key, state, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
      }
      return state;
   }
}

/* This first variant admits only KK's ordinary vertex-pulling, unlinked
 * render descriptors. Do not guess identities for static/dynamic linking,
 * mesh/tile stages or unrecognized function descriptors.
 * Include every other semantic property in the pinned SDK's render descriptor;
 * only the active attachments' colour substate is left unspecialized. */
static inline NSString *limen_flexible_identity(MTL4RenderPipelineDescriptor *desc,
                                                unsigned *attachments)
{
   if (desc.supportVertexBinaryLinking || desc.supportFragmentBinaryLinking ||
       desc.vertexStaticLinkingDescriptor.functionDescriptors.count ||
       desc.fragmentStaticLinkingDescriptor.functionDescriptors.count ||
       desc.vertexStaticLinkingDescriptor.privateFunctionDescriptors.count ||
       desc.fragmentStaticLinkingDescriptor.privateFunctionDescriptors.count ||
       desc.vertexStaticLinkingDescriptor.groups.count || desc.fragmentStaticLinkingDescriptor.groups.count)
      return nil;
   NSString *vertex = limen_metal4_function_selector(desc.vertexFunctionDescriptor);
   NSString *fragment = limen_metal4_function_selector(desc.fragmentFunctionDescriptor);
   if (!vertex || !fragment || !desc.vertexFunctionDescriptor || !desc.fragmentFunctionDescriptor ||
       !desc.rasterizationEnabled)
      return nil;
   *attachments = 0;
   for (unsigned i = 0; i < 8; i++)
      if (desc.colorAttachments[i].pixelFormat != MTLPixelFormatInvalid) *attachments |= 1u << i;
   if (!*attachments) return nil;
   NSMutableString *identity = [NSMutableString stringWithFormat:
      @"flex-v1:%@:%@:%u:%lu:%lu:%ld:%ld:%d:%lu:%ld:%ld:%ld:%lu",
      vertex, fragment, *attachments,
      (unsigned long)desc.inputPrimitiveTopology, (unsigned long)desc.rasterSampleCount,
      (long)desc.alphaToCoverageState, (long)desc.alphaToOneState, desc.rasterizationEnabled,
      (unsigned long)desc.maxVertexAmplificationCount, (long)desc.colorAttachmentMappingState,
      (long)desc.supportIndirectCommandBuffers, (long)desc.options.shaderValidation,
      (unsigned long)desc.options.shaderReflection];
   /* Metal's getter can supply a non-nil default vertex descriptor. Hash the
    * complete 31-slot vertex input state instead of treating its presence as
    * evidence that vertex fetching is enabled. */
   for (unsigned i = 0; i < 31; i++) {
      MTLVertexAttributeDescriptor *a = desc.vertexDescriptor.attributes[i];
      MTLVertexBufferLayoutDescriptor *b = desc.vertexDescriptor.layouts[i];
      [identity appendFormat:@":a%lu,%lu,%lu:b%lu,%lu,%lu",
         (unsigned long)a.format, (unsigned long)a.offset, (unsigned long)a.bufferIndex,
         (unsigned long)b.stride, (unsigned long)b.stepFunction, (unsigned long)b.stepRate];
   }
   return limen_metal4_source_key(identity);
}

static inline void limen_flexible_event(NSString *key, const char *phase, double started, BOOL success)
{
   uint64_t thread = 0; pthread_threadid_np(NULL, &thread);
   fprintf(stderr, "LIMEN_FLEXIBLE:worker=%u thread=%llu family=%s phase=%s elapsed_ns=%llu success=%d\n",
      getpid(), (unsigned long long)thread, key.UTF8String, phase,
      (unsigned long long)((limen_metal4_clock() - started) * 1e9), success);
}

static inline id<MTLRenderPipelineState>
limen_flexible_render(id<MTL4Compiler> compiler, MTL4PipelineDescriptor *descriptor,
                      MTL4RenderPipelineDynamicLinkingDescriptor *link,
                      NSString *archiveKey, NSError **error, BOOL *handled)
{
   *handled = NO;
   const char *enabled = getenv("LIMEN_KK_FLEXIBLE_PIPELINES");
   if (!enabled || strcmp(enabled, "1")) return nil;
   if (link || ![descriptor isKindOfClass:[MTL4RenderPipelineDescriptor class]]) {
      fprintf(stderr, "LIMEN_FLEXIBLE:worker=%u phase=unsupported reason=linked-or-nonrender\n", getpid());
      return nil;
   }
   MTL4RenderPipelineDescriptor *desc = (MTL4RenderPipelineDescriptor *)descriptor;
   unsigned attachments;
   NSString *key = limen_flexible_identity(desc, &attachments);
   if (!key) {
      fprintf(stderr, "LIMEN_FLEXIBLE:worker=%u phase=unsupported reason=unkeyed-or-special-state vertex_input=%d raster=%d vertex_key=%d fragment_key=%d vertex_link=%d fragment_link=%d\n",
         getpid(), desc.vertexDescriptor != nil, desc.rasterizationEnabled,
         limen_metal4_function_selector(desc.vertexFunctionDescriptor) != nil,
         limen_metal4_function_selector(desc.fragmentFunctionDescriptor) != nil,
         desc.supportVertexBinaryLinking, desc.supportFragmentBinaryLinking);
      return nil;
   }
   *handled = YES;
   double started = limen_metal4_clock();
   LimenFlexibleBases *state = limen_flexible_bases(compiler);
   [state->gate lock];
   LimenFlexibleBase *entry = nil;
   BOOL build = NO;
   for (;;) {
      entry = [state->entries objectForKey:key];
      if (entry) { [entry retain]; break; }
      if (state->entries.count < LIMEN_FLEXIBLE_BASE_CAPACITY) {
         entry = [LimenFlexibleBase new]; entry->pending = YES; build = YES;
         [state->entries setObject:entry forKey:key]; [state->order addObject:key];
         break;
      }
      NSString *victim = nil;
      for (NSString *candidate in state->order)
         if (!((LimenFlexibleBase *)state->entries[candidate])->pending) { victim = candidate; break; }
      if (victim) {
         [state->entries removeObjectForKey:victim]; [state->order removeObject:victim];
      } else {
         [state->gate wait];
      }
   }
   while (!build && entry->pending) [state->gate wait];
   if (state->entries[key] == entry) {
      [state->order removeObject:key]; [state->order addObject:key];
   }
   [state->gate unlock];
   if (build) {
      MTL4RenderPipelineDescriptor *base = [desc copy];
      for (unsigned i = 0; i < 8; i++) {
         if (!(attachments & (1u << i))) continue;
         MTL4RenderPipelineColorAttachmentDescriptor *a = base.colorAttachments[i];
         a.pixelFormat = MTLPixelFormatUnspecialized;
         a.blendingState = MTL4BlendStateUnspecialized;
         a.sourceRGBBlendFactor = a.destinationRGBBlendFactor = MTLBlendFactorUnspecialized;
         a.sourceAlphaBlendFactor = a.destinationAlphaBlendFactor = MTLBlendFactorUnspecialized;
         a.rgbBlendOperation = a.alphaBlendOperation = MTLBlendOperationUnspecialized;
         a.writeMask = MTLColorWriteMaskUnspecialized;
      }
      NSError *failure = nil;
      id<MTLRenderPipelineState> pipeline = nil;
      LimenMetal4Cache *cache = limen_metal4_cache(compiler);
      for (id<MTL4Archive> archive in limen_metal4_candidates(cache, archiveKey)) {
         pipeline = [archive newRenderPipelineStateWithDescriptor:base error:NULL];
         if (pipeline) break;
      }
      const char *phase = pipeline ? "base-archive" : "base-build";
      if (!pipeline) pipeline = limen_metal4_render_task(compiler, base, nil, &failure);
      [base release];
      if (pipeline) limen_metal4_record_pipeline(cache, archiveKey);
      [state->gate lock];
      entry->pipeline = pipeline; entry->failure = [failure retain]; entry->pending = NO;
      [state->gate broadcast]; [state->gate unlock];
      limen_flexible_event(key, phase, started, pipeline != nil);
   } else {
      limen_flexible_event(key, "base-memory", started, entry->pipeline != nil);
   }
   id<MTLRenderPipelineState> base = [entry->pipeline retain];
   if (!base && error) *error = [[entry->failure retain] autorelease];
   [entry release];
   if (!base) return nil;
   started = limen_metal4_clock();
   LimenMetal4Tasks *tasks = limen_metal4_tasks(compiler);
   limen_metal4_task_enter(tasks);
   id<MTLRenderPipelineState> pipeline = [compiler newRenderPipelineStateBySpecializationWithDescriptor:desc
      pipeline:base error:error];
   limen_metal4_task_leave(tasks);
   [base release];
   limen_flexible_event(key, "specialize", started, pipeline != nil);
   return pipeline;
}
