/* Replay retained compute AIR through the production cache wrapper. No dispatch. */
#include "limen_metal4_cache.h"
int main(int argc, char **argv)
{
   assert(argc == 4);
   setenv("LIMEN_KK_METAL_CACHE_DIR", argv[1], 1);
   @autoreleasepool {
      NSArray *inputs = [NSJSONSerialization JSONObjectWithData:
         [NSData dataWithContentsOfFile:@(argv[2])] options:0 error:NULL];
      assert(inputs.count);
      id<MTLDevice> device = MTLCreateSystemDefaultDevice();
      MTL4CompilerDescriptor *options = [[[MTL4CompilerDescriptor alloc] init] autorelease];
      device.shouldMaximizeConcurrentCompilation = NO;
      LimenMetal4Cache *cache = [[[LimenMetal4Cache alloc] initWithDevice:device descriptor:options] autorelease];
      NSError *error = nil;
      id<MTL4Compiler> compiler = [device newCompilerWithDescriptor:options error:&error];
      assert(compiler);
      objc_setAssociatedObject(compiler, &limen_metal4_cache_key, cache, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
      for (NSDictionary *input in inputs) {
         NSData *bytes = [NSData dataWithContentsOfFile:input[@"path"]];
         dispatch_data_t data = dispatch_data_create(bytes.bytes, bytes.length, NULL, DISPATCH_DATA_DESTRUCTOR_DEFAULT);
         id<MTLLibrary> library = [device newLibraryWithData:data error:&error];
         dispatch_release(data);
         assert(library);
         objc_setAssociatedObject(library, &limen_metal4_library_source_key,
            [@"msc-air-v1:" stringByAppendingString:input[@"key"]], OBJC_ASSOCIATION_COPY_NONATOMIC);
         MTL4LibraryFunctionDescriptor *function = [[[MTL4LibraryFunctionDescriptor alloc] init] autorelease];
         function.library = library; function.name = input[@"entry"];
         MTL4ComputePipelineDescriptor *desc = [[[MTL4ComputePipelineDescriptor alloc] init] autorelease];
         desc.computeFunctionDescriptor = function;
         desc.maxTotalThreadsPerThreadgroup = [input[@"threads"] unsignedLongLongValue];
         id<MTLComputePipelineState> pipeline = limen_metal4_compute(compiler, desc, &error);
         if (!pipeline) fprintf(stderr, "%s\n", error.localizedDescription.UTF8String);
         assert(pipeline);
         printf("AIR_REPLAY:future=%s ready=1 threads=%llu\n", [input[@"future"] UTF8String],
                (unsigned long long)desc.maxTotalThreadsPerThreadgroup);
         [pipeline release]; [library release];
      }
      bool warm = !strcmp(argv[3], "warm");
      assert(warm ? cache->misses == 0 : cache->misses == inputs.count);
      [cache flush];
      [compiler release]; [device release];
   }
}
