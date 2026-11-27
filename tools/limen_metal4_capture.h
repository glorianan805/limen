/* SPDX-License-Identifier: MIT. Assisted-by: LLM.
 *
 * Opt-in capture of the inputs Apple's offline translator (metal-tt) needs to
 * rebuild this session's GPU binaries: Metal's pipelines script and every
 * Metal library the captured pipelines name. LIMEN_KK_METAL_CAPTURE=1 enables
 * it beside the archive cache, under <cache device dir>/capture/.
 *
 *   libs/<sha256>.metallib      one file per library, named by the label the
 *                               script uses for libraries created from data
 *   scripts/<session>.mtl4-json the whole session's script, rewritten after
 *                               each archive save (Metal keeps it cumulative)
 *   device.json                 device, GPU architecture and macOS version
 *
 * This only writes files. Pipelines are compiled from the same AIR either
 * way: a library created from source is replaced by the byte-identical
 * library Metal serializes for it, so the script names it by content.
 *
 * Metal constraints (macOS 27.0.1): the script must be serialized after
 * serializeAsArchiveAndFlushToURL:, and the serializer must keep the
 * CaptureBinaries configuration alone, or the archive save fails.
 */
#pragma once

#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <objc/message.h>
#import <objc/runtime.h>
#include <CommonCrypto/CommonDigest.h>
#include <unistd.h>

static char limen_metal4_capture_key;
static char limen_metal4_capture_done_key;
static const uint64_t limen_metal4_capture_budget = 1024ull * 1024 * 1024;

@interface LimenMetal4Capture : NSObject {
@public
   NSString *libraries, *script;
   uint64_t written, libraries_ns;
   BOOL full;
}
@end
@implementation LimenMetal4Capture
- (void)dealloc { [libraries release]; [script release]; [super dealloc]; }
@end

static inline uint64_t limen_metal4_capture_tree_bytes(NSString *path)
{
   uint64_t total = 0;
   NSDirectoryEnumerator *walk = [[NSFileManager defaultManager] enumeratorAtPath:path];
   for (NSString *name in walk) {
      (void)name;
      if ([walk.fileAttributes[NSFileType] isEqual:NSFileTypeRegular])
         total += [walk.fileAttributes[NSFileSize] unsignedLongLongValue];
   }
   return total;
}

static inline void limen_metal4_capture_open(LimenMetal4Cache *cache)
{
   const char *enabled = getenv("LIMEN_KK_METAL_CAPTURE");
   if (!enabled || strcmp(enabled, "1") || !cache->directory || !cache->serializer)
      return;
   NSFileManager *fm = [NSFileManager defaultManager];
   NSString *root = [cache->directory stringByAppendingPathComponent:@"capture"];
   NSString *libraries = [root stringByAppendingPathComponent:@"libs"];
   NSString *scripts = [root stringByAppendingPathComponent:@"scripts"];
   NSDictionary *mode = @{NSFilePosixPermissions:@0700};
   if (![fm createDirectoryAtPath:libraries withIntermediateDirectories:YES attributes:mode error:NULL] ||
       ![fm createDirectoryAtPath:scripts withIntermediateDirectories:YES attributes:mode error:NULL]) {
      fprintf(stderr, "LIMEN_METAL_CAPTURE:disabled=1:reason=create-directory\n");
      return;
   }
   uint64_t existing = limen_metal4_capture_tree_bytes(root);
   if (existing >= limen_metal4_capture_budget) {
      fprintf(stderr, "LIMEN_METAL_CAPTURE:disabled=1:reason=budget:bytes=%llu\n", (unsigned long long)existing);
      return;
   }
   NSDictionary *device = @{
      @"device": cache->device.name ?: @"",
      @"architecture": cache->device.architecture.name ?: @"",
      @"os": NSProcessInfo.processInfo.operatingSystemVersionString ?: @"",
   };
   NSData *json = [NSJSONSerialization dataWithJSONObject:device options:NSJSONWritingSortedKeys error:NULL];
   [json writeToFile:[root stringByAppendingPathComponent:@"device.json"] atomically:YES];
   LimenMetal4Capture *capture = [[LimenMetal4Capture alloc] init];
   capture->libraries = [libraries retain];
   capture->script = [[scripts stringByAppendingPathComponent:[NSString stringWithFormat:@"%020llu-%d-%@.mtl4-json",
      (unsigned long long)(NSDate.date.timeIntervalSince1970*1000000), getpid(), NSUUID.UUID.UUIDString]] retain];
   capture->written = existing;
   objc_setAssociatedObject(cache, &limen_metal4_capture_key, capture, OBJC_ASSOCIATION_RETAIN);
   [capture release];
   fprintf(stderr, "LIMEN_METAL_CAPTURE:enabled=1:architecture=%s:path=%s\n",
      cache->device.architecture.name.UTF8String, root.UTF8String);
}

static inline LimenMetal4Capture *limen_metal4_capture(LimenMetal4Cache *cache)
{
   return cache ? objc_getAssociatedObject(cache, &limen_metal4_capture_key) : nil;
}

static inline NSString *limen_metal4_capture_hex(const unsigned char *digest)
{
   static const char digits[] = "0123456789abcdef";
   char text[CC_SHA256_DIGEST_LENGTH * 2 + 1];
   for (unsigned i = 0; i < CC_SHA256_DIGEST_LENGTH; i++) {
      text[i*2] = digits[digest[i] >> 4];
      text[i*2+1] = digits[digest[i] & 15];
   }
   text[sizeof(text)-1] = 0;
   return [NSString stringWithUTF8String:text];
}

/* Serialize once per library object; the content name deduplicates across
 * objects, workers and sessions. Returns the bytes for a source library swap. */
static inline NSData *limen_metal4_capture_library_bytes(LimenMetal4Capture *capture, id<MTLLibrary> library)
{
   if (!capture || !library || ![(id)library respondsToSelector:@selector(serializeToURL:error:)])
      return nil;
   NSString *temporary = [capture->libraries stringByAppendingPathComponent:
      [NSString stringWithFormat:@".%@.tmp", NSUUID.UUID.UUIDString]];
   NSFileManager *fm = [NSFileManager defaultManager];
   NSData *bytes = nil;
   double started = limen_metal4_clock();
   if ([(id)library serializeToURL:[NSURL fileURLWithPath:temporary] error:NULL])
      bytes = [NSData dataWithContentsOfFile:temporary];
   if (!bytes.length || bytes.length > UINT32_MAX) {
      [fm removeItemAtPath:temporary error:NULL];
      return nil;
   }
   unsigned char digest[CC_SHA256_DIGEST_LENGTH];
   CC_SHA256(bytes.bytes, (CC_LONG)bytes.length, digest);
   NSString *final = [capture->libraries stringByAppendingPathComponent:
      [limen_metal4_capture_hex(digest) stringByAppendingString:@".metallib"]];
   if ([fm fileExistsAtPath:final] || rename(temporary.fileSystemRepresentation, final.fileSystemRepresentation))
      [fm removeItemAtPath:temporary error:NULL];
   else
      __atomic_fetch_add(&capture->written, bytes.length, __ATOMIC_RELAXED);
   __atomic_fetch_add(&capture->libraries_ns, (uint64_t)((limen_metal4_clock()-started)*1e9), __ATOMIC_RELAXED);
   return bytes;
}

static inline void limen_metal4_capture_library(LimenMetal4Capture *capture, id<MTLLibrary> library)
{
   if (!library || objc_getAssociatedObject(library, &limen_metal4_capture_done_key))
      return;
   if (__atomic_load_n(&capture->written, __ATOMIC_RELAXED) >= limen_metal4_capture_budget) {
      if (!capture->full) fprintf(stderr, "LIMEN_METAL_CAPTURE:full=1:reason=budget\n");
      capture->full = YES;
      return;
   }
   if (limen_metal4_capture_library_bytes(capture, library))
      objc_setAssociatedObject(library, &limen_metal4_capture_done_key, @YES, OBJC_ASSOCIATION_RETAIN);
}

static inline void limen_metal4_capture_function(LimenMetal4Capture *capture, id function, unsigned depth)
{
   if (!function || depth > 8) return;
   if ([function isKindOfClass:[MTL4LibraryFunctionDescriptor class]])
      limen_metal4_capture_library(capture, ((MTL4LibraryFunctionDescriptor *)function).library);
   else if ([function isKindOfClass:[MTL4SpecializedFunctionDescriptor class]])
      limen_metal4_capture_function(capture, ((MTL4SpecializedFunctionDescriptor *)function).functionDescriptor, depth + 1);
   else if ([function isKindOfClass:[MTL4StitchedFunctionDescriptor class]])
      for (id inner in ((MTL4StitchedFunctionDescriptor *)function).functionDescriptors ?: @[])
         limen_metal4_capture_function(capture, inner, depth + 1);
}

/* Covers compute, render, mesh and tile descriptors without naming each
 * class: every stage function and static-linking list Metal 4 declares. */
static inline void limen_metal4_capture_pipeline(LimenMetal4Cache *cache, id desc)
{
   LimenMetal4Capture *capture = limen_metal4_capture(cache);
   if (!capture || !desc) return;
   static NSString *const functions[] = {
      @"computeFunctionDescriptor", @"vertexFunctionDescriptor", @"fragmentFunctionDescriptor",
      @"objectFunctionDescriptor", @"meshFunctionDescriptor", @"tileFunctionDescriptor",
   };
   static NSString *const linking[] = {
      @"staticLinkingDescriptor", @"vertexStaticLinkingDescriptor", @"fragmentStaticLinkingDescriptor",
      @"objectStaticLinkingDescriptor", @"meshStaticLinkingDescriptor", @"tileStaticLinkingDescriptor",
   };
   for (unsigned i = 0; i < sizeof(functions)/sizeof(functions[0]); i++) {
      SEL selector = NSSelectorFromString(functions[i]);
      if ([desc respondsToSelector:selector])
         limen_metal4_capture_function(capture, ((id (*)(id, SEL))objc_msgSend)(desc, selector), 0);
   }
   for (unsigned i = 0; i < sizeof(linking)/sizeof(linking[0]); i++) {
      SEL selector = NSSelectorFromString(linking[i]);
      if (![desc respondsToSelector:selector]) continue;
      MTL4StaticLinkingDescriptor *link = ((id (*)(id, SEL))objc_msgSend)(desc, selector);
      for (id function in link.functionDescriptors ?: @[])
         limen_metal4_capture_function(capture, function, 0);
   }
}

static inline void limen_metal4_capture_binary(LimenMetal4Cache *cache, MTL4BinaryFunctionDescriptor *desc)
{
   LimenMetal4Capture *capture = limen_metal4_capture(cache);
   if (capture) limen_metal4_capture_function(capture, desc.functionDescriptor, 0);
}

/* The script names a library compiled from source by an opaque UUID that no
 * file can match. Hand KK the byte-identical library Metal serialized for it
 * instead; the script then names it by the SHA-256 the capture file uses. */
static inline id<MTLLibrary> limen_metal4_capture_source(LimenMetal4Cache *cache, id<MTLLibrary> library)
{
   LimenMetal4Capture *capture = limen_metal4_capture(cache);
   if (!capture || !library || capture->full) return library;
   NSData *bytes = limen_metal4_capture_library_bytes(capture, library);
   if (!bytes) return library;
   dispatch_data_t data = dispatch_data_create(bytes.bytes, bytes.length, NULL, DISPATCH_DATA_DESTRUCTOR_DEFAULT);
   id<MTLLibrary> replacement = [cache->device newLibraryWithData:data error:NULL];
   dispatch_release(data);
   if (!replacement) return library;
   replacement.label = library.label;
   objc_setAssociatedObject(replacement, &limen_metal4_capture_done_key, @YES, OBJC_ASSOCIATION_RETAIN);
   [library release];
   return replacement;
}

/* Called only after serializeAsArchiveAndFlushToURL: succeeded, with no
 * pipeline creation in flight. A failed script write never affects the cache. */
static inline void limen_metal4_capture_script(LimenMetal4Cache *cache)
{
   LimenMetal4Capture *capture = limen_metal4_capture(cache);
   if (!capture) return;
   NSError *error = nil;
   double started = limen_metal4_clock();
   NSData *script = [cache->serializer serializeAsPipelinesScriptWithError:&error];
   BOOL saved = script.length && [script writeToFile:capture->script options:NSDataWritingAtomic error:&error];
   /* script-ms runs with pipeline creation paused (inside the archive save);
    * library-ms is the running total spent on compile threads. */
   fprintf(stderr, "LIMEN_METAL_CAPTURE:script=%d:bytes=%llu:script-ms=%.3f:libraries-bytes=%llu:library-ms=%.3f%s%s\n", saved,
      (unsigned long long)script.length, (limen_metal4_clock()-started)*1000,
      (unsigned long long)__atomic_load_n(&capture->written, __ATOMIC_RELAXED),
      __atomic_load_n(&capture->libraries_ns, __ATOMIC_RELAXED)/1e6,
      error ? ":error=" : "", error ? error.localizedDescription.UTF8String : "");
}
