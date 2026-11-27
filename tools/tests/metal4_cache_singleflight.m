/* CPU-only concurrency control for the production cache; no GPU is created. */
#include "limen_metal4_cache.h"
#include <assert.h>
#include <pthread.h>

@interface FakeCompiler : NSObject {
@public
   NSLock *lock;
   NSUInteger calls;
   BOOL failNext;
}
- (id)newBinaryFunctionWithDescriptor:(id)descriptor compilerTaskOptions:(id)options error:(NSError **)error;
@end

@interface FakeSerializer : NSObject {
@public
   unsigned calls;
   BOOL succeed;
}
- (BOOL)serializeAsArchiveAndFlushToURL:(NSURL *)url error:(NSError **)error;
@end
@implementation FakeSerializer
- (BOOL)serializeAsArchiveAndFlushToURL:(NSURL *)url error:(NSError **)error
{
   (void)error;
   calls++;
   return succeed && [[@"captured-binaries" dataUsingEncoding:NSUTF8StringEncoding] writeToURL:url atomically:NO];
}
@end

@interface RetryCache : LimenMetal4Cache {
@public
   BOOL failSync, failRename, failUse;
}
@end
@implementation RetryCache
- (BOOL)recordUsePath:(NSString *)path date:(NSDate *)date
{
   return !failUse && [super recordUsePath:path date:date];
}
- (BOOL)syncPath:(NSString *)path
{
   if (failSync && [path hasSuffix:@".stage"]) return NO;
   return [super syncPath:path];
}
- (BOOL)publishPath:(NSString *)stage to:(NSString *)path error:(NSError **)error
{
   if (failRename) return NO;
   return [super publishPath:stage to:path error:error];
}
@end

@implementation FakeCompiler
- (id)init
{
   if ((self = [super init])) lock = [[NSLock alloc] init];
   return self;
}
- (id)newBinaryFunctionWithDescriptor:(id)descriptor compilerTaskOptions:(id)options error:(NSError **)error
{
   (void)descriptor; (void)options; (void)error;
   [lock lock]; calls++;
   BOOL fail = failNext; failNext = NO;
   [lock unlock];
   usleep(100);
   return fail ? nil : [[NSObject alloc] init];
}
- (void)dealloc { [lock release]; [super dealloc]; }
@end

static void *request_functions(void *opaque)
{
   @autoreleasepool {
      for (unsigned i = 0; i < 2048; i++) {
         NSString *key = [NSString stringWithFormat:@"%064u", i];
         id function = limen_metal4_binary_keyed((id)opaque, nil, key, NULL);
         assert(function); [function release];
      }
   }
   return NULL;
}

int main(void)
{
   @autoreleasepool {
      assert([limen_metal4_source_key(@"abc") isEqualToString:@"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"]);
      FakeCompiler *compiler = [[[FakeCompiler alloc] init] autorelease];
      LimenMetal4Cache *cache = [[[LimenMetal4Cache alloc] init] autorelease];
      cache->gate = [[NSCondition alloc] init];
      cache->binaryFunctions = [[NSCache alloc] init];
      assert(cache->binaryFunctions.countLimit == 0);
      cache->pendingFunctions = [[NSMutableSet alloc] init];
      cache->pendingBodyKeys = [[NSMutableSet alloc] init];
      cache->timing = getenv("LIMEN_KK_CACHE_TIMING") != NULL;
      cache->requestLogging = getenv("LIMEN_KK_CACHE_LOG") != NULL;
      objc_setAssociatedObject(compiler, &limen_metal4_cache_key, cache, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
      compiler->failNext = YES;
      assert(!limen_metal4_binary_keyed((id)compiler, nil, @"failure-retry", NULL));
      assert(cache->pendingFunctions.count == 0 && cache->active == 0);
      id retried = limen_metal4_binary_keyed((id)compiler, nil, @"failure-retry", NULL);
      assert(retried); [retried release];
      pthread_t threads[16];
      for (unsigned i = 0; i < 16; i++) assert(!pthread_create(&threads[i], NULL, request_functions, compiler));
      for (unsigned i = 0; i < 16; i++) assert(!pthread_join(threads[i], NULL));
      assert(compiler->calls == 2050);
      request_functions(compiler);
      assert(compiler->calls == 2050 && cache->misses == 2049);
      cache->checkpoint = cache->flushing = YES;
      id ready = limen_metal4_binary_keyed((id)compiler, nil, @"failure-retry", NULL);
      assert(ready && cache->active == 0);
      [ready release];
      cache->checkpoint = cache->flushing = NO;
      assert(cache->pendingFunctions.count == 0 && cache->active == 0);
      char temporary[] = "/tmp/limen-metal-checkpoint-XXXXXX";
      assert(mkdtemp(temporary));
      LimenMetal4Cache *blocked = [[[LimenMetal4Cache alloc] init] autorelease];
      blocked->directory = [[NSString stringWithUTF8String:temporary] retain];
      FakeSerializer *serializer = [[FakeSerializer alloc] init];
      blocked->serializer = (id)serializer;
      blocked->pendingBodyKeys = [[NSMutableSet alloc] init];
      blocked->pendingPipelineKeys = [[NSMutableSet alloc] init];
      blocked->misses = 512; blocked->flushing = blocked->backgroundSave = YES;
      NSString *path = [blocked->directory stringByAppendingPathComponent:@".lock"];
      int held = open(path.fileSystemRepresentation, O_CREAT|O_RDWR|O_CLOEXEC, 0600);
      assert(held >= 0 && !flock(held, LOCK_EX));
      double started = limen_metal4_clock();
      [blocked flushStorage];
      assert(limen_metal4_clock()-started < 0.5);
      assert(blocked->misses == 512 && serializer->calls == 0);
      close(held);
      blocked->flushing = blocked->backgroundSave = NO;
      [blocked flush];
      assert(serializer->calls == 1 && blocked->misses == 512);
      [blocked flush];
      assert(serializer->calls == 2 && blocked->misses == 512);
      blocked->misses = 0;
      blocked->gate = [[NSCondition alloc] init];
      blocked->pendingUses = [[NSMutableDictionary alloc] init];
      blocked->diskBudget = 300;
      for (unsigned i = 0; i < 300; i++) {
         NSString *name = [NSString stringWithFormat:@"%04u.metalarc", i];
         [@"x" writeToFile:[blocked->directory stringByAppendingPathComponent:name]
              atomically:YES encoding:NSUTF8StringEncoding error:NULL];
      }
      NSString *hot = [blocked->directory stringByAppendingPathComponent:@"0000.metalarc"];
      [blocked touchPath:hot];
      [blocked flush];
      assert(limen_metal4_archive_names(blocked->directory).count == 300);
      blocked->diskBudget = 2;
      [blocked touchPath:hot];
      [blocked flush];
      assert(limen_metal4_archive_names(blocked->directory).count == 2);
      assert([[NSFileManager defaultManager] fileExistsAtPath:hot]);
      assert(![[NSFileManager defaultManager] fileExistsAtPath:
         [blocked->directory stringByAppendingPathComponent:@"0001.metalarc"]]);
      [[NSFileManager defaultManager] removeItemAtPath:blocked->directory error:NULL];
      char retryDirectory[] = "/tmp/limen-metal-retry-XXXXXX";
      assert(mkdtemp(retryDirectory));
      RetryCache *retry = [[[RetryCache alloc] init] autorelease];
      retry->directory = [[NSString stringWithUTF8String:retryDirectory] retain];
      retry->gate = [[NSCondition alloc] init];
      retry->pendingBodyKeys = [[NSMutableSet alloc] initWithArray:@[@"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]];
      retry->pendingPipelineKeys = [[NSMutableSet alloc] init];
      retry->diskBudget = 1024 * 1024;
      FakeSerializer *successful = [[[FakeSerializer alloc] init] autorelease];
      successful->succeed = YES;
      retry->serializer = (id)[successful retain];
      retry->misses = 1; retry->failSync = YES;
      [retry flush];
      assert(successful->calls == 1 && retry->misses == 0 && retry->retryStages);
      NSString *staged = nil;
      for (NSString *name in [[NSFileManager defaultManager] contentsOfDirectoryAtPath:retry->directory error:NULL])
         if ([name hasSuffix:@".stage"]) staged = [retry->directory stringByAppendingPathComponent:name];
      assert(staged && [[NSString stringWithContentsOfFile:staged encoding:NSUTF8StringEncoding error:NULL] isEqualToString:@"captured-binaries"]);
      NSString *published = [staged stringByDeletingPathExtension];
      NSString *bodyIndexPath = [published stringByAppendingString:@".body-keys.json"];
      assert([[NSFileManager defaultManager] fileExistsAtPath:bodyIndexPath]);
      NSArray *persistedKeys = [NSJSONSerialization JSONObjectWithData:[NSData dataWithContentsOfFile:bodyIndexPath] options:0 error:NULL];
      assert([persistedKeys isEqualToArray:@[@"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]]);
      retry->failSync = NO; retry->failRename = YES;
      [retry flush];
      assert(successful->calls == 1 && retry->retryStages);
      assert([[NSFileManager defaultManager] fileExistsAtPath:staged]);
      /* A new worker publishes the saved bytes and selectors without asking
       * the already-drained serializer to produce them a second time.
       */
      RetryCache *next = [[[RetryCache alloc] init] autorelease];
      next->directory = [retry->directory retain];
      next->gate = [[NSCondition alloc] init];
      next->serializer = (id)[successful retain];
      next->diskBudget = retry->diskBudget; next->retryStages = YES;
      next->failSync = YES; next->diskBudget = 1;
      [next flush];
      assert([[NSFileManager defaultManager] fileExistsAtPath:staged]);
      assert([[NSFileManager defaultManager] fileExistsAtPath:bodyIndexPath]);
      next->failSync = NO; next->diskBudget = retry->diskBudget;
      [next flush];
      assert(successful->calls == 1 && !next->retryStages);
      assert(![[NSFileManager defaultManager] fileExistsAtPath:staged]);
      assert([[NSString stringWithContentsOfFile:published encoding:NSUTF8StringEncoding error:NULL] isEqualToString:@"captured-binaries"]);
      assert([[NSFileManager defaultManager] fileExistsAtPath:bodyIndexPath]);
      next->pendingUses = [[NSMutableDictionary alloc] init];
      [next touchPath:published]; next->failUse = YES;
      [next flush];
      assert(next->pendingUses.count == 1);
      next->failUse = NO;
      [next flush];
      assert(next->pendingUses.count == 0);
      [[NSFileManager defaultManager] removeItemAtPath:retry->directory error:NULL];
      puts("METAL4_SINGLEFLIGHT_PASS:threads=16:unique=2048:requests=34816:compiles=2048:retry=1");
      puts("METAL4_CHECKPOINT_LOCK_PASS:periodic-deferred=1:serializer-preserved=1:final-attempt=1");
      puts("METAL4_BUDGET_PASS:segments=300:count-cap=0:hit-lru=1:byte-budget=1");
      puts("METAL4_DIRTY_RETRY_PASS:serialize-no=2:fsync-failure=1:rename-failure=1:fresh-worker-publish=1:serializer-calls=1:bytes-and-selectors=1");
      puts("METAL4_METADATA_RETRY_PASS:recency=1:foreign-stage-budget-safe=1");
   }
}
