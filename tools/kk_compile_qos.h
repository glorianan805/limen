/* SPDX-License-Identifier: MIT
 * Isolated converter request priority. Assisted-by: LLM.
 * The reader is process-lifetime storage. A sequence identifies one request;
 * a notification before request decoding is remembered, and a late old one
 * cannot promote the next request. All state is protected by the mutex.
 */
#include <pthread/qos.h>
#include <mach/mach.h>
#include <mach/thread_info.h>

static struct {
   pthread_mutex_t mutex;
   pthread_t main;
   uint64_t current, notified;
   pthread_override_t override;
} msc_request_qos = { .mutex = PTHREAD_MUTEX_INITIALIZER };

static void
msc_request_qos_log(const char *phase, uint64_t sequence, unsigned requested)
{
   thread_extended_info_data_t info = {0};
   mach_msg_type_number_t count = THREAD_EXTENDED_INFO_COUNT;
   thread_t port = pthread_mach_thread_np(msc_request_qos.main);
   kern_return_t status = thread_info(port, THREAD_EXTENDED_INFO,
                                     (thread_info_t)&info, &count);
   qos_class_t assigned = QOS_CLASS_UNSPECIFIED;
   int relative = 0;
   pthread_get_qos_class_np(msc_request_qos.main, &assigned, &relative);
   fprintf(stderr, "LIMEN_COMPILE_QOS:phase=%s pid=%d sequence=%llu requested=%u assigned=%u override=%d current_priority=%d base_priority=%d mach_status=%d\n",
      phase, getpid(), (unsigned long long)sequence, requested, assigned,
      msc_request_qos.override != NULL, info.pth_curpri, info.pth_priority, status);
}

static void *
msc_request_qos_monitor(void *unused)
{
   (void)unused;
   /* Notifications must remain responsive while the request itself is at
    * background QoS. This thread blocks on the pipe and never compiles. */
   pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
   uint64_t sequence;
   for (;;) {
      size_t have = 0;
      while (have < sizeof(sequence)) {
         ssize_t got = read(5, (char *)&sequence + have, sizeof(sequence) - have);
         if (got < 0 && errno == EINTR) continue;
         if (got <= 0) return NULL;
         have += got;
      }
      pthread_mutex_lock(&msc_request_qos.mutex);
      if (sequence > msc_request_qos.notified) msc_request_qos.notified = sequence;
      if (sequence == msc_request_qos.current && !msc_request_qos.override) {
         msc_request_qos.override = pthread_override_qos_class_start_np(
            msc_request_qos.main, QOS_CLASS_USER_INTERACTIVE, 0);
         msc_request_qos_log("converter-promote", sequence, QOS_CLASS_USER_INTERACTIVE);
      }
      pthread_mutex_unlock(&msc_request_qos.mutex);
   }
}

static bool
msc_request_qos_init(void)
{
   if (!kk_compile_qos_enabled()) return true;
   msc_request_qos.main = pthread_self();
   pthread_t monitor;
   if (pthread_create(&monitor, NULL, msc_request_qos_monitor, NULL)) return false;
   pthread_detach(monitor);
   return true;
}

static void
msc_request_qos_begin(uint64_t sequence, bool urgent)
{
   if (!kk_compile_qos_enabled()) return;
   pthread_mutex_lock(&msc_request_qos.mutex);
   msc_request_qos.current = sequence;
   urgent |= msc_request_qos.notified == sequence;
   unsigned requested = urgent ? QOS_CLASS_USER_INTERACTIVE : QOS_CLASS_BACKGROUND;
   int error = pthread_set_qos_class_self_np(requested, 0);
   if (error) fprintf(stderr, "LIMEN_COMPILE_QOS:phase=converter-set-failed error=%d\n", error);
   msc_request_qos_log("converter-begin", sequence, requested);
   pthread_mutex_unlock(&msc_request_qos.mutex);
}

static void
msc_request_qos_end(void)
{
   if (!kk_compile_qos_enabled()) return;
   pthread_mutex_lock(&msc_request_qos.mutex);
   msc_request_qos_log("converter-end", msc_request_qos.current, 0);
   if (msc_request_qos.override) {
      pthread_override_qos_class_end_np(msc_request_qos.override);
      msc_request_qos.override = NULL;
   }
   msc_request_qos.current = 0;
   pthread_set_qos_class_self_np(QOS_CLASS_BACKGROUND, 0);
   pthread_mutex_unlock(&msc_request_qos.mutex);
}
