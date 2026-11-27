/* SPDX-License-Identifier: MIT; Assisted-by: LLM */
#define LFT_STREAM "unload-test"
#include "../limen_frame_timeline.h"

#ifdef LFT_TEST_LIBRARY
__attribute__((visibility("default"))) void timeline_start(void);
void timeline_start(void) { lft_emit(LFT_SUBMIT_BEGIN,1,1,1,0,0,0,0); }
#else
#include <dlfcn.h>
int main(int argc, char **argv)
{
   if(argc!=2) return 2;
   void *library=dlopen(argv[1],RTLD_NOW|RTLD_LOCAL);
   if(!library) return 3;
   void (*start)(void)=(void (*)(void))dlsym(library,"timeline_start");
   if(!start) return 4;
   start();
   if(dlclose(library)) return 5;
   /* An orphaned flusher would now jump back into the unloaded library. */
   sleep(2);
   return 0;
}
#endif
