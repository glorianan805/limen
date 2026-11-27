/* CPU-only scheduling checks; the real serializer is covered by GPU fixtures. */
#include "limen_metal4_cache.h"
#include <assert.h>

@interface BlockingCache : LimenMetal4Cache {
@public
   NSCondition *control;
   unsigned saves;
   BOOL allowSave;
   double saveStarted;
}
@end
@implementation BlockingCache
- (id)init
{
   if (!(self = [super init])) return nil;
   gate = [[NSCondition alloc] init];
   control = [[NSCondition alloc] init];
   serializer = (id)[[NSObject alloc] init];
   misses = 0;
   lastCheckpoint = limen_metal4_clock();
   idleSeconds = 60;
   return self;
}
- (void)flushStorage
{
   [gate lock];
   assert(!active && flushing);
   BOOL dirty = misses != 0;
   [gate unlock];
   if (!dirty) return;
   [control lock];
   saves++;
   saveStarted = limen_metal4_clock();
   [control broadcast];
   while (!allowSave) [control wait];
   [control unlock];
   [gate lock];
   misses = 0;
   lastCheckpoint = limen_metal4_clock();
   [gate unlock];
}
- (void)dealloc { [control release]; [super dealloc]; }
@end

/* Observe the real worker's next deadline without sleeping through a minute.
 * flushStorage can retain dirty work after a failed publication or lock retry.
 */
@interface CheckpointCondition : NSCondition {
@public
   unsigned checkpointWaits;
   double requestedDelay;
}
@end
@implementation CheckpointCondition
- (BOOL)waitUntilDate:(NSDate *)date
{
   if ([[NSThread currentThread].name isEqualToString:@"Limen Metal cache checkpoint"]) {
      checkpointWaits++;
      requestedDelay = date.timeIntervalSinceNow;
      [super broadcast];
   }
   return [super waitUntilDate:date];
}
@end

@interface FailedCheckpointCache : LimenMetal4Cache {
@public
   unsigned attempts;
}
@end
@implementation FailedCheckpointCache
- (id)init
{
   if (!(self = [super init])) return nil;
   gate = [[CheckpointCondition alloc] init];
   serializer = (id)[[NSObject alloc] init];
   misses = 0;
   idleSeconds = 0;
   return self;
}
- (void)flushStorage
{
   [gate lock];
   assert(!active && flushing);
   attempts++;
   if (backgroundSave) {
      /* A failed publication retains dirty data and requests an early retry. */
      misses = 1;
      lastCheckpoint = limen_metal4_clock()-59;
   } else {
      misses = 0;
   }
   [gate unlock];
}
@end

struct final_work { BlockingCache *cache; BOOL done; };
static void *finish_cache(void *opaque)
{
   struct final_work *work = opaque;
   @autoreleasepool {
      [work->cache flush];
      [work->cache->control lock];
      work->done = YES;
      [work->cache->control broadcast];
      [work->cache->control unlock];
   }
   return NULL;
}

int main(void)
{
   @autoreleasepool {
      BlockingCache *cache = [[[BlockingCache alloc] init] autorelease];
      [cache begin];
      [cache begin];
      double started = limen_metal4_clock();
      [cache end:YES];
      assert(limen_metal4_clock()-started < 0.25);
      [cache->gate lock];
      assert(cache->checkpoint && cache->checkpointWorkerRunning && !cache->flushing);
      [cache->gate unlock];
      [cache->gate lock];
      cache->lastCheckpoint = limen_metal4_clock()-16;
      [cache->gate broadcast];
      assert(cache->active == 1 && !cache->flushing);
      NSDate *drainDeadline = [NSDate dateWithTimeIntervalSinceNow:5];
      while (!cache->flushing) assert([cache->gate waitUntilDate:drainDeadline]);
      assert(cache->saves == 0 && cache->active == 1);
      [cache->gate unlock];
      [cache end:NO];
      [cache->control lock];
      NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:5];
      while (!cache->saves) assert([cache->control waitUntilDate:deadline]);
      assert(cache->saves == 1);
      [cache->control unlock];
      struct final_work work = {cache, NO};
      pthread_t final;
      assert(!pthread_create(&final, NULL, finish_cache, &work));
      [cache->gate lock];
      while (!cache->finalizing) assert([cache->gate waitUntilDate:deadline]);
      assert(cache->flushing && !cache->active);
      [cache->gate unlock];
      [cache->control lock];
      assert(!work.done);
      cache->allowSave = YES;
      [cache->control broadcast];
      [cache->control unlock];
      assert(!pthread_join(final, NULL));
      assert(work.done && cache->saves == 1 && !cache->checkpointWorkerRunning);

      BlockingCache *cancel = [[[BlockingCache alloc] init] autorelease];
      cancel->allowSave = YES;
      [cancel begin]; [cancel end:YES];
      started = limen_metal4_clock();
      [cancel flush];
      assert(limen_metal4_clock()-started < 0.25);
      assert(cancel->saves == 1 && !cancel->checkpointWorkerRunning && !cancel->checkpoint);

      BlockingCache *debounce = [[[BlockingCache alloc] init] autorelease];
      debounce->allowSave = YES;
      debounce->idleSeconds = 0.05;
      debounce->lastCheckpoint = limen_metal4_clock()-14.9;
      [debounce begin]; [debounce end:YES];
      usleep(20000);
      [debounce begin]; [debounce end:NO];
      double latest = limen_metal4_clock();
      [debounce->control lock];
      while (!debounce->saves) assert([debounce->control waitUntilDate:deadline]);
      assert(debounce->saveStarted-latest >= 0.045);
      assert(debounce->saveStarted-latest < 1);
      [debounce->control unlock];
      [debounce flush];
      FailedCheckpointCache *failed = [[[FailedCheckpointCache alloc] init] autorelease];
      [failed begin]; [failed end:YES];
      CheckpointCondition *retryGate = (CheckpointCondition *)failed->gate;
      [retryGate lock];
      deadline = [NSDate dateWithTimeIntervalSinceNow:5];
      while (!retryGate->checkpointWaits) assert([retryGate waitUntilDate:deadline]);
      assert(failed->attempts == 1 && failed->misses == 1);
      double retryDelay = retryGate->requestedDelay;
      [retryGate unlock];
      assert(retryDelay >= 14);
      started = limen_metal4_clock();
      [failed flush];
      assert(limen_metal4_clock()-started < 0.25);
      assert(failed->attempts == 2 && !failed->misses && !failed->checkpointWorkerRunning);
      printf("METAL4_RETRY_THROTTLE_PASS:attempts-before-retry=1:retry-delay=%.3f:dirty-retained=1:final-cancels-backoff=1\n", retryDelay);

      puts("METAL4_IDLE_PASS:request-never-saves=1:active-create-exclusion=1:time-bound=15:final-joins=1:final-cancels-idle=1");
   }
}
