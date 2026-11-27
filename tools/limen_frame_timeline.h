/* SPDX-License-Identifier: MIT
 * Local opt-in diagnostics. Assisted-by: LLM
 * Fixed records, bounded memory/file, no I/O on the recording thread. Each
 * producer owns one of twelve 6 MiB slots in a launch's existing sessions dir.
 * The flusher copies under the mutex, then does shared-folder I/O unlocked.
 * A crash can lose the last second. Readers reject incomplete/overwritten rows.
 */
#ifndef LIMEN_FRAME_TIMELINE_H
#define LIMEN_FRAME_TIMELINE_H
#include <stdint.h>
#include <stdbool.h>
#include <stdlib.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <pthread.h>
#include <time.h>
#include <sys/stat.h>
#ifdef __APPLE__
#include <mach/mach_time.h>
#define LFT_CLOCK "mach"
#else
#include <sys/syscall.h>
#define LFT_CLOCK "monotonic"
#endif

#define LFT_ROWS 65536u
#define LFT_SLOTS 12u
#define LFT_HEADER 4096u
enum lft_event {
   LFT_SUBMIT_BEGIN=1, LFT_SUBMIT_END, LFT_PRESENT_BEGIN, LFT_PRESENT_END,
   LFT_ACQUIRE_BEGIN, LFT_ACQUIRE_END, LFT_WAIT_BEGIN, LFT_WAIT_END,
   LFT_WIRE, LFT_RECEIVE, LFT_DISPATCH_END, LFT_METAL_SUBMIT,
   LFT_METAL_COMPLETE, LFT_RETIRE_BEGIN, LFT_RETIRE_END, LFT_SIGNAL,
   LFT_CLOCK_BEGIN, LFT_CLOCK_END, LFT_CLOCK_HOST, LFT_SYNCOBJ,
};
struct lft_row { uint64_t seq, ns, tid, event, frame, span, object, a,b,c,d,commit; };
_Static_assert(sizeof(struct lft_row)==96, "timeline schema v1");
static struct {
   pthread_mutex_t lock;
   struct lft_row *rows;
   uint64_t next, flushed;
   int fd;
   pthread_t thread;
   bool started, stop;
} lft = { .lock=PTHREAD_MUTEX_INITIALIZER, .fd=-1 };
static pthread_once_t lft_once = PTHREAD_ONCE_INIT;
static inline uint64_t lft_now(void) {
#ifdef __APPLE__
   mach_timebase_info_data_t base;
   mach_timebase_info(&base);
   return (uint64_t)((__uint128_t)mach_absolute_time()*base.numer/base.denom);
#else
   struct timespec ts;
   clock_gettime(CLOCK_MONOTONIC, &ts);
   return (uint64_t)ts.tv_sec*1000000000ull+ts.tv_nsec;
#endif
}
static inline uint64_t lft_tid(void) {
#ifdef __APPLE__
   uint64_t id=0; pthread_threadid_np(NULL,&id); return id;
#else
   return (uint64_t)syscall(SYS_gettid);
#endif
}
static inline bool lft_id_valid(const char *id) {
   return id && strlen(id)==32 && strspn(id,"0123456789abcdef")==32;
}
static void lft_flush(void) {
   if(lft.fd<0) return;
   pthread_mutex_lock(&lft.lock);
   uint64_t end=lft.next, begin=lft.flushed;
   if(end-begin>LFT_ROWS) begin=end-LFT_ROWS;
   size_t count=(size_t)(end-begin);
   struct lft_row *copy=count ? malloc(count*sizeof(*copy)) : NULL;
   if(count && !copy) { pthread_mutex_unlock(&lft.lock); return; }
   for(size_t i=0;i<count;i++) copy[i]=lft.rows[(begin+i)%LFT_ROWS];
   lft.flushed=end;
   pthread_mutex_unlock(&lft.lock);
   for(size_t i=0;i<count;) {
      size_t n=LFT_ROWS-(begin+i)%LFT_ROWS;
      if(n>count-i) n=count-i;
      size_t bytes=n*sizeof(*copy), done=0;
      off_t pos=LFT_HEADER+((begin+i)%LFT_ROWS)*sizeof(*copy);
      while(done<bytes) {
         ssize_t written=pwrite(lft.fd,(char *)(copy+i)+done,bytes-done,pos+done);
         if(written<=0) break;
         done+=(size_t)written;
      }
      i+=n;
   }
   free(copy);
}
static void *lft_flush_thread(void *unused) {
   (void)unused;
   while(!__atomic_load_n(&lft.stop,__ATOMIC_ACQUIRE)) {
      struct timespec ts={1,0}; nanosleep(&ts,NULL); lft_flush();
   }
   return NULL;
}
static void lft_init(void) {
   const char *dir=getenv("LIMEN_FRAME_TIMELINE_DIR");
   const char *id=getenv("LIMEN_FRAME_TIMELINE_SESSION");
   if(!dir || dir[0]!='/' || !lft_id_valid(id)) return;
   int parent=open(dir,O_RDONLY|O_DIRECTORY|O_NOFOLLOW|O_CLOEXEC);
   if(parent<0) return;
   for(unsigned i=0;i<LFT_SLOTS;i++) {
      char name[96]; snprintf(name,sizeof(name),"%s.ft%u.bin",id,i);
      lft.fd=openat(parent,name,O_RDWR|O_CREAT|O_EXCL|O_NOFOLLOW|O_CLOEXEC,0600);
      if(lft.fd>=0) break;
   }
   close(parent);
   if(lft.fd<0) return;
   if(ftruncate(lft.fd,LFT_HEADER+LFT_ROWS*sizeof(struct lft_row))) goto fail;
   lft.rows=calloc(LFT_ROWS,sizeof(struct lft_row));
   if(!lft.rows) goto fail;
   char header[LFT_HEADER]={0};
   snprintf(header,sizeof(header),"{\"schema\":1,\"pid\":%u,\"stream\":\"%s\",\"clock\":\"%s\",\"rows\":%u}\n",
      (unsigned)getpid(), LFT_STREAM, LFT_CLOCK, LFT_ROWS);
   if(pwrite(lft.fd,header,sizeof(header),0)!=(ssize_t)sizeof(header)) goto fail;
   if(pthread_create(&lft.thread,NULL,lft_flush_thread,NULL)) goto fail;
   lft.started=true;
   return;
fail:
   close(lft.fd); lft.fd=-1; free(lft.rows); lft.rows=NULL;
}
/* The ICD can be dlclosed while the game keeps running (device recreation).
 * Never leave a detached thread executing code from an unloaded library. */
__attribute__((destructor)) static void lft_fini(void) {
   if(lft.fd<0) return;
   if(lft.started) {
      __atomic_store_n(&lft.stop,true,__ATOMIC_RELEASE);
      pthread_join(lft.thread,NULL);
   }
   lft_flush(); close(lft.fd); lft.fd=-1;
   free(lft.rows); lft.rows=NULL;
}
static inline bool lft_enabled(void) {
   pthread_once(&lft_once,lft_init); return lft.fd>=0;
}
static inline void lft_emit(uint64_t event,uint64_t frame,uint64_t span,
   uint64_t object,uint64_t a,uint64_t b,uint64_t c,uint64_t d) {
   if(!lft_enabled()) return;
   uint64_t ns=lft_now(),tid=lft_tid();
   pthread_mutex_lock(&lft.lock);
   uint64_t seq=++lft.next;
   lft.rows[(seq-1)%LFT_ROWS]=(struct lft_row){seq,ns,tid,event,frame,span,object,a,b,c,d,seq};
   pthread_mutex_unlock(&lft.lock);
}
#endif
