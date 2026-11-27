#include <inttypes.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>

#include "util/format/u_format.h"
#include "util/macros.h"
#include "vertex-clamp-under-test.h"

struct test_case {
   const char *name;
   enum pipe_format format;
   uint64_t size;
   uint32_t stride;
   uint32_t offset;
};

int
main(void)
{
   const uint64_t gib = UINT64_C(1) << 30;
   const struct test_case cases[] = {
      {"empty", PIPE_FORMAT_R32G32B32A32_FLOAT, 0, 16, 0},
      {"one-byte-short", PIPE_FORMAT_R32G32B32A32_FLOAT, 15, 16, 0},
      {"one-element", PIPE_FORMAT_R32G32B32A32_FLOAT, 16, 16, 0},
      {"last-element-exact", PIPE_FORMAT_R32G32B32A32_FLOAT, 64, 16, 0},
      {"offset-short", PIPE_FORMAT_R32G32B32A32_FLOAT, 31, 16, 16},
      {"offset-exact", PIPE_FORMAT_R32G32B32A32_FLOAT, 32, 16, 16},
      {"stride-zero-valid", PIPE_FORMAT_R32G32B32A32_FLOAT, 16, 0, 0},
      {"stride-zero-short", PIPE_FORMAT_R32G32B32A32_FLOAT, 15, 0, 0},
      {"above-2g", PIPE_FORMAT_R32G32B32A32_FLOAT, 2 * gib + 65520, 16, 16},
      {"above-4g", PIPE_FORMAT_R32G32B32A32_FLOAT, 4 * gib + 65520, 16, 16},
      {"above-4g-short", PIPE_FORMAT_R32G32B32A32_FLOAT, 4 * gib + 16, 16, 16},
      {"max-index-exact", PIPE_FORMAT_R32_FLOAT, 16 * gib, 4, 0},
      {"max-index-one-byte-short", PIPE_FORMAT_R32_FLOAT, 16 * gib - 1, 4, 0},
      {"above-16g-saturate", PIPE_FORMAT_R32_FLOAT, 16 * gib + 64, 4, 0},
      {"max-range-saturate", PIPE_FORMAT_R8_UNORM, UINT64_MAX, 1, 0},
      {"offset-extent-overflow-low-range", PIPE_FORMAT_R32G32B32A32_FLOAT,
       32, 1, UINT32_MAX},
      {"offset-extent-overflow-short", PIPE_FORMAT_R32G32B32A32_FLOAT,
       4 * gib + 14, 1, UINT32_MAX},
      {"offset-extent-overflow-exact", PIPE_FORMAT_R32G32B32A32_FLOAT,
       4 * gib + 15, 1, UINT32_MAX},
      {"stride-zero-wide-range", PIPE_FORMAT_R32G32B32A32_FLOAT,
       UINT64_MAX, 0, UINT32_MAX},
   };
   unsigned checks = 0, failures = 0;
   for (unsigned c = 0; c < sizeof(cases) / sizeof(cases[0]); ++c) {
      const struct test_case *test = &cases[c];
      const uint64_t vbuf = UINT64_C(0x1000000000), sink = 0;
      const unsigned element_size = util_format_get_blocksize(test->format);
      const __uint128_t extent = (__uint128_t)test->offset + element_size;
      const bool any = extent <= test->size;
      uint64_t base;
      const uint32_t clamp = kk_calculate_vbo_clamp(
         vbuf, sink, test->format, test->size, test->stride, test->offset, &base);
      uint64_t low = 0, high = UINT64_C(1) << 32;
      while (low < high) {
         uint64_t middle = low + (high - low) / 2;
         if (extent + (__uint128_t)middle * test->stride <= test->size)
            low = middle + 1;
         else
            high = middle;
      }
      const uint32_t expected = any ? (uint32_t)(low - 1) : 0;
      checks += 2;
      if (clamp != expected || base != (any ? vbuf + test->offset : sink)) {
         failures++;
         fprintf(stderr, "%s: clamp=%" PRIu32 " expected=%" PRIu32
                 " base=%" PRIu64 " any=%u\n", test->name, clamp, expected, base, any);
      }
      const uint32_t indices[] = {0, 1, 3, 4, 134217728, 268435456,
                                  UINT32_MAX - 1, UINT32_MAX, expected,
                                  expected ? expected - 1 : 0,
                                  expected == UINT32_MAX ? UINT32_MAX : expected + 1};
      for (unsigned i = 0; i < sizeof(indices) / sizeof(indices[0]); ++i) {
         const uint32_t index = indices[i];
         const bool valid = base != sink && !(clamp < index);
         const bool reference = extent + (__uint128_t)index * test->stride <= test->size;
         checks++;
         if (valid != reference) {
            failures++;
            fprintf(stderr, "%s: index=%" PRIu32 " valid=%u expected=%u\n",
                    test->name, index, valid, reference);
         }
      }
   }
   printf("{\"cases\":%zu,\"checks\":%u,\"failures\":%u}\n",
          sizeof(cases) / sizeof(cases[0]), checks, failures);
   return failures ? 1 : 0;
}
