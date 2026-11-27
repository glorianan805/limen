/* SPDX-License-Identifier: MIT; Assisted-by: LLM */
#define LFT_STREAM "writer-test"
#include "../limen_frame_timeline.h"

static void *record(void *unused)
{
   (void)unused;
   for (uint64_t i=0; i<40000; i++)
      lft_emit(LFT_SUBMIT_BEGIN,i,i,7,0,0,0,0);
   return NULL;
}

int main(void)
{
   pthread_t a,b;
   if(pthread_create(&a,NULL,record,NULL) || pthread_create(&b,NULL,record,NULL))
      return 1;
   pthread_join(a,NULL);
   pthread_join(b,NULL);
   lft_flush();
   return 0;
}
