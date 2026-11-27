/* CPU-only storage eviction and generation isolation. Assisted-by: LLM. */
#include "limen_metal4_cache.h"
#include <assert.h>
int main(int argc, char **argv)
{
   assert(argc == 2);
   @autoreleasepool {
      LimenMetal4Cache *cache = [[[LimenMetal4Cache alloc] init] autorelease];
      cache->directory = [[NSString stringWithUTF8String:argv[1]] retain];
      cache->diskBudget = 4 * 1024 * 1024;
      NSString *root = [cache->directory stringByAppendingPathComponent:@"source-libraries-v2"];
      NSFileManager *fm = [NSFileManager defaultManager];
      NSString *legacy = [cache->directory stringByAppendingPathComponent:@"source-libraries-v1/old-binary"];
      assert([fm createDirectoryAtPath:legacy withIntermediateDirectories:YES attributes:nil error:NULL]);
      assert([[NSMutableData dataWithLength:600 * 1024] writeToFile:
         [legacy stringByAppendingPathComponent:@"unused.aircache"] atomically:YES]);
      for (unsigned i = 0; i < 3; i++) {
         NSString *generation = [root stringByAppendingPathComponent:i == 2 ? @"new-driver" : @"old-driver"];
         assert([fm createDirectoryAtPath:generation withIntermediateDirectories:YES attributes:nil error:NULL]);
         NSString *path = [generation stringByAppendingPathComponent:[NSString stringWithFormat:@"%u.aircache", i]];
         assert([[NSMutableData dataWithLength:600 * 1024] writeToFile:path atomically:YES]);
         assert([fm setAttributes:@{NSFileModificationDate:[NSDate dateWithTimeIntervalSince1970:100+i]}
            ofItemAtPath:path error:NULL]);
      }
      limen_metal4_source_disk_prune(cache);
      assert(![fm fileExistsAtPath:legacy]);
      unsigned count = 0;
      for (NSString *name in [fm enumeratorAtPath:root])
         if ([name hasSuffix:@".aircache"]) { count++; assert([name isEqual:@"new-driver/2.aircache"]); }
      assert(count == 1);
      NSString *orphan = [root stringByAppendingPathComponent:@"old-driver/.interrupted.tmp"];
      assert([[NSMutableData dataWithLength:2 * 1024 * 1024] writeToFile:orphan atomically:YES]);
      limen_metal4_source_disk_prune(cache);
      assert(![fm fileExistsAtPath:orphan]);
      assert(limen_metal4_source_disk_budget(cache) == 1024*1024);
      cache->diskBudget = 1;
      limen_metal4_source_disk_prune(cache);
      assert(![fm fileExistsAtPath:[root stringByAppendingPathComponent:@"new-driver/2.aircache"]]);
      puts("METAL4_SOURCE_DISK_BUDGET_PASS:all-generations=1:recent-kept=1:byte-budget=1:oversize-removed=1:legacy-removed=1");
   }
}
