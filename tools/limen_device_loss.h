/* Limen-only diagnostic: never resets the physical GPU. SPDX-License-Identifier: MIT */
#ifndef LIMEN_DEVICE_LOSS_H
#define LIMEN_DEVICE_LOSS_H

#include <stdatomic.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

struct limen_device_loss {
   atomic_bool lost;
};

/* The private directory is inherited by this test's renderer workers only.
 * A controller must name the exact worker PID, not every process using an ICD.
 * Latch on one device; deleting the request cannot revive that device. */
static inline bool
limen_device_loss_check(struct limen_device_loss *state, const char *point)
{
   if (atomic_load(&state->lost))
      return true;
   const char *directory = getenv("LIMEN_RENDERER_DEVICE_LOSS_DIR");
   if (!directory || !directory[0])
      return false;
   char path[4096], requested[32] = {0};
   int length = snprintf(path, sizeof(path), "%s/%ld.request", directory, (long)getpid());
   if (length < 0 || (size_t)length >= sizeof(path))
      return false;
   FILE *request = fopen(path, "r");
   if (!request)
      return false;
   bool matches = fgets(requested, sizeof(requested), request) &&
                  !strcmp(requested, point);
   fclose(request);
   if (!matches)
      return false;
   bool expected = false;
   if (atomic_compare_exchange_strong(&state->lost, &expected, true)) {
      fprintf(stderr, "Limen diagnostic VK_ERROR_DEVICE_LOST: pid=%ld point=%s\n",
              (long)getpid(), point);
      snprintf(path, sizeof(path), "%s/%ld.lost", directory, (long)getpid());
      FILE *report = fopen(path, "w");
      if (report) {
         fprintf(report, "VK_ERROR_DEVICE_LOST pid=%ld point=%s\n", (long)getpid(), point);
         fclose(report);
      }
   }
   return true;
}
#endif
