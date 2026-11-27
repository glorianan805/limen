/*
 * C2 correctness probe using the production bridge translation unit and the
 * generated libkk tables. Run each mode in a fresh process; no timing claims.
 * SPDX-License-Identifier: MIT
 */
#include "mtl_compiler.m"
#include "libkk_metallib.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

/* Deliberately use the production generated argument layouts. */
static void
submit(id<MTLCommandQueue> queue, id<MTLComputePipelineState> pipeline,
       id<MTLBuffer> arguments, NSUInteger offset, id<MTLBuffer> first,
       id<MTLBuffer> second)
{
   id<MTLCommandBuffer> command = [queue commandBuffer];
   id<MTLComputeCommandEncoder> encoder = [command computeCommandEncoder];
   [encoder setComputePipelineState:pipeline];
   [encoder setBuffer:arguments offset:offset atIndex:0];
   [encoder useResource:first usage:MTLResourceUsageRead | MTLResourceUsageWrite];
   if (second)
      [encoder useResource:second usage:MTLResourceUsageRead | MTLResourceUsageWrite];
   [encoder dispatchThreads:MTLSizeMake(1, 1, 1)
       threadsPerThreadgroup:MTLSizeMake(1, 1, 1)];
   [encoder endEncoding];
   [command commit];
   [command waitUntilCompleted];
   if (command.status != MTLCommandBufferStatusCompleted) {
      fprintf(stderr, "LIBKK_OUTPUT_ERROR:%s\n", command.error.description.UTF8String);
      abort();
   }
}

static unsigned
verify_builtins(id<MTLDevice> device, id<MTLComputePipelineState> *pipelines,
                bool changed_source)
{
   id<MTLCommandQueue> queue = [device newCommandQueue];
   id<MTLBuffer> output = [device newBufferWithLength:256 options:MTLResourceStorageModeShared];
   id<MTLBuffer> copied = [device newBufferWithLength:256 options:MTLResourceStorageModeShared];
   id<MTLBuffer> arguments = [device newBufferWithLength:256 options:MTLResourceStorageModeShared];
   id<MTLBuffer> writes = [device newBufferWithLength:16 * 16 options:MTLResourceStorageModeShared];
   assert(queue && output && copied && arguments && writes);
   memset(output.contents, 0xcc, output.length);
   memset(copied.contents, 0xcc, copied.length);

   struct libkk_write_u32_args write = { .address = output.gpuAddress, .value = 113 };
   memcpy(arguments.contents, &write, sizeof(write));
   submit(queue, pipelines[LIBKK_WRITE_U32], arguments, 0, output, nil);
   assert(((uint32_t *)output.contents)[0] == (changed_source ? 114 : 113));
   unsigned checks = 1;
   printf("LIBKK_OUTPUT:kernel=write_u32:values=1:expected=%u:pass=1\n",
          changed_source ? 114 : 113);

   /* libkk_imm_write is a 16-byte address/value/padding record. The source
    * compiler's generated argument struct checks the outer pointer/count ABI. */
   struct { uint64_t address; uint32_t value, padding; } *records = writes.contents;
   for (unsigned i = 0; i < 16; ++i) {
      records[i].address = output.gpuAddress + i * sizeof(uint32_t);
      records[i].value = 19 + i * 7;
      records[i].padding = 0;
   }
   struct libkk_write_u32_sequence_args sequence = { .writes = writes.gpuAddress, .count = 16 };
   memcpy(arguments.contents, &sequence, sizeof(sequence));
   submit(queue, pipelines[LIBKK_WRITE_U32_SEQUENCE], arguments, 0, output, writes);
   for (unsigned i = 0; i < 16; ++i)
      assert(((uint32_t *)output.contents)[i] == 19 + i * 7);
   checks += 16;
   puts("LIBKK_OUTPUT:kernel=write_u32_sequence:values=16:pass=1");

   for (unsigned i = 0; i < 16; ++i) {
      struct libkk_copy_u32_args copy = {
         .dst = copied.gpuAddress + i * sizeof(uint32_t),
         .src = output.gpuAddress + i * sizeof(uint32_t)
      };
      memcpy(arguments.contents, &copy, sizeof(copy));
      submit(queue, pipelines[LIBKK_COPY_U32], arguments, 0, copied, output);
   }
   for (unsigned i = 0; i < 16; ++i)
      assert(((uint32_t *)copied.contents)[i] == 19 + i * 7);
   checks += 16;
   puts("LIBKK_OUTPUT:kernel=copy_u32:values=16:pass=1");
   [writes release];
   [arguments release];
   [copied release];
   [output release];
   [queue release];
   return checks;
}

int
main(int argc, char **argv)
{
   if (argc < 3 || argc > 5) {
      fprintf(stderr, "usage: %s CACHE MODE [changed-metallib identity]\n", argv[0]);
      return 2;
   }
   const char *mode = argv[2];
   bool source = !strcmp(mode, "source");
   bool changed = !strcmp(mode, "changed-source");
   bool state = !strcmp(mode, "changed-state");
   bool invalid = !strcmp(mode, "invalid");
   if (!(source || changed || state || invalid ||
         !strcmp(mode, "cold") || !strcmp(mode, "warm")))
      return 2;
   if ((changed || state) && argc != 5)
      return 2;
   setenv("LIMEN_KK_METAL_CACHE_DIR", argv[1], 1);
   setenv("LIMEN_KK_CACHE_LOG", "1", 1);

   @autoreleasepool {
      id<MTLDevice> device = MTLCreateSystemDefaultDevice();
      assert(device);
      mtl_compiler *compiler = mtl_new_compiler((mtl_device *)device);
      assert(compiler);
      LimenMetal4Cache *cache = limen_metal4_cache((id)compiler);
      assert(cache && cache->directory);
      if (invalid) {
         static const unsigned char bad_library[16] = {0};
         mtl_library *library = mtl_new_library_from_binary(
            compiler, bad_library, sizeof(bad_library), "invalid-library-control");
         assert(!library && cache->sourceCalls == 0);
         puts("LIBKK_NEGATIVE:invalid-library-rejected=1:source-calls=0:pass=1");
         mtl_flush_compiler_cache(compiler);
         [(id)compiler release]; [device release];
         return 0;
      }

      id<MTLComputePipelineState> pipelines[LIBKK_NUM_PROGRAMS] = {0};
      unsigned libraries = 0;
      for (unsigned i = 0; i < LIBKK_NUM_PROGRAMS; ++i) {
         const struct libkk_metallib *binary = &libkk_metallibs[i];
         mtl_library *library = NULL;
         if (source) {
            const struct kk_precompiled_info *info = (const void *)libkk_AppleSilicon[i];
            const char *msl = (const char *)info + sizeof(*info);
            library = mtl_new_library(compiler, msl, MTL_LANGUAGE_VERSION_4_0,
                                     MTL_MATH_MODE_FAST, MTL_MATH_FLOATING_POINT_FUNCTIONS_FAST);
         } else if ((changed || state) && i == LIBKK_WRITE_U32) {
            NSData *bytes = [NSData dataWithContentsOfFile:[NSString stringWithUTF8String:argv[3]]];
            assert(bytes);
            library = mtl_new_library_from_binary(compiler, bytes.bytes, bytes.length, argv[4]);
         } else {
            library = mtl_new_library_from_binary(
               compiler, binary->data, binary->size, binary->identity);
         }
         assert(library);
         ++libraries;
         mtl_function_descriptor *function =
            mtl_new_library_function_descriptor(library, "main_entrypoint");
         uint64_t threads = binary->info.workgroup_size[0] *
                            binary->info.workgroup_size[1] *
                            binary->info.workgroup_size[2];
         if (state && i == LIBKK_WRITE_U32)
            threads = 2;
         pipelines[i] = (id)mtl_new_compute_pipeline_state(compiler, function, threads);
         assert(pipelines[i]);
         if (state && i == LIBKK_WRITE_U32) {
            assert(pipelines[i].maxTotalThreadsPerThreadgroup >= 2);
            printf("LIBKK_STATE:requested-maxthreads=2:actual-maxthreads=%zu:pass=1\n",
                   (size_t)pipelines[i].maxTotalThreadsPerThreadgroup);
         }
         [(id)function release];
         [(id)library release];
      }
      unsigned checked = verify_builtins(device, pipelines, changed);
      assert(cache->sourceCalls == (source ? LIBKK_NUM_PROGRAMS : 0));
      printf("LIBKK_DONE:mode=%s:libraries=%u:pipelines=%u:source-requests=%llu:source-calls=%llu:values=%u:pass=1\n",
             mode, libraries, LIBKK_NUM_PROGRAMS,
             (unsigned long long)cache->sourceRequests,
             (unsigned long long)cache->sourceCalls, checked);
      mtl_flush_compiler_cache(compiler);
      for (unsigned i = 0; i < LIBKK_NUM_PROGRAMS; ++i)
         [pipelines[i] release];
      [(id)compiler release];
      [device release];
   }
   return 0;
}
