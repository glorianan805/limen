/* SPDX-License-Identifier: MIT. Assisted-by: LLM.
 * Local, disposable MSL -> AIR cache. MTLLibrary's serializeToURL:error:
 * selector is NOT declared in the public SDK. This is the same guarded
 * runtime capability used by input capture, not a public Metal API promise.
 * No Xcode/toolchain process is used. Failure always recompiles the source.
 */
#pragma once
#include <sys/stat.h>

static char limen_metal4_source_disk_key;
static const uint64_t limen_metal4_source_file_limit = 64ull * 1024 * 1024;

static inline NSString *limen_metal4_source_disk_namespace(NSString *codegen, NSString *os)
{
   return limen_metal4_source_key([NSString stringWithFormat:@"source-libraries-v2:%@:%@", codegen, os]);
}

@interface LimenMetal4SourceDisk : NSObject {
@public
   NSString *directory;
   uint64_t hits, misses, rejected, stores, failures, loadNs;
}
@end
@implementation LimenMetal4SourceDisk
- (void)dealloc { [directory release]; [super dealloc]; }
@end

static inline LimenMetal4SourceDisk *limen_metal4_source_disk(LimenMetal4Cache *cache)
{
   if (!cache || !cache->directory) return nil;
   @synchronized(cache) {
      LimenMetal4SourceDisk *disk = objc_getAssociatedObject(cache, &limen_metal4_source_disk_key);
      if (disk) return disk;
      disk = [[[LimenMetal4SourceDisk alloc] init] autorelease];
      /* Source/options bind the library contents, codegen binds its consumers,
       * and the OS build binds Apple's compiler. GPU name/architecture live in
       * the enclosing device directory. Unidentified builds don't persist. */
#ifdef LIMEN_KK_CODEGEN_ID
#define LIMEN_SOURCE_STRINGIFY_(x) #x
#define LIMEN_SOURCE_STRINGIFY(x) LIMEN_SOURCE_STRINGIFY_(x)
      const char codegen[] = LIMEN_SOURCE_STRINGIFY(LIMEN_KK_CODEGEN_ID);
      _Static_assert(sizeof(codegen) == 65, "codegen SHA-256 required");
      {
         NSString *identity = limen_metal4_source_disk_namespace(
            [NSString stringWithUTF8String:codegen], NSProcessInfo.processInfo.operatingSystemVersionString);
         disk->directory = [[[cache->directory stringByAppendingPathComponent:@"source-libraries-v2"]
            stringByAppendingPathComponent:identity] retain];
         if (![[NSFileManager defaultManager] createDirectoryAtPath:disk->directory
            withIntermediateDirectories:YES attributes:@{NSFilePosixPermissions:@0700} error:NULL]) {
            [disk->directory release]; disk->directory = nil;
         }
      }
#undef LIMEN_SOURCE_STRINGIFY
#undef LIMEN_SOURCE_STRINGIFY_
#endif
      objc_setAssociatedObject(cache, &limen_metal4_source_disk_key, disk, OBJC_ASSOCIATION_RETAIN);
      return disk;
   }
}

/* All source-library generations share at most 1/4 of the existing device
 * budget (max 1 GiB). The archive pruner reserves that share below; app-wide
 * storage cleanup also sees these ordinary files. Serialized payloads carry
 * their SHA-256 in the first 32 bytes; reject truncation/corruption before Metal.
 * A source/options SHA names each file. Atomic rename publishes a whole record.
 */
static inline uint64_t limen_metal4_source_disk_budget(LimenMetal4Cache *cache)
{
   return MIN(cache->diskBudget / 4, 1024ull * 1024 * 1024);
}

static inline void limen_metal4_source_disk_digest(NSString *key, const void *bytes, size_t size,
   unsigned char digest[CC_SHA256_DIGEST_LENGTH])
{
   CC_SHA256_CTX hash;
   CC_SHA256_Init(&hash);
   CC_SHA256_Update(&hash, key.UTF8String, (CC_LONG)strlen(key.UTF8String));
   CC_SHA256_Update(&hash, bytes, (CC_LONG)size);
   CC_SHA256_Final(digest, &hash);
}

static inline void limen_metal4_source_disk_prune(LimenMetal4Cache *cache)
{
   NSString *root = [cache->directory stringByAppendingPathComponent:@"source-libraries-v2"];
   if (!root) return;
   NSFileManager *fm = [NSFileManager defaultManager];
   /* v1 was keyed on signed driver bytes and is never read by this format. */
   [fm removeItemAtPath:[cache->directory stringByAppendingPathComponent:@"source-libraries-v1"] error:NULL];
   NSMutableDictionary *dates = [NSMutableDictionary dictionary];
   for (NSString *name in [fm enumeratorAtPath:root]) {
      if (![name hasSuffix:@".aircache"] && ![name hasSuffix:@".tmp"]) continue;
      NSString *path = [root stringByAppendingPathComponent:name];
      NSDictionary *attrs = [fm attributesOfItemAtPath:path error:NULL];
      if ([attrs[NSFileType] isEqual:NSFileTypeRegular])
         dates[path] = attrs[NSFileModificationDate] ?: [NSDate distantPast];
   }
   NSArray *paths = [[dates allKeys] sortedArrayUsingComparator:^NSComparisonResult(id a, id b) {
      NSComparisonResult order = [dates[b] compare:dates[a]];
      return order == NSOrderedSame ? [b compare:a] : order;
   }];
   uint64_t total = 0, budget = limen_metal4_source_disk_budget(cache);
   for (NSString *path in paths) {
      uint64_t size = [[[fm attributesOfItemAtPath:path error:NULL] objectForKey:NSFileSize] unsignedLongLongValue];
      if (size > budget - total) [fm removeItemAtPath:path error:NULL];
      else total += size;
   }
}

static inline id<MTLLibrary> limen_metal4_source_disk_library(LimenMetal4Cache *cache, NSString *key,
   id<MTL4Compiler> compiler, MTL4LibraryDescriptor *desc, NSError **error, BOOL *diskHit)
{
   *diskHit = NO;
   LimenMetal4SourceDisk *disk = key ? limen_metal4_source_disk(cache) : nil;
   NSString *path = disk && disk->directory ? [disk->directory stringByAppendingPathComponent:
      [key stringByAppendingString:@".aircache"]] : nil;
   double started = limen_metal4_clock();
   NSFileManager *fm = [NSFileManager defaultManager];
   if (path) {
      int fd = open(path.fileSystemRepresentation, O_RDONLY|O_NOFOLLOW|O_CLOEXEC);
      if (fd >= 0) {
         struct stat st;
         NSData *record = nil;
         if (!fstat(fd, &st) && S_ISREG(st.st_mode) && st.st_size > CC_SHA256_DIGEST_LENGTH &&
             (uint64_t)st.st_size <= limen_metal4_source_file_limit) {
            NSMutableData *data = [NSMutableData dataWithLength:(NSUInteger)st.st_size];
            size_t done = 0;
            while (done < data.length) {
               ssize_t n = read(fd, (char *)data.mutableBytes + done, data.length - done);
               if (n < 0 && errno == EINTR) continue;
               if (n <= 0) break;
               done += (size_t)n;
            }
            if (done == data.length) record = data;
         }
         close(fd);
         unsigned char digest[CC_SHA256_DIGEST_LENGTH];
         if (record) limen_metal4_source_disk_digest(key, (const char *)record.bytes + sizeof(digest),
            record.length - sizeof(digest), digest);
         id<MTLLibrary> library = nil;
         if (record && !memcmp(record.bytes, digest, sizeof(digest))) {
            dispatch_data_t data = dispatch_data_create((const char *)record.bytes + sizeof(digest),
               record.length - sizeof(digest), NULL, DISPATCH_DATA_DESTRUCTOR_DEFAULT);
            library = [cache->device newLibraryWithData:data error:NULL];
            dispatch_release(data);
         }
         if (library) {
            *diskHit = YES;
            __atomic_fetch_add(&disk->hits, 1, __ATOMIC_RELAXED);
            __atomic_fetch_add(&disk->loadNs, (uint64_t)((limen_metal4_clock()-started)*1e9), __ATOMIC_RELAXED);
            [fm setAttributes:@{NSFileModificationDate:[NSDate date]} ofItemAtPath:path error:NULL];
            if (cache->requestLogging) fprintf(stderr, "LIMEN_METAL_SOURCE_DISK:key=%s:hit=1:load-ms=%.3f\n", key.UTF8String, (limen_metal4_clock()-started)*1000);
            return library;
         }
         __atomic_fetch_add(&disk->rejected, 1, __ATOMIC_RELAXED);
         [fm removeItemAtPath:path error:NULL];
      }
      __atomic_fetch_add(&disk->misses, 1, __ATOMIC_RELAXED);
   }
   if (cache) __atomic_fetch_add(&cache->sourceCalls, 1, __ATOMIC_RELAXED);
   limen_metal4_source_log(cache, key, desc.source, "begin", started, -1);
   double metalStarted = limen_metal4_clock();
   id<MTLLibrary> library = [compiler newLibraryWithDescriptor:desc error:error];
   if (cache) __atomic_fetch_add(&cache->sourceMetalNs,
      (uint64_t)((limen_metal4_clock()-metalStarted)*1e9), __ATOMIC_RELAXED);
   if (!library || !path) return library;
   if (![(id)library respondsToSelector:@selector(serializeToURL:error:)]) {
      __atomic_fetch_add(&disk->failures, 1, __ATOMIC_RELAXED);
      return library;
   }
   /* Capture and this layer use the same optional selector. Never reinterpret
    * the object as MTLDynamicLibrary or alter the executable library type. */
   NSString *temporary = [disk->directory stringByAppendingPathComponent:
      [NSString stringWithFormat:@".%@.tmp", NSUUID.UUID.UUIDString]];
   BOOL serialized = [(id)library serializeToURL:[NSURL fileURLWithPath:temporary] error:NULL];
   NSDictionary *attrs = [fm attributesOfItemAtPath:temporary error:NULL];
   uint64_t size = [attrs[NSFileSize] unsignedLongLongValue];
   NSData *bytes = serialized && size && size + CC_SHA256_DIGEST_LENGTH <=
      MIN(limen_metal4_source_file_limit, limen_metal4_source_disk_budget(cache)) ?
      [NSData dataWithContentsOfFile:temporary] : nil;
   [fm removeItemAtPath:temporary error:NULL];
   BOOL saved = NO;
   if (bytes) {
      unsigned char digest[CC_SHA256_DIGEST_LENGTH];
      limen_metal4_source_disk_digest(key, bytes.bytes, bytes.length, digest);
      NSMutableData *record = [NSMutableData dataWithBytes:digest length:sizeof(digest)];
      [record appendData:bytes];
      saved = [record writeToFile:path options:NSDataWritingAtomic error:NULL];
      if (saved) [fm setAttributes:@{NSFilePosixPermissions:@0600} ofItemAtPath:path error:NULL];
   }
   __atomic_fetch_add(saved ? &disk->stores : &disk->failures, 1, __ATOMIC_RELAXED);
   /* Bound storage even if all PSOs hit and no archive checkpoint is needed. */
   limen_metal4_source_disk_prune(cache);
   return library;
}

static inline void limen_metal4_source_disk_report(LimenMetal4Cache *cache)
{
   LimenMetal4SourceDisk *disk = objc_getAssociatedObject(cache, &limen_metal4_source_disk_key);
   if (!disk) return;
   fprintf(stderr, "LIMEN_METAL_CACHE:source-disk-hits=%llu:source-disk-misses=%llu:source-disk-rejected=%llu:source-disk-stores=%llu:source-disk-failures=%llu:source-disk-load-ms=%.3f\n",
      (unsigned long long)__atomic_load_n(&disk->hits, __ATOMIC_RELAXED),
      (unsigned long long)__atomic_load_n(&disk->misses, __ATOMIC_RELAXED),
      (unsigned long long)__atomic_load_n(&disk->rejected, __ATOMIC_RELAXED),
      (unsigned long long)__atomic_load_n(&disk->stores, __ATOMIC_RELAXED),
      (unsigned long long)__atomic_load_n(&disk->failures, __ATOMIC_RELAXED),
      __atomic_load_n(&disk->loadNs, __ATOMIC_RELAXED)/1e6);
}
