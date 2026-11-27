/* SPDX-License-Identifier: MIT. Generated-by: LLM. Assisted-by: LLM. */
#include <Metal/MTL4MeshRenderPipeline.h>

mtl_render_pipeline_state *
mtl_new_object_pipeline_state(mtl_compiler *compiler, const char *source,
                              const char *entry, enum mtl_language_version version,
                              uint32_t threads)
{
   @autoreleasepool {
      NSString *src = [NSString stringWithUTF8String:source];
      NSString *signature = [NSString stringWithFormat:@"kernel void %s(", entry];
      NSRange start = [src rangeOfString:signature];
      if (start.location == NSNotFound)
         return NULL;
      NSMutableString *object = [[src mutableCopy] autorelease];
      bool has_global = [src containsString:@"gl_GlobalInvocationID [[thread_position_in_grid]]"];
      NSString *replacement = [NSString stringWithFormat:
         @"[[object]] void %s(\nconstant packed_uint3 &limen_exact_grid [[buffer(3)]],\n%@",
         entry, has_global ? @"" : @"uint3 limen_object_id [[thread_position_in_grid]],\n"];
      [object replaceCharactersInRange:start withString:replacement];
      NSRange body = [object rangeOfString:@"{" options:0
         range:NSMakeRange(start.location, object.length-start.location)];
      if (body.location == NSNotFound)
         return NULL;
      [object insertString:[NSString stringWithFormat:
         @"\nif (any(%@ >= uint3(limen_exact_grid))) return;\n",
         has_global ? @"gl_GlobalInvocationID" : @"limen_object_id"] atIndex:body.location+1];
      [object appendString:@"\n[[mesh]] void limen_empty_mesh() {}\n"];
      mtl_library *lib = mtl_new_library(compiler, object.UTF8String, version,
         MTL_MATH_MODE_FAST, MTL_MATH_FLOATING_POINT_FUNCTIONS_FAST);
      if (!lib)
         return NULL;
      MTL4MeshRenderPipelineDescriptor *pd = [[MTL4MeshRenderPipelineDescriptor new] autorelease];
      MTL4LibraryFunctionDescriptor *of = [[MTL4LibraryFunctionDescriptor new] autorelease];
      of.library = (id<MTLLibrary>)lib;
      of.name = [NSString stringWithUTF8String:entry];
      MTL4LibraryFunctionDescriptor *mf = [[MTL4LibraryFunctionDescriptor new] autorelease];
      mf.library = (id<MTLLibrary>)lib;
      mf.name = @"limen_empty_mesh";
      pd.objectFunctionDescriptor = of;
      pd.meshFunctionDescriptor = mf;
      pd.rasterizationEnabled = NO;
      pd.maxTotalThreadsPerObjectThreadgroup = threads;
      pd.maxTotalThreadsPerMeshThreadgroup = 1;
      NSError *error = nil;
      id<MTLRenderPipelineState> pipeline = [(id<MTL4Compiler>)compiler
         newRenderPipelineStateWithDescriptor:pd compilerTaskOptions:nil error:&error];
      if (!pipeline)
         fprintf(stderr, "LIMEN_KK_OBJECT:compile-failed=%s\n", error.localizedDescription.UTF8String);
      [(id)lib release];
      return pipeline;
   }
}
