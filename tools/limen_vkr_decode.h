/* SPDX-License-Identifier: MIT. Assisted-by: LLM. */
#ifndef LIMEN_VKR_DECODE_H
#define LIMEN_VKR_DECODE_H
#include <stdbool.h>
#include <stdint.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static bool
limen_vkr_descriptor_batch(const char *name)
{
   const char *mode = getenv("LIMEN_VKR_DESCRIPTOR_BATCH");
   bool enabled = mode && !strcmp(mode, "1");
   const char *apps = getenv("LIMEN_VKR_DESCRIPTOR_BATCH_APPS");
   if (!name || !apps)
      return enabled;
   uint64_t hash = 14695981039346656037ull;
   for (const unsigned char *p = (const unsigned char *)name; *p; p++)
      hash = (hash ^ *p) * 1099511628211ull;
   char prefix[18];
   snprintf(prefix, sizeof(prefix), "%016" PRIx64 "=", hash);
   for (const char *p = apps; p && *p; p = strchr(p, ',')) {
      if (*p == ',') p++;
      if (!strncmp(p, prefix, 17) && (p[17] == '0' || p[17] == '1') &&
          (p[18] == '\0' || p[18] == ','))
         return p[17] == '1';
   }
   return enabled;
}
#endif
