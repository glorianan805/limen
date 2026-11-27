/* Worker-local fault control regression; no GPU or window required. */
#include "../limen_device_loss.h"
#include <assert.h>
#include <sys/wait.h>

static void request(const char *directory, pid_t pid, const char *point)
{
   char path[4096];
   snprintf(path, sizeof(path), "%s/%ld.request", directory, (long)pid);
   FILE *file = fopen(path, "w");
   assert(file);
   assert(fputs(point, file) >= 0);
   assert(!fclose(file));
}

int main(int argc, char **argv)
{
   assert(argc == 2);
   struct limen_device_loss state;
   atomic_init(&state.lost, false);
   unsetenv("LIMEN_RENDERER_DEVICE_LOSS_DIR");
   assert(!limen_device_loss_check(&state, "submit"));
   assert(!setenv("LIMEN_RENDERER_DEVICE_LOSS_DIR", argv[1], 1));
   assert(!limen_device_loss_check(&state, "submit"));
   request(argv[1], getpid(), "invalid");
   assert(!limen_device_loss_check(&state, "submit"));
   request(argv[1], getpid(), "poll");
   assert(!limen_device_loss_check(&state, "submit"));

   /* The sibling has the same environment, but a different PID and device. */
   pid_t child = fork();
   assert(child >= 0);
   if (!child) {
      struct limen_device_loss sibling;
      atomic_init(&sibling.lost, false);
      assert(!limen_device_loss_check(&sibling, "poll"));
      _exit(0);
   }
   int status;
   assert(waitpid(child, &status, 0) == child);
   assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
   assert(limen_device_loss_check(&state, "poll"));
   request(argv[1], getpid(), "invalid");
   assert(limen_device_loss_check(&state, "submit"));
   assert(limen_device_loss_check(&state, "poll"));
   puts("worker-local, point-specific, sticky device-loss control passed");
   return 0;
}
