/* SPDX-License-Identifier: MIT */
/* Compile against the header from the prepared Venus patch stack.
 * Assisted-by: LLM. */
#include "vn_pipeline_dependency.h"
#include <pthread.h>
#include <stdio.h>

static uint64_t dependency;
static void *publish(void *argument)
{
   uint64_t lane = (uintptr_t)argument;
   for (uint64_t i = 0; i < 1000; i++)
      vn_dependency_publish(&dependency, (2ull << 32) + 8 * i + lane);
   return NULL;
}

int main(void)
{
   assert(vn_dependency_completed_bytes(0x100000020ull, 0xfffffff0u) == 0xfffffff0ull);
   assert(vn_dependency_completed_bytes(0x100000020ull, 0x20u) == 0x100000020ull);
   assert(vn_dependency_completed_bytes(0x200000120ull, 0x100u) == 0x200000100ull);
   vn_dependency_publish(&dependency, 0xfffffff0ull);
   vn_dependency_publish(&dependency, 0x200000100ull);
   vn_dependency_publish(&dependency, 0x100000100ull);
   assert(dependency == 0x200000100ull);
   vn_dependency_retire(&dependency, 0xfffffff0ull);
   assert(dependency == 0x200000100ull);
   vn_dependency_retire(&dependency, 0x200000100ull);
   assert(!dependency);
   pthread_t threads[8];
   for (uintptr_t i = 0; i < 8; i++)
      assert(!pthread_create(&threads[i], NULL, publish, (void *)i));
   for (unsigned i = 0; i < 8; i++)
      assert(!pthread_join(threads[i], NULL));
   assert(dependency == (2ull << 32) + 7999);
   vn_dependency_retire(&dependency, dependency);
   assert(!dependency);
   puts("Venus dependencies: wrap, stale publication, retirement and concurrent maximum: pass");
}
