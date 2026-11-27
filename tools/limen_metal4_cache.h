/* SPDX-License-Identifier: MIT
 * Local KK bridge helper. Exact source libraries can be reused in memory;
 * archive hits alone do not prove zero source compiler-service work.
 * Async task admission additions: Assisted-by: LLM.
 */
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <objc/runtime.h>
#include <CommonCrypto/CommonDigest.h>
#include <sys/file.h>
#include <fcntl.h>
#include <unistd.h>
#include <time.h>
#include <pthread.h>
#include <errno.h>
#include <assert.h>
#include <pthread/qos.h>
#include <mach/mach.h>
#include <mach/thread_info.h>

static inline void limen_metal4_log_qos(const char *kind)
{
   const char *enabled = getenv("LIMEN_KK_COMPILE_QOS");
   if (!enabled || strcmp(enabled, "1")) return;
   thread_extended_info_data_t info = {0};
   mach_msg_type_number_t count = THREAD_EXTENDED_INFO_COUNT;
   thread_t port = pthread_mach_thread_np(pthread_self());
   kern_return_t status = thread_info(port, THREAD_EXTENDED_INFO,
                                     (thread_info_t)&info, &count);
   uint64_t thread = 0;
   pthread_threadid_np(NULL, &thread);
   fprintf(stderr, "LIMEN_COMPILE_QOS:phase=metal-call kind=%s pid=%d thread=%llu assigned=%u current_priority=%d base_priority=%d mach_status=%d\n",
      kind, getpid(), (unsigned long long)thread, qos_class_self(),
      info.pth_curpri, info.pth_priority, status);
}

static const uint64_t limen_metal4_default_budget = 4ull * 1024 * 1024 * 1024;

static inline uint64_t limen_metal4_archive_bytes(NSString *path)
{
   uint64_t bytes = 0;
   for (NSString *suffix in @[@"", @".body-keys.json", @".pipeline-keys.json", @".used"]) {
      NSDictionary *attrs = [[NSFileManager defaultManager] attributesOfItemAtPath:
         [path stringByAppendingString:suffix] error:NULL];
      uint64_t size = [attrs[NSFileSize] unsignedLongLongValue];
      if (size > UINT64_MAX - bytes) return UINT64_MAX;
      bytes += size;
   }
   return bytes;
}

static inline NSArray *limen_metal4_archive_names(NSString *directory)
{
   NSFileManager *fm = [NSFileManager defaultManager];
   NSMutableDictionary *dates = [NSMutableDictionary dictionary];
   for (NSString *name in [fm contentsOfDirectoryAtPath:directory error:NULL]) {
      if (![name hasSuffix:@".metalarc"]) continue;
      NSString *path = [directory stringByAppendingPathComponent:name];
      NSDictionary *attrs = [fm attributesOfItemAtPath:path error:NULL];
      if (![attrs[NSFileType] isEqual:NSFileTypeRegular]) continue;
      NSDictionary *used = [fm attributesOfItemAtPath:[path stringByAppendingString:@".used"] error:NULL];
      dates[name] = used[NSFileModificationDate] ?: attrs[NSFileModificationDate] ?: [NSDate distantPast];
   }
   return [[dates allKeys] sortedArrayUsingComparator:^NSComparisonResult(NSString *a, NSString *b) {
      NSComparisonResult order = [dates[b] compare:dates[a]];
      return order == NSOrderedSame ? [b compare:a] : order;
   }];
}

static inline double limen_metal4_clock(void)
{
   struct timespec now;
   clock_gettime(CLOCK_MONOTONIC, &now);
   return now.tv_sec + now.tv_nsec / 1e9;
}

/* One admission gate per shared MTL4Compiler, never one compiler per worker.
 * The native task wait stays on a pipeline worker; the render thread only
 * waits when it actually needs that pipeline. App-wide admission is separate
 * from this per-process Metal-device ceiling. */
@interface LimenMetal4Tasks : NSObject {
@public
   NSCondition *condition;
   NSUInteger active, limit;
   BOOL asynchronous;
}
@end

@implementation LimenMetal4Tasks
- (instancetype)init {
   self = [super init];
   if (self) condition = [NSCondition new];
   return self;
}
- (void)dealloc {
   [condition release];
   [super dealloc];
}
@end

static char limen_metal4_tasks_key;

static inline LimenMetal4Tasks *limen_metal4_tasks(id<MTL4Compiler> compiler)
{
   @synchronized (compiler) {
      LimenMetal4Tasks *tasks = objc_getAssociatedObject(compiler, &limen_metal4_tasks_key);
      if (!tasks) {
         tasks = [[LimenMetal4Tasks new] autorelease];
         const char *mode = getenv("LIMEN_KK_METAL_ASYNC");
         tasks->asynchronous = mode && !strcmp(mode, "1");
         /* macOS 27.0.1: an async task on a compiler with a pipeline data set
          * serializer crashes Metal's request encoder (MTLHashKey::getHashTools
          * in MTLCompilerFunctionRequest::serializedRequest). The synchronous
          * calls are unaffected. This wrapper waits for every task, so the
          * synchronous call loses no concurrency. */
         BOOL serialized = [(id)compiler respondsToSelector:@selector(pipelineDataSetSerializer)] &&
            compiler.pipelineDataSetSerializer != nil;
         if (tasks->asynchronous && serialized) {
            tasks->asynchronous = NO;
            fprintf(stderr, "LIMEN_METAL_TASKS:async-refused=1 reason=pipeline-data-set-serializer\n");
         }
         const char *value = getenv("LIMEN_KK_METAL_INFLIGHT");
         char *end = NULL;
         unsigned long requested = value ? strtoul(value, &end, 10) : 0;
         if (value && (!*value || *end || requested > 64)) requested = 0;
         tasks->limit = requested;
         if (!tasks->limit && tasks->asynchronous)
            tasks->limit = MAX((NSUInteger)1,
               MIN((NSUInteger)64, compiler.device.maximumConcurrentCompilationTaskCount));
         objc_setAssociatedObject(compiler, &limen_metal4_tasks_key, tasks,
                                  OBJC_ASSOCIATION_RETAIN_NONATOMIC);
         fprintf(stderr, "LIMEN_METAL_TASKS:async=%d limit=%lu\n",
                 tasks->asynchronous, (unsigned long)tasks->limit);
      }
      return tasks;
   }
}

static inline void limen_metal4_task_enter(LimenMetal4Tasks *tasks)
{
   if (!tasks->limit) return;
   [tasks->condition lock];
   while (tasks->active >= tasks->limit) [tasks->condition wait];
   tasks->active++;
   [tasks->condition unlock];
}

static inline void limen_metal4_task_leave(LimenMetal4Tasks *tasks)
{
   if (!tasks->limit) return;
   [tasks->condition lock];
   assert(tasks->active);
   tasks->active--;
   [tasks->condition signal];
   [tasks->condition unlock];
}

/* waitUntilCompleted waits for Metal's task; the condition also publishes the
 * completion handler's retained result/error before this stack frame leaves. */
static inline void limen_metal4_task_wait(id<MTL4CompilerTask> task,
                                        NSCondition *ready, BOOL *completed)
{
   if (!task) return;
   [task waitUntilCompleted];
   [ready lock];
   while (!*completed) [ready wait];
   [ready unlock];
   [task release];
}

static inline id<MTLComputePipelineState>
limen_metal4_compute_task(id<MTL4Compiler> compiler, MTL4ComputePipelineDescriptor *desc,
                          NSError **error)
{
   LimenMetal4Tasks *tasks = limen_metal4_tasks(compiler);
   limen_metal4_task_enter(tasks);
   limen_metal4_log_qos("compute");
   id<MTLComputePipelineState> result;
   if (!tasks->asynchronous) {
      result = [compiler newComputePipelineStateWithDescriptor:desc
                         compilerTaskOptions:nil error:error];
   } else {
      NSCondition *ready = [NSCondition new];
      __block BOOL completed = NO;
      __block id<MTLComputePipelineState> pipeline = nil;
      __block NSError *failure = nil;
      id<MTL4CompilerTask> task = [compiler newComputePipelineStateWithDescriptor:desc
         compilerTaskOptions:nil completionHandler:^(id<MTLComputePipelineState> p, NSError *e) {
            [ready lock];
            pipeline = [p retain]; failure = [e retain]; completed = YES;
            [ready signal]; [ready unlock];
         }];
      limen_metal4_task_wait(task, ready, &completed);
      [ready release];
      if (error) *error = [failure autorelease]; else [failure release];
      result = pipeline;
   }
   limen_metal4_task_leave(tasks);
   return result;
}

static inline id<MTLRenderPipelineState>
limen_metal4_render_task(id<MTL4Compiler> compiler, MTL4PipelineDescriptor *desc,
                        MTL4RenderPipelineDynamicLinkingDescriptor *link, NSError **error)
{
   LimenMetal4Tasks *tasks = limen_metal4_tasks(compiler);
   limen_metal4_task_enter(tasks);
   limen_metal4_log_qos("render");
   id<MTLRenderPipelineState> result;
   if (!tasks->asynchronous) {
      result = link ?
         [compiler newRenderPipelineStateWithDescriptor:desc dynamicLinkingDescriptor:link
                      compilerTaskOptions:nil error:error] :
         [compiler newRenderPipelineStateWithDescriptor:desc compilerTaskOptions:nil error:error];
   } else {
      NSCondition *ready = [NSCondition new];
      __block BOOL completed = NO;
      __block id<MTLRenderPipelineState> pipeline = nil;
      __block NSError *failure = nil;
      MTLNewRenderPipelineStateCompletionHandler done = ^(id<MTLRenderPipelineState> p, NSError *e) {
         [ready lock];
         pipeline = [p retain]; failure = [e retain]; completed = YES;
         [ready signal]; [ready unlock];
      };
      id<MTL4CompilerTask> task = link ?
         [compiler newRenderPipelineStateWithDescriptor:desc dynamicLinkingDescriptor:link
                      compilerTaskOptions:nil completionHandler:done] :
         [compiler newRenderPipelineStateWithDescriptor:desc compilerTaskOptions:nil completionHandler:done];
      limen_metal4_task_wait(task, ready, &completed);
      [ready release];
      if (error) *error = [failure autorelease]; else [failure release];
      result = pipeline;
   }
   limen_metal4_task_leave(tasks);
   return result;
}

static char limen_metal4_archive_path_key;
static char limen_metal4_library_source_key;
static char limen_metal4_binary_source_key;

/* Callers include source, compile options and function specialization in the
 * identity. SHA-256 avoids returning the wrong binary on a short-hash collision.
 */
static inline NSString *limen_metal4_source_key(NSString *identity)
{
   NSData *data = [identity dataUsingEncoding:NSUTF8StringEncoding];
   if (data.length > UINT32_MAX)
      return nil;
   unsigned char digest[CC_SHA256_DIGEST_LENGTH];
   CC_SHA256(data.bytes, (CC_LONG)data.length, digest);
   static const char digits[] = "0123456789abcdef";
   char key[CC_SHA256_DIGEST_LENGTH * 2 + 1];
   for (unsigned i = 0; i < sizeof(digest); i++) {
      key[i*2] = digits[digest[i] >> 4];
      key[i*2+1] = digits[digest[i] & 15];
   }
   key[sizeof(key)-1] = 0;
   return [NSString stringWithUTF8String:key];
}

static inline NSString *limen_metal4_library_key(NSString *source, MTLLanguageVersion version,
                                                MTLMathMode math, MTLMathFloatingPointFunctions fp)
{
   NSString *identity = [NSString stringWithFormat:@"%@:%lu:%lu:%lu:%@",
      NSProcessInfo.processInfo.operatingSystemVersionString,
      (unsigned long)version, (unsigned long)math, (unsigned long)fp, source];
   return limen_metal4_source_key(identity);
}

static inline void limen_metal4_tag_library(id<MTLLibrary> library, NSString *source,
                                           MTLCompileOptions *options)
{
   if (!library) return;
   objc_setAssociatedObject(library, &limen_metal4_library_source_key,
      limen_metal4_library_key(source, options.languageVersion, options.mathMode,
         options.mathFloatingPointFunctions), OBJC_ASSOCIATION_COPY_NONATOMIC);
}

@interface LimenMetal4Cache : NSObject {
@public
   NSString *directory;
   id<MTLDevice> device;
   id<MTL4PipelineDataSetSerializer> serializer;
   NSArray<id<MTL4Archive>> *archives;
   uint64_t misses;
   NSCondition *gate;
   NSUInteger active;
   BOOL checkpoint;
   BOOL flushing;
   NSCache *binaryFunctions;
   NSMutableDictionary *archiveBodyKeys;
   NSMutableSet *pendingBodyKeys;
   NSMutableDictionary *archivePipelineKeys;
   NSMutableSet *pendingPipelineKeys;
   NSMutableDictionary *bodyIndex;
   NSMutableDictionary *pipelineIndex;
   NSArray *unindexedPipelines;
   NSMutableSet *pendingFunctions;
   double lastCheckpoint;
   BOOL pendingUnindexedPipelines;
   BOOL timing;
   BOOL requestLogging;
   uint64_t diskBudget;
   NSMutableDictionary *pendingUses;
   BOOL retryStages;
   BOOL checkpointWorkerRunning, finalizing, backgroundSave;
   double lastRequest, idleSeconds;
   double syncMilliseconds;
   NSCache *sourceLibraries;
   NSMutableSet *pendingLibraries;
   uint64_t sourceRequests, sourceHits, sourceCalls, sourceCoalesced;
   uint64_t sourceTotalNs, sourceHitNs, sourceMetalNs;
}
- (id)initWithDevice:(id<MTLDevice>)dev descriptor:(MTL4CompilerDescriptor *)desc;
- (void)begin;
- (void)end:(BOOL)miss;
- (void)flush;
- (void)flushStorage;
- (void)checkpointWorker:(id)unused;
- (void)reindex;
- (void)touchPath:(NSString *)path;
- (BOOL)syncPath:(NSString *)path;
- (BOOL)publishPath:(NSString *)stage to:(NSString *)path error:(NSError **)error;
- (NSArray *)publishStages;
- (BOOL)recordUsePath:(NSString *)path date:(NSDate *)date;
@end

#include "limen_metal4_capture.h"

static inline void limen_metal4_source_log(LimenMetal4Cache *cache, NSString *key,
   NSString *source, const char *phase, double started, int success);
#include "limen_metal4_source_disk.h"
@implementation LimenMetal4Cache
- (id)initWithDevice:(id<MTLDevice>)dev descriptor:(MTL4CompilerDescriptor *)desc
{
   if (!(self = [super init]))
      return nil;
   device = [dev retain];
   gate = [[NSCondition alloc] init];
   lastCheckpoint = limen_metal4_clock();
   lastRequest = lastCheckpoint;
   idleSeconds = 5;
   const char *trace = getenv("LIMEN_KK_CACHE_TIMING");
   timing = trace && strcmp(trace, "0");
   const char *requests = getenv("LIMEN_KK_CACHE_LOG");
   requestLogging = requests && strcmp(requests, "0");
   diskBudget = limen_metal4_default_budget;
   const char *budget = getenv("LIMEN_KK_METAL_CACHE_MB");
   if (budget) {
      char *end = NULL;
      errno = 0;
      unsigned long long mib = strtoull(budget, &end, 10);
      if (errno || !*budget || *budget == '-' || *end || !mib || mib > UINT64_MAX / (1024ull*1024)) {
         fprintf(stderr, "LIMEN_METAL_CACHE:disabled:invalid-byte-budget\n");
         return self;
      }
      diskBudget = mib * 1024ull * 1024;
   }
   const char *override = getenv("LIMEN_KK_METAL_CACHE_DIR");
   if (override && !strcmp(override, "0"))
      return self;
   NSString *root = override ? [NSString stringWithUTF8String:override] :
      [NSHomeDirectory() stringByAppendingPathComponent:@"Library/Caches/Limen/Shaders/v1/metal4"];
   if (![root isAbsolutePath])
      return self;
   /* registryID belongs to the I/O registry lifetime, not a persistent cache
    * identity. Names/architecture survive worker, bundle and host restarts;
    * Metal still validates each archive against the actual device/OS.
    */
   NSString *identity = [NSString stringWithFormat:@"%@:%@", dev.name, dev.architecture.name];
   uint64_t identityHash = 14695981039346656037ull;
   for (const unsigned char *p = (const unsigned char *)identity.UTF8String; *p; p++)
      identityHash = (identityHash ^ *p) * 1099511628211ull;
   directory = [[root stringByAppendingPathComponent:
      [NSString stringWithFormat:@"device-%016llx", (unsigned long long)identityHash]] retain];
   NSError *error = nil;
   if (![[NSFileManager defaultManager] createDirectoryAtPath:directory
      withIntermediateDirectories:YES attributes:@{NSFilePosixPermissions:@0700} error:&error]) {
      fprintf(stderr, "LIMEN_METAL_CACHE:disabled:create-directory:%s\n", error.localizedDescription.UTF8String);
      [directory release]; directory = nil;
      return self;
   }
   NSMutableArray *loaded = [NSMutableArray array];
   int recoveryLock = open([directory stringByAppendingPathComponent:@".lock"].fileSystemRepresentation,
      O_RDWR|O_CREAT|O_NOFOLLOW|O_CLOEXEC, 0600);
   if (recoveryLock >= 0 && !flock(recoveryLock, LOCK_EX|LOCK_NB))
      [self publishStages];
   else
      for (NSString *name in [[NSFileManager defaultManager] contentsOfDirectoryAtPath:directory error:NULL])
         if ([name hasSuffix:@".metalarc.stage"]) retryStages = YES;
   if (recoveryLock >= 0) close(recoveryLock);
   uint64_t loadedBytes = 0;
   NSArray *names = limen_metal4_archive_names(directory);
   for (NSString *name in names) {
      NSString *path = [directory stringByAppendingPathComponent:name];
      NSDictionary *attrs = [[NSFileManager defaultManager] attributesOfItemAtPath:path error:NULL];
      uint64_t size = limen_metal4_archive_bytes(path);
      if (![attrs[NSFileType] isEqual:NSFileTypeRegular] || size > diskBudget - loadedBytes)
         continue;
      id<MTL4Archive> archive = [dev newArchiveWithURL:[NSURL fileURLWithPath:path] error:&error];
      if (archive) {
         objc_setAssociatedObject(archive, &limen_metal4_archive_path_key, path, OBJC_ASSOCIATION_COPY_NONATOMIC);
         [loaded addObject:archive];
         loadedBytes += size;
         [archive release];
      } else {
         fprintf(stderr, "LIMEN_METAL_CACHE:archive-rejected:%s\n", error.localizedDescription.UTF8String);
      }
   }
   archives = [[[loaded reverseObjectEnumerator] allObjects] copy];
   binaryFunctions = [[NSCache alloc] init];
   sourceLibraries = [[NSCache alloc] init];
   pendingLibraries = [[NSMutableSet alloc] init];
   archiveBodyKeys = [[NSMutableDictionary alloc] init];
   pendingBodyKeys = [[NSMutableSet alloc] init];
   archivePipelineKeys = [[NSMutableDictionary alloc] init];
   pendingPipelineKeys = [[NSMutableSet alloc] init];
   pendingFunctions = [[NSMutableSet alloc] init];
   pendingUses = [[NSMutableDictionary alloc] init];
   /* Keyed callers never probe archives without an index. AGX throws for
    * some missing binary entries instead of returning an ordinary miss.
    * Old unindexed archives remain available for PSOs and unkeyed controls.
    */
   for (id<MTL4Archive> archive in archives) {
      /* Archives and file names were loaded in the same sorted order, except
       * rejected entries. Recover the URL through a parallel association set
       * below rather than depending on their array positions.
       */
      NSString *path = objc_getAssociatedObject(archive, &limen_metal4_archive_path_key);
      for (unsigned kind = 0; kind < 2; kind++) {
         NSString *indexPath = [path stringByAppendingString:kind ? @".pipeline-keys.json" : @".body-keys.json"];
         NSDictionary *attrs = [[NSFileManager defaultManager] attributesOfItemAtPath:indexPath error:NULL];
         if ([attrs[NSFileSize] unsignedLongLongValue] > diskBudget)
            continue;
         NSData *data = [NSData dataWithContentsOfFile:indexPath];
         id keys = data ? [NSJSONSerialization JSONObjectWithData:data options:0 error:NULL] : nil;
         if (![keys isKindOfClass:[NSArray class]])
            continue;
         NSMutableSet *valid = [NSMutableSet set];
         for (id key in keys)
            if ([key isKindOfClass:[NSString class]] && [key length] == 64)
               [valid addObject:key];
         (kind ? archivePipelineKeys : archiveBodyKeys)[[NSValue valueWithNonretainedObject:archive]] = valid;
      }
   }
   [self reindex];
   MTL4PipelineDataSetSerializerDescriptor *config = [[[MTL4PipelineDataSetSerializerDescriptor alloc] init] autorelease];
   config.configuration = MTL4PipelineDataSetSerializerConfigurationCaptureBinaries;
   serializer = [dev newPipelineDataSetSerializerWithDescriptor:config];
   desc.pipelineDataSetSerializer = serializer;
   limen_metal4_capture_open(self);
   fprintf(stderr, "LIMEN_METAL_CACHE:loaded=%zu:bytes=%llu:budget=%llu:path=%s\n",
      (size_t)archives.count, (unsigned long long)loadedBytes, (unsigned long long)diskBudget, directory.UTF8String);
   return self;
}
- (void)touchPath:(NSString *)path
{
   if (!path) return;
   [gate lock];
   pendingUses[path] = [NSDate date];
   [gate unlock];
}
- (BOOL)syncPath:(NSString *)path
{
   double started = limen_metal4_clock();
   int fd = open(path.fileSystemRepresentation, O_RDONLY|O_NOFOLLOW|O_CLOEXEC);
   BOOL success = fd >= 0 && fsync(fd) == 0;
   if (fd >= 0) close(fd);
   syncMilliseconds += (limen_metal4_clock()-started)*1000;
   return success;
}
- (BOOL)recordUsePath:(NSString *)path date:(NSDate *)date
{
   NSFileManager *fm = [NSFileManager defaultManager];
   NSString *used = [path stringByAppendingString:@".used"];
   if (![fm fileExistsAtPath:used] && ![[NSData data] writeToFile:used atomically:YES]) return NO;
   return [fm setAttributes:@{NSFileModificationDate:date} ofItemAtPath:used error:NULL];
}
- (BOOL)publishPath:(NSString *)stage to:(NSString *)path error:(NSError **)error
{
   return [[NSFileManager defaultManager] moveItemAtPath:stage toPath:path error:error];
}
- (NSArray *)publishStages
{
   NSFileManager *fm = [NSFileManager defaultManager];
   NSMutableArray *published = [NSMutableArray array];
   retryStages = NO;
   for (NSString *name in [fm contentsOfDirectoryAtPath:directory error:NULL]) {
      if (![name hasSuffix:@".metalarc.stage"]) continue;
      NSString *stage = [directory stringByAppendingPathComponent:name];
      NSDictionary *attrs = [fm attributesOfItemAtPath:stage error:NULL];
      if (![attrs[NSFileType] isEqual:NSFileTypeRegular]) continue;
      NSString *path = [stage stringByDeletingPathExtension];
      NSError *error = nil;
      if ([self syncPath:stage] && [self publishPath:stage to:path error:&error])
         [published addObject:path];
      else {
         retryStages = YES;
         fprintf(stderr, "LIMEN_METAL_CACHE:stage-retained:path=%s%s%s\n", stage.UTF8String,
            error ? ":error=" : "", error ? error.localizedDescription.UTF8String : "");
      }
   }
   return published;
}
- (void)reindex
{
   [bodyIndex release]; bodyIndex = [[NSMutableDictionary alloc] init];
   [pipelineIndex release]; pipelineIndex = [[NSMutableDictionary alloc] init];
   NSMutableArray *legacy = [NSMutableArray array];
   for (id archive in [archives reverseObjectEnumerator]) {
      NSValue *identity = [NSValue valueWithNonretainedObject:archive];
      if (!archivePipelineKeys[identity]) [legacy addObject:archive];
      for (unsigned kind = 0; kind < 2; kind++) {
         NSDictionary *keys = kind ? archivePipelineKeys : archiveBodyKeys;
         NSMutableDictionary *index = kind ? pipelineIndex : bodyIndex;
         for (NSString *key in keys[identity]) {
            if (!index[key]) index[key] = [NSMutableArray array];
            [index[key] addObject:archive];
         }
      }
   }
   [unindexedPipelines release]; unindexedPipelines = [legacy copy];
}
- (void)begin
{
   [gate lock];
   while (flushing || finalizing)
      [gate wait];
   active++;
   lastRequest = limen_metal4_clock();
   [gate broadcast];
   [gate unlock];
}
- (void)end:(BOOL)miss
{
   [gate lock];
   if (miss) misses++;
   active--;
   lastRequest = limen_metal4_clock();
   if (!finalizing && !checkpointWorkerRunning && serializer &&
       (misses || pendingUses.count || retryStages)) {
      checkpoint = checkpointWorkerRunning = YES;
      [NSThread detachNewThreadSelector:@selector(checkpointWorker:) toTarget:self withObject:nil];
   }
   [gate broadcast];
   [gate unlock];
}
- (void)checkpointWorker:(id)unused
{
   (void)unused;
   @autoreleasepool {
      [NSThread currentThread].name = @"Limen Metal cache checkpoint";
      [NSThread currentThread].qualityOfService = NSQualityOfServiceUtility;
      [gate lock];
      for (;;) {
         while (checkpoint && !finalizing) {
            double now = limen_metal4_clock();
            double remaining = misses >= 128 ? 0 : 15-(now-lastCheckpoint);
            if (remaining <= 0) {
               /* Stop new admission before draining active calls. Continuous
                * compilation must not starve a crash-loss checkpoint. */
               flushing = YES;
               [gate broadcast];
               while (active && !finalizing) [gate wait];
               break;
            } else {
               NSDate *deadline = [[NSDate alloc] initWithTimeIntervalSinceNow:remaining];
               [gate waitUntilDate:deadline];
               [deadline release];
            }
         }
         BOOL save = checkpoint && !finalizing;
         if (save) flushing = backgroundSave = YES;
         [gate unlock];
         if (save) {
            @autoreleasepool {
               [self flushStorage];
            }
         }
         [gate lock];
         /* Bound retries even when storage retains dirty work, returns early,
          * or asks for a shorter retry after lock/publication failure. Count
          * from completion so a slow failed save cannot monopolize the worker.
          * Final release cancels this wait and still drains immediately.
          */
         if (save) lastCheckpoint = limen_metal4_clock();
         flushing = backgroundSave = NO;
         if (!save || finalizing || !(misses || retryStages || pendingUses.count)) break;
         [gate broadcast];
      }
      checkpoint = checkpointWorkerRunning = NO;
      [gate broadcast];
      [gate unlock];
   }
}
- (void)flush
{
   /* Final release cancels the idle wait, joins a running save and then drains
    * anything still dirty. The serializer is never used with active creates.
    */
   [gate lock];
   while (finalizing) [gate wait];
   finalizing = YES;
   checkpoint = NO;
   [gate broadcast];
   while (checkpointWorkerRunning || flushing || active) [gate wait];
   flushing = YES;
   [gate unlock];
   [self flushStorage];
   [gate lock];
   flushing = finalizing = NO;
   [gate broadcast];
   [gate unlock];
}
- (void)flushStorage
{
   if (!directory || !serializer)
      return;
   [gate lock];
   BOOL work = misses || pendingUses.count || retryStages;
   [gate unlock];
   if (!work) return;
   double started = limen_metal4_clock();
   lastCheckpoint = started;
   NSString *lockPath = [directory stringByAppendingPathComponent:@".lock"];
   int lock = open(lockPath.fileSystemRepresentation, O_RDWR|O_CREAT|O_NOFOLLOW|O_CLOEXEC, 0600);
   if (lock < 0)
      return;
   if (flock(lock, LOCK_EX | (backgroundSave ? LOCK_NB : 0))) {
      int failure = errno;
      if (backgroundSave && (failure == EWOULDBLOCK || failure == EAGAIN)) {
         /* Keep the serializer's binaries. The idle worker retries after its
          * cooldown without blocking compiler requests on another worker's I/O.
          */
         lastCheckpoint = started - 59;
         fprintf(stderr, "LIMEN_METAL_CACHE:checkpoint-deferred:reason=another-worker:misses=%llu\n",
            (unsigned long long)misses);
      }
      close(lock); return;
   }
   NSError *error = nil;
   NSFileManager *fm = [NSFileManager defaultManager];
   syncMilliseconds = 0;
   [gate lock];
   NSDictionary *uses = [[pendingUses copy] autorelease];
   [pendingUses removeAllObjects];
   [gate unlock];
   for (NSString *path in uses) {
      if (![fm fileExistsAtPath:path]) continue;
      if (![self recordUsePath:path date:uses[path]]) {
         [gate lock];
         if (!pendingUses[path] || [pendingUses[path] compare:uses[path]] == NSOrderedAscending)
            pendingUses[path] = uses[path];
         [gate unlock];
         fprintf(stderr, "LIMEN_METAL_CACHE:recency-deferred:path=%s\n", path.UTF8String);
      }
   }
   double recencyEnded = limen_metal4_clock();
   double indexMilliseconds = 0, serializeMilliseconds = 0;
   uint64_t capturedMisses = misses;
   BOOL captured = capturedMisses != 0;
   NSString *savedPath = nil;
   NSSet *bodyKeys = [[pendingBodyKeys copy] autorelease];
   NSSet *pipelineKeys = [[pendingPipelineKeys copy] autorelease];
   BOOL unindexed = pendingUnindexedPipelines;
   uint64_t bytes = 0;
   if (captured) {
      NSString *final = [directory stringByAppendingPathComponent:
         [NSString stringWithFormat:@"%020llu-%@.metalarc", (unsigned long long)(NSDate.date.timeIntervalSince1970*1000000), NSUUID.UUID.UUIDString]];
      NSString *stage = [final stringByAppendingString:@".stage"];
      NSString *bodyPath = [final stringByAppendingString:@".body-keys.json"];
      NSString *pipelinePath = [final stringByAppendingString:@".pipeline-keys.json"];
      NSData *index = [NSJSONSerialization dataWithJSONObject:
         [[bodyKeys allObjects] sortedArrayUsingSelector:@selector(compare:)] options:0 error:NULL];
      NSData *pipelineData = [NSJSONSerialization dataWithJSONObject:
         [[pipelineKeys allObjects] sortedArrayUsingSelector:@selector(compare:)] options:0 error:NULL];
      /* Persist selectors before draining Metal's serializer. A staged binary
       * can then survive an I/O failure and be published by the next worker.
       */
      BOOL indexed = [index writeToFile:bodyPath options:NSDataWritingAtomic error:&error] && [self syncPath:bodyPath];
      if (!unindexed)
         indexed = indexed && [pipelineData writeToFile:pipelinePath options:NSDataWritingAtomic error:&error] && [self syncPath:pipelinePath];
      double serializationStarted = limen_metal4_clock();
      indexMilliseconds = (serializationStarted-recencyEnded)*1000;
      BOOL serialized = indexed && [serializer serializeAsArchiveAndFlushToURL:[NSURL fileURLWithPath:stage] error:&error];
      serializeMilliseconds = (limen_metal4_clock()-serializationStarted)*1000;
      bytes = [[fm attributesOfItemAtPath:stage error:NULL][NSFileSize] unsignedLongLongValue];
      if (serialized && bytes) limen_metal4_capture_script(self);
      if (serialized && bytes) {
         savedPath = final;
         retryStages = YES;
         misses = 0;
         [pendingBodyKeys removeAllObjects];
         [pendingPipelineKeys removeAllObjects];
         pendingUnindexedPipelines = NO;
      } else {
         /* NO is not a completed capture. Keep dirty state for another
          * attempt; any partial artifact is diagnostic, never indexed.
          */
         if ([fm fileExistsAtPath:stage])
            [fm moveItemAtPath:stage toPath:[stage stringByAppendingString:@"failed"] error:NULL];
         [fm removeItemAtPath:bodyPath error:NULL];
         [fm removeItemAtPath:pipelinePath error:NULL];
         fprintf(stderr, "LIMEN_METAL_CACHE:capture-deferred:misses=%llu\n", (unsigned long long)misses);
      }
   }
   double publicationStarted = limen_metal4_clock();
   NSArray *published = [self publishStages];
   for (NSString *final in published) {
      id<MTL4Archive> archive = [device newArchiveWithURL:[NSURL fileURLWithPath:final] error:&error];
      if (archive) {
         objc_setAssociatedObject(archive, &limen_metal4_archive_path_key, final, OBJC_ASSOCIATION_COPY_NONATOMIC);
         NSSet *publishedBodyKeys = nil;
         for (unsigned kind = 0; kind < 2; kind++) {
            NSData *data = [NSData dataWithContentsOfFile:[final stringByAppendingString:kind ? @".pipeline-keys.json" : @".body-keys.json"]];
            id keys = data ? [NSJSONSerialization JSONObjectWithData:data options:0 error:NULL] : nil;
            if (![keys isKindOfClass:[NSArray class]]) continue;
            NSMutableSet *valid = [NSMutableSet set];
            for (id key in keys)
               if ([key isKindOfClass:[NSString class]] && [key length] == 64) [valid addObject:key];
            (kind ? archivePipelineKeys : archiveBodyKeys)[[NSValue valueWithNonretainedObject:archive]] = valid;
            if (!kind) publishedBodyKeys = valid;
         }
         for (NSString *key in publishedBodyKeys) {
            id function = [binaryFunctions objectForKey:key];
            if (function)
               objc_setAssociatedObject(function, &limen_metal4_archive_path_key, final, OBJC_ASSOCIATION_COPY);
         }
         NSMutableArray *next = [NSMutableArray arrayWithArray:archives ?: @[]];
         [next addObject:archive];
         [archive release];
         [archives release]; archives = [next copy];
      }
   }
   /* Segments avoid overwriting another worker's binaries. Eviction bounds
    * storage across upgrades; Metal validates archive/device compatibility.
    */
   double pruningStarted = limen_metal4_clock();
   limen_metal4_source_disk_prune(self);
   NSArray *names = limen_metal4_archive_names(directory);
   uint64_t total = 0;
   uint64_t archiveBudget = diskBudget - (limen_metal4_capture_tree_bytes([directory stringByAppendingPathComponent:@"source-libraries-v2"]) ? limen_metal4_source_disk_budget(self) : 0);
   for (NSString *name in names) {
      NSString *path = [directory stringByAppendingPathComponent:name];
      uint64_t size = limen_metal4_archive_bytes(path);
      if (size > archiveBudget - total) {
         [fm removeItemAtPath:path error:NULL];
         [fm removeItemAtPath:[path stringByAppendingString:@".body-keys.json"] error:NULL];
         [fm removeItemAtPath:[path stringByAppendingString:@".pipeline-keys.json"] error:NULL];
         [fm removeItemAtPath:[path stringByAppendingString:@".used"] error:NULL];
      } else total += size;
   }
   NSMutableArray *retained = [NSMutableArray array];
   for (id archive in archives) {
      NSString *path = objc_getAssociatedObject(archive, &limen_metal4_archive_path_key);
      if ([fm fileExistsAtPath:path]) [retained addObject:archive];
      else {
         [archiveBodyKeys removeObjectForKey:[NSValue valueWithNonretainedObject:archive]];
         [archivePipelineKeys removeObjectForKey:[NSValue valueWithNonretainedObject:archive]];
      }
   }
   [archives release]; archives = [retained copy];
   [self reindex];
   BOOL saved = savedPath && [fm fileExistsAtPath:savedPath];
   fprintf(stderr, "LIMEN_METAL_CACHE:store:saved=%d:bytes=%llu:retained=%llu:misses=%llu:dirty=%llu:captured=%d:published=%zu:staged-pending=%d:uses=%zu:background=%d:index-ms=%.3f:serialize-ms=%.3f:publish-ms=%.3f:prune-ms=%.3f:sync-ms=%.3f:duration-ms=%.3f%s%s\n",
      saved, (unsigned long long)bytes, (unsigned long long)total,
      (unsigned long long)capturedMisses, (unsigned long long)misses,
      captured, (size_t)published.count, retryStages, (size_t)uses.count,
      backgroundSave, indexMilliseconds, serializeMilliseconds,
      (pruningStarted-publicationStarted)*1000, (limen_metal4_clock()-pruningStarted)*1000,
      syncMilliseconds,
      (limen_metal4_clock() - started) * 1000,
      error ? ":error=" : "", error ? error.localizedDescription.UTF8String : "");
   uint64_t requests = __atomic_load_n(&sourceRequests, __ATOMIC_RELAXED);
   limen_metal4_source_disk_report(self);
   if (requests)
      fprintf(stderr, "LIMEN_METAL_SOURCE_CACHE:requests=%llu:memory-hits=%llu:metal-calls=%llu:coalesced=%llu:request-ms=%.3f:memory-ms=%.3f:metal-ms=%.3f\n",
         (unsigned long long)requests,
         (unsigned long long)__atomic_load_n(&sourceHits, __ATOMIC_RELAXED),
         (unsigned long long)__atomic_load_n(&sourceCalls, __ATOMIC_RELAXED),
         (unsigned long long)__atomic_load_n(&sourceCoalesced, __ATOMIC_RELAXED),
         __atomic_load_n(&sourceTotalNs, __ATOMIC_RELAXED)/1e6,
         __atomic_load_n(&sourceHitNs, __ATOMIC_RELAXED)/1e6,
         __atomic_load_n(&sourceMetalNs, __ATOMIC_RELAXED)/1e6);
   [gate lock];
   lastCheckpoint = limen_metal4_clock() - ((misses || retryStages || pendingUses.count) ? 59 : 0);
   [gate unlock];
   close(lock);
}
- (void)dealloc
{
   [directory release]; [device release]; [serializer release]; [archives release]; [gate release];
   [binaryFunctions release]; [archiveBodyKeys release]; [pendingBodyKeys release];
   [archivePipelineKeys release]; [pendingPipelineKeys release]; [bodyIndex release];
   [pipelineIndex release]; [unindexedPipelines release]; [pendingFunctions release];
   [pendingUses release];
   [sourceLibraries release]; [pendingLibraries release];
   [super dealloc];
}
@end

static char limen_metal4_cache_key;
static inline LimenMetal4Cache *limen_metal4_cache(id<MTL4Compiler> compiler)
{
   return objc_getAssociatedObject(compiler, &limen_metal4_cache_key);
}

struct limen_metal4_operation {
   double start, entered, lookup, prepared;
   NSUInteger probes;
   BOOL gated;
   char state_key[65];
};

static inline struct limen_metal4_operation limen_metal4_begin(LimenMetal4Cache *cache)
{
   struct limen_metal4_operation op = {0};
   if (cache && cache->timing) op.start = limen_metal4_clock();
   [cache begin];
   op.gated = YES;
   if (op.start) op.entered = limen_metal4_clock();
   return op;
}

static inline void limen_metal4_end(LimenMetal4Cache *cache, BOOL miss,
   const char *kind, const char *reuse, struct limen_metal4_operation op)
{
   double finished = op.start ? limen_metal4_clock() : 0;
   if (op.gated) [cache end:miss];
   if (!op.start) return;
   double ended = limen_metal4_clock();
   uint64_t thread = 0;
   pthread_threadid_np(NULL, &thread);
   fprintf(stderr, "LIMEN_METAL_CACHE_TIMING:kind=%s:worker=%u:thread=%llu:reuse=%s:probes=%zu:prepare-ms=%.6f:gate-ms=%.6f:lookup-ms=%.6f:create-ms=%.6f:checkpoint-ms=%.6f:total-ms=%.6f:state-key=%s\n",
      kind, (unsigned)getpid(), (unsigned long long)thread, reuse, (size_t)op.probes,
      op.prepared ? (op.prepared-op.start)*1000 : 0,
      (op.entered-(op.prepared ?: op.start))*1000, ((op.lookup ?: finished)-op.entered)*1000,
      op.lookup ? (finished-op.lookup)*1000 : 0, (ended-finished)*1000, (ended-op.start)*1000,
      op.state_key[0] ? op.state_key : "unavailable");
}

static inline void limen_metal4_source_finished(LimenMetal4Cache *cache, double started, BOOL hit)
{
   if (!cache) return;
   uint64_t ns = (uint64_t)((limen_metal4_clock()-started)*1e9);
   __atomic_fetch_add(&cache->sourceTotalNs, ns, __ATOMIC_RELAXED);
   if (hit) __atomic_fetch_add(&cache->sourceHitNs, ns, __ATOMIC_RELAXED);
}

static inline void limen_metal4_source_log(LimenMetal4Cache *cache, NSString *key,
   NSString *source, const char *phase, double started, int success)
{
   if (!cache || !cache->requestLogging) return;
   uint64_t thread = 0;
   pthread_threadid_np(NULL, &thread);
   fprintf(stderr, "LIMEN_METAL_SOURCE_REQUEST:phase=%s:worker=%u:thread=%llu:key=%s:source-bytes=%zu:elapsed-ms=%.6f:success=%d\n",
      phase, (unsigned)getpid(), (unsigned long long)thread, key ? key.UTF8String : "none",
      (size_t)[source lengthOfBytesUsingEncoding:NSUTF8StringEncoding],
      (limen_metal4_clock()-started)*1000, success);
}

/* This entry point constructs only the bridge's three supported options.
 * Its identity is exactly the existing archive source key, calculated once.
 */
static inline id<MTLLibrary>
limen_metal4_library(id<MTL4Compiler> compiler, NSString *source, MTLLanguageVersion version,
                    MTLMathMode math, MTLMathFloatingPointFunctions fp, NSError **error)
{
   LimenMetal4Cache *cache = limen_metal4_cache(compiler);
   double requestStarted = limen_metal4_clock();
   double started = cache && cache->timing ? requestStarted : 0;
   NSString *key = limen_metal4_library_key(source, version, math, fp);
   double prepared = started ? limen_metal4_clock() : 0;
   BOOL keyed = cache && cache->sourceLibraries && key;
   if (cache) __atomic_fetch_add(&cache->sourceRequests, 1, __ATOMIC_RELAXED);
   if (keyed) {
      id<MTLLibrary> cached = [[cache->sourceLibraries objectForKey:key] retain];
      if (cached) {
         __atomic_fetch_add(&cache->sourceHits, 1, __ATOMIC_RELAXED);
         struct limen_metal4_operation fast = {.start=started, .entered=prepared, .prepared=prepared};
         limen_metal4_source_log(cache, key, source, "memory", requestStarted, 1);
         limen_metal4_end(cache, NO, "source", "memory", fast);
         limen_metal4_source_finished(cache, requestStarted, YES);
         return cached;
      }
   }
   struct limen_metal4_operation op = limen_metal4_begin(cache);
   if (started) { op.start = started; op.prepared = prepared; }
   if (keyed) {
      [cache->gate lock];
      if ([cache->pendingLibraries containsObject:key])
         __atomic_fetch_add(&cache->sourceCoalesced, 1, __ATOMIC_RELAXED);
      while ([cache->pendingLibraries containsObject:key]) [cache->gate wait];
      id<MTLLibrary> cached = [[cache->sourceLibraries objectForKey:key] retain];
      if (cached) {
         [cache->gate unlock];
         __atomic_fetch_add(&cache->sourceHits, 1, __ATOMIC_RELAXED);
         limen_metal4_source_log(cache, key, source, "memory", requestStarted, 1);
         limen_metal4_end(cache, NO, "source", "memory", op);
         limen_metal4_source_finished(cache, requestStarted, YES);
         return cached;
      }
      [cache->pendingLibraries addObject:key];
      [cache->gate unlock];
   }
   MTLCompileOptions *options = [[[MTLCompileOptions alloc] init] autorelease];
   options.languageVersion = version;
   options.mathMode = math;
   options.mathFloatingPointFunctions = fp;
   MTL4LibraryDescriptor *desc = [[[MTL4LibraryDescriptor alloc] init] autorelease];
   desc.source = source; desc.options = options;
   if (op.start) op.lookup = limen_metal4_clock();
   double metalStarted = limen_metal4_clock();
   limen_metal4_log_qos("source");
   BOOL diskHit = NO;
   id<MTLLibrary> library = limen_metal4_source_disk_library(cache, key, compiler, desc, error, &diskHit);
   library = limen_metal4_capture_source(cache, library);
   if (library)
      objc_setAssociatedObject(library, &limen_metal4_library_source_key, key, OBJC_ASSOCIATION_COPY_NONATOMIC);
   if (keyed) {
      [cache->gate lock];
      if (library) [cache->sourceLibraries setObject:library forKey:key];
      [cache->pendingLibraries removeObject:key];
      [cache->gate broadcast]; [cache->gate unlock];
   }
   limen_metal4_source_log(cache, key, source, diskHit ? "disk" : "end", metalStarted, library != nil);
   limen_metal4_end(cache, NO, "source", diskHit ? "disk" : "request", op);
   limen_metal4_source_finished(cache, requestStarted, NO);
   return library;
}

/* This is a candidate-archive selector, not a pipeline identity. Metal still
 * checks the complete descriptor (including linking and render state).
 */
static inline NSString *limen_metal4_function_selector(MTL4FunctionDescriptor *descriptor)
{
   if (!descriptor) return @"none";
   if (![descriptor isKindOfClass:[MTL4LibraryFunctionDescriptor class]]) return nil;
   MTL4LibraryFunctionDescriptor *function = (MTL4LibraryFunctionDescriptor *)descriptor;
   NSString *source = objc_getAssociatedObject(function.library, &limen_metal4_library_source_key);
   return source ? [NSString stringWithFormat:@"%@:%@", source, function.name] : nil;
}

static inline NSArray *limen_metal4_candidates(LimenMetal4Cache *cache, NSString *key)
{
   if (!cache) return nil;
   if (!key) return cache->archives;
   if (!cache->unindexedPipelines.count) return cache->pipelineIndex[key];
   return [(cache->pipelineIndex[key] ?: @[]) arrayByAddingObjectsFromArray:cache->unindexedPipelines ?: @[]];
}

static inline void limen_metal4_record_pipeline(LimenMetal4Cache *cache, NSString *key)
{
   if (!cache) return;
   [cache->gate lock];
   if (key) [cache->pendingPipelineKeys addObject:key];
   else cache->pendingUnindexedPipelines = YES;
   [cache->gate unlock];
}

#include "limen_metal4_flexible.h"

static inline id<MTLComputePipelineState>
limen_metal4_compute(id<MTL4Compiler> compiler, MTL4ComputePipelineDescriptor *desc, NSError **error)
{
   LimenMetal4Cache *cache = limen_metal4_cache(compiler);
   struct limen_metal4_operation op = limen_metal4_begin(cache);
   NSString *selector = limen_metal4_function_selector(desc.computeFunctionDescriptor);
   NSString *key = selector ? limen_metal4_source_key([@"compute:" stringByAppendingString:selector]) : nil;
   if (op.start && selector) {
      NSString *state = limen_metal4_source_key([NSString stringWithFormat:@"compute:%@:%lu",
         selector, (unsigned long)desc.maxTotalThreadsPerThreadgroup]);
      snprintf(op.state_key, sizeof(op.state_key), "%s", state.UTF8String);
   }
   for (id<MTL4Archive> archive in limen_metal4_candidates(cache, key)) {
      op.probes++;
      id<MTLComputePipelineState> pipeline = [archive newComputePipelineStateWithDescriptor:desc error:NULL];
      if (pipeline) {
         [cache touchPath:objc_getAssociatedObject(archive, &limen_metal4_archive_path_key)];
         if (cache && cache->requestLogging)
            fprintf(stderr, "LIMEN_METAL_CACHE:kind=compute:archive-hit=1:pipeline-compile-required=0\n");
         limen_metal4_end(cache, NO, "compute", "archive", op);
         return pipeline;
      }
   }
   if (cache && cache->requestLogging)
      fprintf(stderr, "LIMEN_METAL_CACHE:kind=compute:archive-hit=0:pipeline-compile-required=1:previously-seen=%d\n", cache->archives.count > 0);
   if (op.start) op.lookup = limen_metal4_clock();
   limen_metal4_capture_pipeline(cache, desc);
   id<MTLComputePipelineState> pipeline = limen_metal4_compute_task(compiler, desc, error);
   if (pipeline) limen_metal4_record_pipeline(cache, key);
   limen_metal4_end(cache, pipeline != nil, "compute", "miss", op);
   return pipeline;
}

static inline id<MTLRenderPipelineState>
limen_metal4_render_linked(id<MTL4Compiler> compiler, MTL4PipelineDescriptor *desc,
                         MTL4RenderPipelineDynamicLinkingDescriptor *link, NSError **error)
{
   LimenMetal4Cache *cache = limen_metal4_cache(compiler);
   struct limen_metal4_operation op = limen_metal4_begin(cache);
   NSString *vertex = nil, *fragment = nil;
   if ([desc isKindOfClass:[MTL4RenderPipelineDescriptor class]]) {
      vertex = limen_metal4_function_selector(((MTL4RenderPipelineDescriptor *)desc).vertexFunctionDescriptor);
      fragment = limen_metal4_function_selector(((MTL4RenderPipelineDescriptor *)desc).fragmentFunctionDescriptor);
   }
   NSMutableString *identity = vertex && fragment ? [NSMutableString stringWithFormat:@"render:%@:%@", vertex, fragment] : nil;
   if (identity && link) {
      for (id function in [(link.vertexLinkingDescriptor.binaryLinkedFunctions ?: @[])
         arrayByAddingObjectsFromArray:link.fragmentLinkingDescriptor.binaryLinkedFunctions ?: @[]]) {
         NSString *body = objc_getAssociatedObject(function, &limen_metal4_binary_source_key);
         if (!body) { identity = nil; break; }
         [identity appendFormat:@":%@", body];
      }
   }
   NSString *key = identity ? limen_metal4_source_key(identity) : nil;
   if (op.start && identity && [desc isKindOfClass:[MTL4RenderPipelineDescriptor class]]) {
      MTL4RenderPipelineDescriptor *render = (MTL4RenderPipelineDescriptor *)desc;
      /* This diagnostic includes every fixed descriptor field assigned by KK's
       * bridge, plus all function selectors. It does not change the archive's
       * broad lookup key. Unknown function identities stay unclassified. */
      NSMutableString *state = [identity mutableCopy];
      [state appendFormat:@":topology=%lu:samples=%lu:raster=%d:amplification=%lu",
         (unsigned long)render.inputPrimitiveTopology, (unsigned long)render.rasterSampleCount,
         render.rasterizationEnabled, (unsigned long)render.maxVertexAmplificationCount];
      for (unsigned i = 0; i < 8; ++i)
         [state appendFormat:@":color%u=%lu", i, (unsigned long)render.colorAttachments[i].pixelFormat];
      BOOL known = YES;
      unsigned stage = 0;
      for (id functions in @[(render.vertexStaticLinkingDescriptor.functionDescriptors ?: @[]),
                             (render.fragmentStaticLinkingDescriptor.functionDescriptors ?: @[])]) {
         [state appendFormat:@":static%u", stage++];
         for (id function in functions) {
            NSString *helper = limen_metal4_function_selector(function);
            if (!helper) { known = NO; break; }
            [state appendFormat:@":%@", helper];
         }
      }
      if (known) snprintf(op.state_key, sizeof(op.state_key), "%s",
         limen_metal4_source_key(state).UTF8String);
   }
   for (id<MTL4Archive> archive in limen_metal4_candidates(cache, key)) {
      op.probes++;
      id<MTLRenderPipelineState> pipeline = link ?
         [archive newRenderPipelineStateWithDescriptor:desc dynamicLinkingDescriptor:link error:NULL] :
         [archive newRenderPipelineStateWithDescriptor:desc error:NULL];
      if (pipeline) {
         [cache touchPath:objc_getAssociatedObject(archive, &limen_metal4_archive_path_key)];
         if (cache && cache->requestLogging)
            fprintf(stderr, "LIMEN_METAL_CACHE:kind=render:archive-hit=1:pipeline-compile-required=0\n");
         limen_metal4_end(cache, NO, "render", "archive", op);
         return pipeline;
      }
   }
   if (cache && cache->requestLogging)
      fprintf(stderr, "LIMEN_METAL_CACHE:kind=render:archive-hit=0:pipeline-compile-required=1:previously-seen=%d\n", cache->archives.count > 0);
   if (op.start) op.lookup = limen_metal4_clock();
   limen_metal4_capture_pipeline(cache, desc);
   BOOL flexible = NO;
   id<MTLRenderPipelineState> pipeline = limen_flexible_render(compiler, desc, link, key, error, &flexible);
   if (!flexible) pipeline = limen_metal4_render_task(compiler, desc, link, error);
   if (pipeline) limen_metal4_record_pipeline(cache, key);
   limen_metal4_end(cache, pipeline != nil, "render", "miss", op);
   return pipeline;
}

static inline id<MTLRenderPipelineState>
limen_metal4_render(id<MTL4Compiler> compiler, MTL4PipelineDescriptor *desc, NSError **error)
{
   return limen_metal4_render_linked(compiler, desc, nil, error);
}

static inline id<MTL4BinaryFunction>
limen_metal4_binary_keyed(id<MTL4Compiler> compiler, MTL4BinaryFunctionDescriptor *desc,
                        NSString *key, NSError **error)
{
   LimenMetal4Cache *cache = limen_metal4_cache(compiler);
   if (cache && key) {
      struct limen_metal4_operation fast = {0};
      if (cache->timing) fast.start = fast.entered = limen_metal4_clock();
      id<MTL4BinaryFunction> cached = [[cache->binaryFunctions objectForKey:key] retain];
      if (cached) {
         [cache touchPath:objc_getAssociatedObject(cached, &limen_metal4_archive_path_key)];
         if (cache->requestLogging)
            fprintf(stderr, "LIMEN_METAL_CACHE:kind=binary-function:memory-hit=1:binary-compile-required=0\n");
         limen_metal4_end(cache, NO, "binary", "memory", fast);
         return cached;
      }
   }
   struct limen_metal4_operation op = limen_metal4_begin(cache);
   if (cache && key) {
      [cache->gate lock];
      while ([cache->pendingFunctions containsObject:key]) [cache->gate wait];
      id<MTL4BinaryFunction> cached = [[cache->binaryFunctions objectForKey:key] retain];
      if (cached) {
         [cache->gate unlock];
         [cache touchPath:objc_getAssociatedObject(cached, &limen_metal4_archive_path_key)];
         if (cache->requestLogging)
            fprintf(stderr, "LIMEN_METAL_CACHE:kind=binary-function:memory-hit=1:binary-compile-required=0\n");
         limen_metal4_end(cache, NO, "binary", "memory", op);
         return cached;
      }
      [cache->pendingFunctions addObject:key];
      [cache->gate unlock];
   }
   NSArray *candidates = cache ? (key ? cache->bodyIndex[key] : cache->archives) : nil;
   for (id<MTL4Archive> archive in candidates) {
      op.probes++;
      id<MTL4BinaryFunction> function = nil;
      @try {
         function = [archive newBinaryFunctionWithDescriptor:desc error:NULL];
      } @catch (NSException *exception) {
         fprintf(stderr, "LIMEN_METAL_CACHE:binary-archive-exception=%s:reason=%s\n",
                 exception.name.UTF8String, exception.reason.UTF8String);
      }
      if (function) {
         if (key) {
            objc_setAssociatedObject(function, &limen_metal4_binary_source_key, key, OBJC_ASSOCIATION_COPY_NONATOMIC);
            objc_setAssociatedObject(function, &limen_metal4_archive_path_key,
               objc_getAssociatedObject(archive, &limen_metal4_archive_path_key), OBJC_ASSOCIATION_COPY);
            [cache->gate lock];
            [cache->binaryFunctions setObject:function forKey:key];
            [cache->pendingFunctions removeObject:key];
            [cache->gate broadcast]; [cache->gate unlock];
         }
         [cache touchPath:objc_getAssociatedObject(archive, &limen_metal4_archive_path_key)];
         if (cache && cache->requestLogging)
            fprintf(stderr, "LIMEN_METAL_CACHE:kind=binary-function:archive-hit=1:binary-compile-required=0\n");
         limen_metal4_end(cache, NO, "binary", "archive", op);
         return function;
      }
   }
   if (cache && cache->requestLogging)
      fprintf(stderr, "LIMEN_METAL_CACHE:kind=binary-function:archive-hit=0:binary-compile-required=1:previously-seen=%d\n",
              cache->archives.count > 0);
   if (op.start) op.lookup = limen_metal4_clock();
   limen_metal4_capture_binary(cache, desc);
   id<MTL4BinaryFunction> function = [compiler newBinaryFunctionWithDescriptor:desc compilerTaskOptions:nil error:error];
   if (cache && key) {
      [cache->gate lock];
      if (function) {
         objc_setAssociatedObject(function, &limen_metal4_binary_source_key, key, OBJC_ASSOCIATION_COPY_NONATOMIC);
         [cache->binaryFunctions setObject:function forKey:key];
         [cache->pendingBodyKeys addObject:key];
      }
      [cache->pendingFunctions removeObject:key];
      [cache->gate broadcast];
      [cache->gate unlock];
   }
   limen_metal4_end(cache, function != nil, "binary", "miss", op);
   return function;
}

static inline id<MTL4BinaryFunction>
limen_metal4_binary(id<MTL4Compiler> compiler, MTL4BinaryFunctionDescriptor *desc, NSError **error)
{
   NSString *key = nil;
   if ([desc.functionDescriptor isKindOfClass:[MTL4LibraryFunctionDescriptor class]]) {
      MTL4LibraryFunctionDescriptor *fn = (MTL4LibraryFunctionDescriptor *)desc.functionDescriptor;
      NSString *source = objc_getAssociatedObject(fn.library, &limen_metal4_library_source_key);
      if (source)
         key = limen_metal4_source_key([NSString stringWithFormat:@"%@:%@:%@:%lu",
            source, fn.name, desc.name, (unsigned long)desc.options]);
   }
   return limen_metal4_binary_keyed(compiler, desc, key, error);
}
