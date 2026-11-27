/* Exact-source reuse and single-flight checks without a GPU/device. */
#include "limen_metal4_cache.h"
#include <assert.h>

@interface LibraryCompiler : NSObject {
@public
   NSLock *lock;
   unsigned calls, activeCalls, maxActive;
   BOOL failNext;
}
@end
@implementation LibraryCompiler
- (id)init { if ((self = [super init])) lock = [[NSLock alloc] init]; return self; }
- (id)newLibraryWithDescriptor:(id)desc error:(NSError **)error
{
   (void)desc; (void)error;
   [lock lock]; calls++; activeCalls++; maxActive = MAX(maxActive, activeCalls);
   BOOL fail = failNext; failNext = NO; [lock unlock];
   usleep(1000);
   [lock lock]; activeCalls--; [lock unlock];
   return fail ? nil : [[NSObject alloc] init];
}
- (void)dealloc { [lock release]; [super dealloc]; }
@end

static NSCondition *start;
static unsigned ready;
static BOOL go;
struct request { LibraryCompiler *compiler; unsigned thread; };
static void *libraries(void *opaque)
{
   struct request *request = opaque;
   @autoreleasepool {
      [start lock]; ready++; [start broadcast];
      while (!go) [start wait];
      [start unlock];
      for (unsigned i = 0; i < 128; i++) {
         NSString *source = [NSString stringWithFormat:@"source-%u", (i+request->thread)%64];
         id library = limen_metal4_library((id)request->compiler, source, MTLLanguageVersion3_2,
            MTLMathModeFast, MTLMathFloatingPointFunctionsFast, NULL);
         assert(library); [library release];
      }
   }
   return NULL;
}

int main(void)
{
   @autoreleasepool {
      LibraryCompiler *compiler = [[[LibraryCompiler alloc] init] autorelease];
      LimenMetal4Cache *cache = [[[LimenMetal4Cache alloc] init] autorelease];
      cache->gate = [[NSCondition alloc] init];
      cache->sourceLibraries = [[NSCache alloc] init];
      cache->pendingLibraries = [[NSMutableSet alloc] init];
      const char *logging = getenv("LIMEN_KK_CACHE_LOG");
      cache->requestLogging = logging && strcmp(logging, "0");
      objc_setAssociatedObject(compiler, &limen_metal4_cache_key, cache, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
      compiler->failNext = YES;
      assert(!limen_metal4_library((id)compiler, @"retry", MTLLanguageVersion3_2,
         MTLMathModeFast, MTLMathFloatingPointFunctionsFast, NULL));
      assert(cache->pendingLibraries.count == 0);
      id retry = limen_metal4_library((id)compiler, @"retry", MTLLanguageVersion3_2,
         MTLMathModeFast, MTLMathFloatingPointFunctionsFast, NULL);
      assert(retry); [retry release];
      start = [[NSCondition alloc] init];
      pthread_t threads[16]; struct request requests[16];
      for (unsigned i = 0; i < 16; i++) {
         requests[i] = (struct request){compiler, i};
         assert(!pthread_create(&threads[i], NULL, libraries, &requests[i]));
      }
      [start lock]; while (ready != 16) [start wait];
      go = YES; [start broadcast]; [start unlock];
      for (unsigned i = 0; i < 16; i++) assert(!pthread_join(threads[i], NULL));
      assert(compiler->calls == 66 && compiler->maxActive > 1);
      assert(cache->pendingLibraries.count == 0 && cache->active == 0 && cache->sourceCoalesced > 0);
      id original = limen_metal4_library((id)compiler, @"source-0", MTLLanguageVersion3_2,
         MTLMathModeFast, MTLMathFloatingPointFunctionsFast, NULL);
      MTLCompileOptions *options = [[[MTLCompileOptions alloc] init] autorelease];
      options.languageVersion = MTLLanguageVersion3_2;
      options.mathMode = MTLMathModeFast; options.mathFloatingPointFunctions = MTLMathFloatingPointFunctionsFast;
      id tagged = [[[NSObject alloc] init] autorelease];
      limen_metal4_tag_library(tagged, @"source-0", options);
      assert([objc_getAssociatedObject(original, &limen_metal4_library_source_key)
         isEqual:objc_getAssociatedObject(tagged, &limen_metal4_library_source_key)]);
      id version = limen_metal4_library((id)compiler, @"source-0", MTLLanguageVersion3_1,
         MTLMathModeFast, MTLMathFloatingPointFunctionsFast, NULL);
      id math = limen_metal4_library((id)compiler, @"source-0", MTLLanguageVersion3_2,
         MTLMathModeSafe, MTLMathFloatingPointFunctionsFast, NULL);
      id fp = limen_metal4_library((id)compiler, @"source-0", MTLLanguageVersion3_2,
         MTLMathModeFast, MTLMathFloatingPointFunctionsPrecise, NULL);
      assert(version != original && math != original && fp != original && compiler->calls == 69);
      cache->checkpoint = cache->flushing = YES;
      id readyLibrary = limen_metal4_library((id)compiler, @"source-0", MTLLanguageVersion3_2,
         MTLMathModeFast, MTLMathFloatingPointFunctionsFast, NULL);
      assert(readyLibrary == original && !cache->active);
      cache->checkpoint = cache->flushing = NO;
      assert(cache->sourceRequests == cache->sourceHits+cache->sourceCalls);
      assert(cache->sourceCalls == compiler->calls);
      [readyLibrary release]; [original release]; [version release]; [math release]; [fp release];
      [start release];
      printf("METAL4_LIBRARY_PASS:threads=16:unique=64:requests=2048:calls=64:retry=1:options-isolated=1:identity-unchanged=1:checkpoint-hit=1:max-parallel=%u:coalesced=%llu\n",
         compiler->maxActive, (unsigned long long)cache->sourceCoalesced);
   }
}
