/* Negative control for incidental system-framework loading by Foundation.
 * No Metal import, GPU/Vulkan device or converter API.
 * Assisted-by: LLM. SPDX-License-Identifier: MIT
 */
#import <Foundation/Foundation.h>
#include <stdio.h>

int
main(void)
{
   @autoreleasepool {
      NSCache *cache = [NSCache new];
      [cache setObject:@"cpu-only" forKey:@"identity"];
      BOOL ok = [[cache objectForKey:@"identity"] isEqualToString:@"cpu-only"];
      [cache release];
      if (!ok) return 1;
      puts("MSC_CACHE_IDENTITY_FOUNDATION_ONLY_OK");
   }
   return 0;
}
