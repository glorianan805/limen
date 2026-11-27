/* SPDX-License-Identifier: MIT
 * Request boundary/race controls; no GPU or game state. */
#include <assert.h>
#include <errno.h>
#include <pthread.h>
#include <pthread/qos.h>
#include <spawn.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

static bool kk_compile_qos_enabled(void) { return true; }
#include "../kk_compile_qos.h"

static void io(int fd, void *buffer, size_t size, bool writing)
{
   size_t done = 0;
   while (done < size) {
      ssize_t n = writing ? write(fd, (char *)buffer + done, size - done) :
                            read(fd, (char *)buffer + done, size - done);
      if (n < 0 && errno == EINTR) continue;
      assert(n > 0);
      done += n;
   }
}

static void wait_notification(uint64_t sequence, bool promotion)
{
   for (unsigned i = 0; i < 2000; ++i) {
      pthread_mutex_lock(&msc_request_qos.mutex);
      bool ready = promotion ? msc_request_qos.override != NULL :
                               msc_request_qos.notified == sequence;
      pthread_mutex_unlock(&msc_request_qos.mutex);
      if (ready) return;
      usleep(1000);
   }
   assert(!"priority notification timed out");
}

int main(int argc, char **argv)
{
   if (argc == 2) {
      assert(msc_request_qos_init());
      for (uint64_t sequence = 1; sequence <= 4; ++sequence) {
         uint64_t command;
         io(3, &command, sizeof(command), false);
         assert(command == sequence);
         if (sequence == 3) wait_notification(sequence, false);
         msc_request_qos_begin(sequence, sequence == 2);
         unsigned expected = sequence == 2 || sequence == 3 ?
                             QOS_CLASS_USER_INTERACTIVE : QOS_CLASS_BACKGROUND;
         assert(qos_class_self() == expected);
         io(4, &command, sizeof(command), true);
         if (sequence == 1) wait_notification(sequence, true);
         if (sequence == 4) {
            usleep(20000);
            pthread_mutex_lock(&msc_request_qos.mutex);
            assert(!msc_request_qos.override);
            pthread_mutex_unlock(&msc_request_qos.mutex);
            assert(qos_class_self() == QOS_CLASS_BACKGROUND);
         }
         msc_request_qos_end();
         assert(qos_class_self() == QOS_CLASS_BACKGROUND);
         io(4, &command, sizeof(command), true);
      }
      return 0;
   }
   int in[2], out[2], priority[2];
   assert(!pipe(in) && !pipe(out) && !pipe(priority));
   posix_spawn_file_actions_t actions;
   assert(!posix_spawn_file_actions_init(&actions));
   /* Duplicate above all target descriptors so dup2 cannot clobber a source. */
   int sources[3] = {dup(in[0]), dup(out[1]), dup(priority[0])};
   for (unsigned i = 0; i < 3; ++i)
      assert(!posix_spawn_file_actions_adddup2(&actions, sources[i], 3 + i));
   char *args[] = {argv[0], "child", NULL};
   extern char **environ;
   pid_t child;
   assert(!posix_spawn(&child, argv[0], &actions, NULL, args, environ));
   posix_spawn_file_actions_destroy(&actions);
   for (unsigned i = 0; i < 3; ++i) close(sources[i]);
   for (uint64_t sequence = 1; sequence <= 4; ++sequence) {
      uint64_t reply;
      if (sequence == 3) io(priority[1], &sequence, sizeof(sequence), true);
      if (sequence == 4) {
         uint64_t late = 2;
         io(priority[1], &late, sizeof(late), true);
      }
      io(in[1], &sequence, sizeof(sequence), true);
      io(out[0], &reply, sizeof(reply), false);
      assert(reply == sequence);
      if (sequence == 1) io(priority[1], &sequence, sizeof(sequence), true);
      io(out[0], &reply, sizeof(reply), false);
      assert(reply == sequence);
   }
   int status;
   assert(waitpid(child, &status, 0) == child && WIFEXITED(status) && !WEXITSTATUS(status));
   puts("COMPILE_QOS:background, urgent, in-flight promotion, pre-decode notification and late-notification isolation pass");
   return 0;
}
