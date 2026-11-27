#include "kk_msc_cache.h"
#include <assert.h>
#include <stdio.h>

static uint8_t key[32] = {7, 9, 11};
static unsigned checks;

static void check(bool value)
{
   assert(value);
   checks++;
}

static void seal(uint8_t *data, size_t size)
{
   kk_msc_cache_digest(data, size, data + 80);
}

static void reject_u32(const uint8_t *original, size_t size, size_t offset, uint32_t value)
{
   uint8_t *data = malloc(size);
   memcpy(data, original, size);
   kk_msc_cache_put_u32(data + offset, value);
   seal(data, size);
   struct kk_msc_cache_record r;
   check(!kk_msc_cache_decode(data, size, key, 0, &r));
   free(data);
}

int main(void)
{
   const uint8_t payload[] = {1, 2, 3, 4, 5};
   struct kk_msc_cache_record original = {
      .kind = KK_MSC_CACHE_AIR, .stage = 0, .explicit_root = 1,
      .set_count = 3, .dynamic_count = 2, .top_size = 256, .resource_count = 2,
      .resources = {{0, 2, 16, 8}, {30, 0, 240, 8}},
      .payload = payload, .payload_size = sizeof(payload),
   };
   memcpy(original.entry, "limen_msc_main", 15);
   memset(original.attributes, 0xff, sizeof(original.attributes));
   original.attributes[0] = 11;
   original.attributes[1] = 14;
   size_t size = 0;
   uint8_t *data = kk_msc_cache_encode(&original, key, &size);
   check(data != NULL);
   struct kk_msc_cache_record r;
   check(kk_msc_cache_decode(data, size, key, 0, &r));
   check(r.payload_size == sizeof(payload) && !memcmp(r.payload, payload, sizeof(payload)));
   check(r.resource_count == 2 && r.resources[1].offset == 240 && r.attributes[1] == 14);
   uint8_t other_key[32] = {8, 9, 11};
   check(!kk_msc_cache_decode(data, size, other_key, 0, &r));
   check(!kk_msc_cache_decode(data, size, key, 5, &r));
   for (size_t n = 0; n < size; n++)
      check(!kk_msc_cache_decode(data, n, key, 0, &r));
   for (size_t i = 0; i < size; i++) {
      data[i] ^= 1;
      check(!kk_msc_cache_decode(data, size, key, 0, &r));
      data[i] ^= 1;
   }
   reject_u32(data, size, 4, 2);
   reject_u32(data, size, 8, 4);
   reject_u32(data, size, 16, (uint32_t)size + 1);
   reject_u32(data, size, 20, UINT32_MAX);
   reject_u32(data, size, 24, 2);
   reject_u32(data, size, 28, 65);
   reject_u32(data, size, 32, UINT32_MAX);
   reject_u32(data, size, 36, UINT32_MAX);
   reject_u32(data, size, 40, 1);
   reject_u32(data, size, 44, 31);
   reject_u32(data, size, 272, 32);
   reject_u32(data, size, 276, 100);
   reject_u32(data, size, 280, 255);
   reject_u32(data, size, 284, 24);
   uint8_t *changed = malloc(size);
   memcpy(changed, data, size);
   memset(changed + 112, 'a', 128);
   seal(changed, size);
   check(!kk_msc_cache_decode(changed, size, key, 0, &r));
   memcpy(changed, data, size);
   changed[241] = 11;
   seal(changed, size);
   check(!kk_msc_cache_decode(changed, size, key, 0, &r));
   memcpy(changed, data, size);
   changed[241] = 31;
   seal(changed, size);
   check(!kk_msc_cache_decode(changed, size, key, 0, &r));
   memcpy(changed, data, size);
   memcpy(changed + 288, changed + 272, 16);
   seal(changed, size);
   check(!kk_msc_cache_decode(changed, size, key, 0, &r));
   uint32_t rng = 0x12345678;
   for (unsigned i = 0; i < 20000; i++) {
      memcpy(changed, data, size);
      rng = rng * 1664525u + 1013904223u;
      size_t offset = rng % size;
      rng = rng * 1664525u + 1013904223u;
      changed[offset] ^= (rng >> 24) | 1;
      seal(changed, size);
      (void)kk_msc_cache_decode(changed, size, key, 0, &r);
   }
   free(changed);
   free(data);
   original.explicit_root = 0;
   original.stage = 5;
   original.top_size = 48;
   original.resources[0] = (struct kk_msc_cache_resource){0, 0, 0, 24};
   original.resources[1] = (struct kk_msc_cache_resource){31, 1, 24, 24};
   memset(original.attributes, 0xff, 32);
   data = kk_msc_cache_encode(&original, key, &size);
   check(data && kk_msc_cache_decode(data, size, key, 5, &r));
   kk_msc_cache_put_u32(data + 288 + 8, 16);
   seal(data, size);
   check(!kk_msc_cache_decode(data, size, key, 5, &r));
   free(data);
   struct kk_msc_cache_record dxil = {
      .kind = KK_MSC_CACHE_DXIL, .stage = 5,
      .payload = payload, .payload_size = sizeof(payload),
   };
   data = kk_msc_cache_encode(&dxil, key, &size);
   check(data && kk_msc_cache_decode(data, size, key, 5, &r));
   free(data);
   dxil.payload_size = UINT32_MAX;
   check(!kk_msc_cache_encode(&dxil, key, &size));
   for (unsigned why = 1; why <= 4; why++) {
      struct kk_msc_cache_record negative = {
         .kind = KK_MSC_CACHE_NEGATIVE, .stage = 5, .rejection = why,
      };
      data = kk_msc_cache_encode(&negative, key, &size);
      check(data && kk_msc_cache_decode(data, size, key, 5, &r));
      check(r.rejection == why && !r.payload_size);
      free(data);
   }
   printf("MSC_CACHE_CODEC_OK checks=%u randomized_mutations=20000\n", checks);
   return 0;
}
