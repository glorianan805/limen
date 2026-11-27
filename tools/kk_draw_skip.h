/* SPDX-License-Identifier: MIT
 * Explicit per-app draw omission. Assisted-by: LLM.
 * Included by kk_msc_futures.h; command side effects stay outside this gate.
 */
#include "kk_image_view.h"

static unsigned
msc_draw_skip_mode(const char *mode)
{
   if (mode && !strcmp(mode, "skip-until-ready")) return 1;
   if (mode && !strcmp(mode, "bounded")) return 2;
   return 0;
}

static void
msc_draw_skip_init(struct kk_device *dev)
{
   const char *app = dev->vk.physical->instance->app_info.app_name;
   const char *mode = getenv("LIMEN_KK_DRAW_SKIP");
   unsigned wait = debug_get_num_option("LIMEN_KK_DRAW_SKIP_WAIT_MS", 10);
   unsigned frames = debug_get_num_option("LIMEN_KK_DRAW_SKIP_MIN_FRAMES", 0);
   bool occlusion = debug_get_bool_option("LIMEN_KK_DRAW_SKIP_OCCLUSION", false);
   char saved_app[32], saved_mode[32], selected_mode[32];
   const char *path = getenv("LIMEN_KK_DRAW_POLICY_FILE");
   /* The app atomically writes this small data file from the title's explicit
    * preference. There is no executable text or arbitrary environment map. */
   FILE *file = path && !getenv("LIMEN_KK_APP_POLICY_APPLIED") ? fopen(path, "r") : NULL;
   if (file) {
      char line[256];
      while (fgets(line, sizeof(line), file)) {
         unsigned saved_wait, saved_frames, saved_occlusion = 0;
         if (sscanf(line, "%31s %31s %u %u %u", saved_app, saved_mode,
                    &saved_wait, &saved_frames, &saved_occlusion) < 4) continue;
         if (strcmp(saved_app, "*") && (!app || strcmp(saved_app, app))) continue;
         snprintf(selected_mode, sizeof(selected_mode), "%s", saved_mode);
         mode = selected_mode; wait = saved_wait; frames = saved_frames;
         occlusion = saved_occlusion == 1;
      }
      fclose(file);
   }
   bool allowed = true;
   dev->msc->draw_skip_mode = allowed ? msc_draw_skip_mode(mode) : 0;
   dev->msc->draw_skip_wait_ms = MIN2(wait, 100);
   dev->msc->draw_skip_min_frames = frames == 2 ? 2 : 0;
   dev->msc->draw_skip_occlusion = allowed && occlusion;
   dev->msc->draw_frame_epoch = 1;
   fprintf(stderr, "LIMEN_DRAW_POLICY:allowed=%d mode=%u wait_ms=%u min_frames=%u occlusion=%d\n",
      allowed, dev->msc->draw_skip_mode, dev->msc->draw_skip_wait_ms,
      dev->msc->draw_skip_min_frames, dev->msc->draw_skip_occlusion);
}

static bool
msc_draw_target_seen(struct kk_image_view *view, uint32_t epoch, unsigned minimum)
{
   if (!view) return true;
   /* Serialized by the device MSC lock. A view must have been used in two
    * distinct guest-present epochs, not merely two draws or render passes. */
   if (view->draw_skip_epoch != epoch) {
      view->draw_skip_epoch = epoch;
      view->draw_skip_frames = MIN2(view->draw_skip_frames + 1, 2);
   }
   return view->draw_skip_frames >= minimum;
}

bool
kk_msc_draw_can_skip(struct kk_cmd_buffer *cmd)
{
   struct kk_msc_device *msc = kk_cmd_buffer_device(cmd)->msc;
   cmd->msc_wait_reason = "skip-disabled";
   if (cmd->msc_meta_depth) { cmd->msc_wait_reason = "meta"; return false; }
   if (!msc || !msc->draw_skip_mode) return false;
   struct kk_graphics_state *gfx = &cmd->state.gfx;
   if (gfx->pipeline_statistics) { cmd->msc_wait_reason = "pipeline-statistics"; return false; }
   if (gfx->xfb.enabled) { cmd->msc_wait_reason = "xfb"; return false; }
   if (gfx->occlusion.mode != MTL_VISIBILITY_RESULT_MODE_DISABLED && !msc->draw_skip_occlusion) {
      cmd->msc_wait_reason = gfx->occlusion.mode == MTL_VISIBILITY_RESULT_MODE_COUNTING ?
         "occlusion-precise" : "occlusion-boolean";
      return false;
   }
   cmd->msc_wait_reason = "ready";
   if (!msc->draw_skip_min_frames) return true;
   bool seen = true, attached = false;
   simple_mtx_lock(&msc->lock);
   uint32_t epoch = p_atomic_read(&msc->draw_frame_epoch);
   for (unsigned i = 0; i < gfx->render.color_att_count; ++i) {
      struct kk_image_view *view = gfx->render.color_att[i].iview;
      attached |= view != NULL;
      seen &= msc_draw_target_seen(view, epoch, msc->draw_skip_min_frames);
   }
   struct kk_image_view *depth = gfx->render.depth_att.iview;
   struct kk_image_view *stencil = gfx->render.stencil_att.iview;
   attached |= depth != NULL || stencil != NULL;
   seen &= msc_draw_target_seen(depth, epoch, msc->draw_skip_min_frames);
   seen &= msc_draw_target_seen(stencil, epoch, msc->draw_skip_min_frames);
   simple_mtx_unlock(&msc->lock);
   if (!attached || !seen) { cmd->msc_wait_reason = "target-not-repeated"; return false; }
   return true;
}

uint32_t
kk_msc_query_mask(struct kk_cmd_buffer *cmd)
{
   struct kk_graphics_state *gfx = &cmd->state.gfx;
   return (cmd->msc_meta_depth ? 1u : 0u) |
      (gfx->occlusion.mode == MTL_VISIBILITY_RESULT_MODE_COUNTING ? 2u : 0u) |
      (gfx->occlusion.mode == MTL_VISIBILITY_RESULT_MODE_BOOLEAN ? 4u : 0u) |
      (gfx->pipeline_statistics ? 8u : 0u) | (gfx->xfb.enabled ? 16u : 0u);
}

void
kk_msc_draw_audit(struct kk_cmd_buffer *cmd, bool admitted)
{
   if (!kk_msc_query_audit_enabled()) return;
   uint32_t mask = kk_msc_query_mask(cmd);
   for (unsigned i = 0; i < 5; ++i) if (mask & (1u << i)) {
      cmd->msc_query_attempted[i]++;
      if (admitted) cmd->msc_query_admitted[i]++;
      else cmd->msc_query_skipped[i]++;
   }
}

void
kk_msc_query_audit_end(struct kk_cmd_buffer *cmd)
{
   if (!cmd->msc_draw_index || !kk_msc_query_audit_enabled()) return;
   static const char *names[5] = {"meta", "occlusion-precise", "occlusion-boolean", "pipeline-statistics", "xfb"};
   /* Count command-encoding attempts/admissions, not displayed GPU draws.
    * Multiple active query bits may count the same draw. Recording identity
    * distinguishes reset/reuse and submit-time re-encoding. */
   for (unsigned i = 0; i < 5; ++i) {
      char line[512];
      int size = snprintf(line, sizeof(line), "LIMEN_QUERY_DRAWS:{\"worker\":%u,\"command_buffer\":%llu,\"recording\":%llu,\"reason\":\"%s\",\"draw_commands\":%llu,\"attempted\":%llu,\"admitted\":%llu,\"skipped\":%llu}\n",
         (unsigned)getpid(), (unsigned long long)(uintptr_t)cmd,
         (unsigned long long)cmd->msc_recording_id, names[i],
         (unsigned long long)cmd->msc_draw_index,
         (unsigned long long)cmd->msc_query_attempted[i],
         (unsigned long long)cmd->msc_query_admitted[i],
         (unsigned long long)cmd->msc_query_skipped[i]);
      if (size > 0 && size < (int)sizeof(line)) {
         ssize_t written;
         do { written = write(STDERR_FILENO, line, size); } while (written < 0 && errno == EINTR);
      }
   }
}

bool
kk_msc_draw_ready(struct kk_cmd_buffer *cmd, bool may_skip)
{
   struct kk_device *dev = kk_cmd_buffer_device(cmd);
   if (!may_skip && cmd->msc_wait_reason && !strcmp(cmd->msc_wait_reason, "ready"))
      cmd->msc_wait_reason = "other-caller";
   if (!dev->msc || !dev->msc->draw_skip_mode) return true;
   struct kk_future *pending[MESA_SHADER_STAGES];
   unsigned count = 0;
   for (unsigned i = 0; i < MESA_SHADER_STAGES; ++i) {
      struct kk_shader *shader = cmd->state.shaders[i];
      if (i == MESA_SHADER_COMPUTE || !shader || !shader->future) continue;
      struct kk_future *job = shader->future;
      int32_t result;
      if (kk_future_ready_result(job, &result)) {
         if (result < 0) {
            vk_command_buffer_set_error(&cmd->vk, VK_ERROR_DEVICE_LOST);
            vk_device_set_lost(&dev->vk, "failed graphics pipeline cannot be skipped");
            return false;
         }
         continue;
      }
      kk_future_prioritize(job);
      bool duplicate = false;
      for (unsigned j = 0; j < count; ++j) duplicate |= pending[j] == job;
      if (!duplicate) pending[count++] = job;
   }
   if (!count || !may_skip) return true;
   struct kk_msc_future_data *wait_data = pending[0]->data;
   int64_t wait_started = os_time_get_nano();
   struct timespec deadline;
   clock_gettime(CLOCK_REALTIME, &deadline);
   if (dev->msc->draw_skip_mode == 2) {
      deadline.tv_nsec += dev->msc->draw_skip_wait_ms * 1000000L;
      deadline.tv_sec += deadline.tv_nsec / 1000000000L;
      deadline.tv_nsec %= 1000000000L;
   }
   unsigned unfinished = 0;
   for (unsigned i = 0; i < count; ++i) {
      int32_t result;
      bool ready = dev->msc->draw_skip_mode == 2 ?
         kk_future_wait_until(pending[i], &deadline, &result) :
         kk_future_ready_result(pending[i], &result);
      if (ready && result < 0) {
         if (dev->msc->draw_skip_mode == 2)
            msc_future_use_event(wait_data, "wait", result, os_time_get_nano() - wait_started,
                                 "bounded-timeout", cmd);
         vk_command_buffer_set_error(&cmd->vk, VK_ERROR_DEVICE_LOST);
         vk_device_set_lost(&dev->vk, "failed graphics pipeline cannot be skipped");
         return false;
      }
      if (!ready) pending[unfinished++] = pending[i];
   }
   if (dev->msc->draw_skip_mode == 2) {
      __atomic_store_n(&wait_data->first_use_recorded, 1, __ATOMIC_RELEASE);
      msc_future_use_event(wait_data, "wait", unfinished ? VK_NOT_READY : VK_SUCCESS,
                           os_time_get_nano() - wait_started,
                           unfinished ? "bounded-timeout" : "ready", cmd);
   }
   if (!unfinished) return true;
   for (unsigned i = 0; i < unfinished; ++i) {
      struct kk_msc_future_data *data = pending[i]->data;
      uint64_t zero = 0, now = os_time_get_nano();
      if (__atomic_compare_exchange_n(&data->first_skip_ns, &zero, now, false,
                                       __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE))
         msc_future_use_event(data, "first-skip", VK_NOT_READY, 0, "skip-pending", cmd);
      __atomic_fetch_add(&data->skipped_draws, 1, __ATOMIC_RELAXED);
   }
   return false;
}
