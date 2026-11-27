/* SPDX-License-Identifier: MIT */
#include "kk_pipeline_future.h"
#include "vk_instance.h"
#include "vk_alloc.h"

DEBUG_GET_ONCE_BOOL_OPTION(msc_pipeline_promote, "LIMEN_KK_PIPELINE_PROMOTE", true)
DEBUG_GET_ONCE_BOOL_OPTION(msc_pipeline_dedupe, "LIMEN_KK_PIPELINE_DEDUPE", true)
DEBUG_GET_ONCE_BOOL_OPTION(msc_future_wait_idle, "LIMEN_KK_FUTURE_WAIT_IDLE", false)

struct kk_msc_future_data {
   struct kk_device *dev;
   struct kk_msc_recipe *recipe;
   struct vk_shader *out[MESA_SHADER_STAGES];
   uint64_t id, creator_thread;
   uint32_t count;
   bool ran, full_emulation;
   uint32_t target_emulation;
   uint64_t first_skip_ns, finished_ns;
   unsigned skipped_draws;
   unsigned first_use_recorded;
   uint64_t first_use_ns;
};

static bool msc_upgrade_compile(struct kk_device *dev,
   struct kk_msc_recipe *recipe, struct vk_shader **out, const char **reason,
   uint32_t emulation);
static uint64_t msc_future_thread(void);
static void msc_draw_skip_init(struct kk_device *dev);

static void
msc_future_identity(struct kk_msc_future_data *data)
{
   static uint64_t next_id = 1;
   data->id = __atomic_fetch_add(&next_id, 1, __ATOMIC_RELAXED);
   data->creator_thread = msc_future_thread();
}

static uint64_t
msc_future_thread(void)
{
   uint64_t thread = 0;
   pthread_threadid_np(NULL, &thread);
   return thread;
}

static void
msc_future_event(struct kk_msc_future_data *data, const char *phase,
                   VkResult result, int64_t elapsed)
{
   char line[512];
   int size = snprintf(line, sizeof(line), "LIMEN_PIPELINE_FUTURE:{\"worker\":%u,\"id\":%llu,\"creator_thread\":%llu,\"thread\":%llu,\"phase\":\"%s\",\"count\":%u,\"result\":%d,\"elapsed_ns\":%lld,\"timestamp_ns\":%lld}\n",
      (unsigned)getpid(), (unsigned long long)data->id,
      (unsigned long long)data->creator_thread, (unsigned long long)msc_future_thread(),
      phase, data->count, result, (long long)elapsed,
      (long long)os_time_get_nano());
   if (size > 0 && size < (int)sizeof(line)) {
      ssize_t written;
      do {
         written = write(STDERR_FILENO, line, size);
      } while (written < 0 && errno == EINTR);
   }
}

static void
msc_future_use_event(struct kk_msc_future_data *data, const char *phase,
                     VkResult result, int64_t elapsed, const char *reason,
                     struct kk_cmd_buffer *cmd)
{
   char line[1024];
   int size = snprintf(line, sizeof(line), "LIMEN_PIPELINE_FUTURE:{\"worker\":%u,\"id\":%llu,\"creator_thread\":%llu,\"thread\":%llu,\"phase\":\"%s\",\"count\":%u,\"result\":%d,\"elapsed_ns\":%lld,\"timestamp_ns\":%lld,\"use\":{\"reason\":\"%s\",\"command_buffer\":%llu,\"recording\":%llu,\"draw\":%llu,\"queries\":%u}}\n",
      (unsigned)getpid(), (unsigned long long)data->id,
      (unsigned long long)data->creator_thread, (unsigned long long)msc_future_thread(),
      phase, data->count, result, (long long)elapsed, (long long)os_time_get_nano(), reason,
      (unsigned long long)(uintptr_t)cmd, (unsigned long long)cmd->msc_recording_id,
      (unsigned long long)cmd->msc_draw_index, kk_msc_query_mask(cmd));
   if (size > 0 && size < (int)sizeof(line)) {
      ssize_t written;
      do { written = write(STDERR_FILENO, line, size); } while (written < 0 && errno == EINTR);
   }
}

static int32_t
msc_future_run(void *ptr)
{
   struct kk_msc_future_data *data = ptr;
   struct kk_msc_recipe *recipe = data->recipe;
   struct vk_shader_compile_info infos[MESA_SHADER_STAGES];
   memset(infos, 0, sizeof(infos));
   int64_t started = os_time_get_nano();
   data->ran = true;
   msc_future_event(data, "begin", VK_SUCCESS, 0);
   VkResult result = VK_SUCCESS;
   const char *failure_app = getenv("LIMEN_KK_PIPELINE_TEST_FAIL_APP");
   const char *app_name = data->dev->vk.physical->instance->app_info.app_name;
   const char *urgent_app = getenv("LIMEN_KK_PIPELINE_TEST_URGENT_APP");
   if (urgent_app && app_name && !strcmp(urgent_app, app_name)) {
      /* Exact-profile cost control only; doesn't simulate a rendered frame. */
      kk_future_prioritize(kk_future_current);
      kk_future_refresh_qos();
      fprintf(stderr, "LIMEN_COMPILE_QOS:phase=diagnostic-urgent future=%llu\n",
         (unsigned long long)data->id);
   }
   const char *delay_app = getenv("LIMEN_KK_PIPELINE_TEST_DELAY_APP");
   if (delay_app && app_name && !strcmp(delay_app, app_name))
      usleep(MIN2(debug_get_num_option("LIMEN_KK_PIPELINE_TEST_DELAY_MS", 250), 2000) * 1000);
   static unsigned failure_injected;
   if (failure_app && *failure_app && app_name && !strcmp(failure_app, app_name) &&
       !__atomic_exchange_n(&failure_injected, 1, __ATOMIC_SEQ_CST))
      result = VK_ERROR_UNKNOWN;
   @autoreleasepool {
      if (result == VK_SUCCESS && data->full_emulation) {
         const char *reason = "MSC lean upgrade failed";
         kk_pipeline_future_id = data->id;
         if (!msc_upgrade_compile(data->dev, recipe, data->out, &reason, data->target_emulation)) {
            result = VK_ERROR_UNKNOWN;
            fprintf(stderr, "LIMEN_KK_MSC lean-upgrade-failed reason=%s\n", reason);
         }
         kk_compiler_event(result == VK_SUCCESS ? "msc" : "failed",
            data->count, result == VK_SUCCESS ? NULL : reason);
         kk_pipeline_future_id = 0;
      }
      for (unsigned i = 0; !data->full_emulation &&
           i < recipe->count && result == VK_SUCCESS; ++i) {
         infos[i] = recipe->infos[i];
         struct blob_reader blob;
         blob_reader_init(&blob, recipe->nir_data[i], recipe->nir_size[i]);
         infos[i].nir = nir_deserialize(NULL, recipe->nir_options[i], &blob);
         if (!infos[i].nir || blob.overrun) {
            result = VK_ERROR_OUT_OF_HOST_MEMORY;
            for (unsigned j = 0; j <= i; ++j)
               ralloc_free(infos[j].nir);
            break;
         }
      }
      if (result == VK_SUCCESS && !data->full_emulation) {
         kk_pipeline_future_id = data->id;
         result = kk_compile_shaders_now(&data->dev->vk, recipe->count, infos,
            recipe->has_state ? &recipe->state : NULL,
            &data->dev->vk.enabled_features, &data->dev->vk.alloc, data->out);
         kk_pipeline_future_id = 0;
      }
   }
   msc_future_event(data, "end", result, os_time_get_nano() - started);
   __atomic_store_n(&data->finished_ns, os_time_get_nano(), __ATOMIC_RELEASE);
   /* A skipped draw might never be issued again. Failure cannot depend on a
    * later draw noticing the completed future. The guest status probe reports
    * this device loss even when the last attempted draw was skipped. */
   if (result < 0)
      vk_device_set_lost(&data->dev->vk, "deferred pipeline compilation failed (%d)", result);
   msc_recipe_unref(data->dev, data->recipe);
   data->recipe = NULL;
   return result;
}

static void
msc_future_destroy(void *ptr)
{
   struct kk_msc_future_data *data = ptr;
   msc_future_event(data, data->ran ? "retire" : "discard", VK_SUCCESS, 0);
   if (__atomic_load_n(&data->skipped_draws, __ATOMIC_ACQUIRE))
      fprintf(stderr, "LIMEN_PIPELINE_SKIP:worker=%u future=%llu phase=complete draws=%u first_ns=%llu ready_ns=%llu first_use_ns=%llu\n",
         getpid(), (unsigned long long)data->id, data->skipped_draws,
         (unsigned long long)data->first_skip_ns,
         (unsigned long long)data->finished_ns, (unsigned long long)data->first_use_ns);
   for (unsigned i = 0; i < data->count; ++i)
      if (data->out[i])
         data->out[i]->ops->destroy(&data->dev->vk, data->out[i], &data->dev->vk.alloc);
   msc_recipe_unref(data->dev, data->recipe);
   free(data);
}

static bool
msc_future_pool_init(struct kk_device *dev)
{
   fprintf(stderr, "LIMEN_QUERY_AUDIT:enabled=%d\n",
      kk_msc_query_audit_enabled());
   fprintf(stderr, "LIMEN_COMPILE_QOS:phase=policy enabled=%d\n", kk_compile_qos_enabled());
   msc_draw_skip_init(dev);
   const VkAllocationCallbacks *normal = vk_default_allocator();
   const VkAllocationCallbacks *alloc = &dev->vk.alloc;
   bool application_allocator = alloc->pUserData != normal->pUserData ||
      alloc->pfnAllocation != normal->pfnAllocation ||
      alloc->pfnReallocation != normal->pfnReallocation ||
      alloc->pfnFree != normal->pfnFree ||
      alloc->pfnInternalAllocation != normal->pfnInternalAllocation ||
      alloc->pfnInternalFree != normal->pfnInternalFree;
   if ((!debug_get_bool_option("LIMEN_KK_PIPELINE_FUTURES", false) &&
        !dev->msc->draw_skip_mode && !kk_msc_observed_enabled()) ||
       !kk_msc_requested() || application_allocator) {
      fprintf(stderr, "LIMEN_PIPELINE_FUTURES:enabled=0 threads=0 promote=%d dedupe=%d reason=%s\n",
         debug_get_option_msc_pipeline_promote(),
         debug_get_option_msc_pipeline_dedupe(),
         application_allocator ? "application-allocator" : "policy");
      return true;
   }
   unsigned automatic = CLAMP(sysconf(_SC_NPROCESSORS_ONLN) / 4, 2, 8);
   unsigned count = debug_get_num_option("LIMEN_KK_PIPELINE_THREADS", 0);
   if (!count)
      count = automatic;
   if (!count || count > 16)
      return false;
   struct kk_future_pool *pool = calloc(1, sizeof(*pool));
   if (!pool)
      return false;
   if (!kk_future_pool_init(pool, count)) {
      free(pool);
      return false;
   }
   dev->msc->future_pool = pool;
   fprintf(stderr, "LIMEN_PIPELINE_FUTURES:enabled=1 threads=%u promote=%d dedupe=%d\n",
      count, debug_get_option_msc_pipeline_promote(),
      debug_get_option_msc_pipeline_dedupe());
   return true;
}

static void
msc_future_pool_finish(struct kk_device *dev)
{
   struct kk_future_pool *pool = dev->msc->future_pool;
   if (!pool)
      return;
   kk_future_pool_finish(pool);
   free(pool);
   dev->msc->future_pool = NULL;
}

VkResult
kk_msc_prewarm_drain(struct kk_device *dev)
{
   if (!dev->msc || !dev->msc->future_pool)
      return VK_SUCCESS;
   int64_t started = os_time_get_nano();
   VkResult result = kk_future_pool_drain(dev->msc->future_pool);
   fprintf(stderr, "LIMEN_PIPELINE_PREWARM_DRAIN:result=%d elapsed_ns=%lld\n",
      result, (long long)(os_time_get_nano() - started));
   return result;
}

VkResult
kk_msc_future_drain(struct kk_device *dev)
{
   if (!dev->msc || !dev->msc->future_pool ||
       !debug_get_option_msc_future_wait_idle())
      return VK_SUCCESS;
   int64_t started = os_time_get_nano();
   VkResult result = kk_future_pool_drain(dev->msc->future_pool);
   fprintf(stderr, "LIMEN_PIPELINE_FUTURE_DRAIN:diagnostic=1 result=%d elapsed_ns=%lld\n",
      result, (long long)(os_time_get_nano() - started));
   return result;
}

VkResult
kk_msc_defer(struct kk_device *dev, uint32_t count,
   struct vk_shader_compile_info *infos,
   const struct vk_graphics_pipeline_state *state,
   const VkAllocationCallbacks *alloc, struct vk_shader **out)
{
   if (!dev->msc || !dev->msc->future_pool || !kk_msc_requested() ||
       alloc != &dev->vk.alloc || !count || count > MESA_SHADER_STAGES)
      return VK_NOT_READY;
   if (state) {
      if (!state->vi || !state->rp || !state->ia || !state->mv ||
          infos[0].stage != MESA_SHADER_VERTEX)
         return VK_NOT_READY;
   } else if (count != 1 || infos[0].stage != MESA_SHADER_COMPUTE) {
      return VK_NOT_READY;
   }
   struct kk_msc_future_data *data = calloc(1, sizeof(*data));
   if (!data)
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   data->dev = dev;
   data->count = count;
   data->recipe = msc_recipe_create(dev, count, infos, state, NULL);
   if (!data->recipe) {
      free(data);
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   }
   msc_future_identity(data);
   uint8_t key[32];
   bool keyed = debug_get_option_msc_pipeline_dedupe();
   // Retain the proven MSC dedupe key for its supported stage shapes. MSL
   // compatibility jobs still run on the pool, with their complete inputs,
   // but do not borrow a key which omits embedded sampler state.
   keyed &= count <= 2 && (!state ||
      (count == 1 || infos[1].stage == MESA_SHADER_FRAGMENT));
   for (unsigned i = 0; i < count; ++i)
      keyed &= infos[i].embedded_sampler_count == 0 &&
         !(infos[i].nir->xfb_info && infos[i].nir->xfb_info->output_count);
   keyed &= !state || !state->rs || state->rs->polygon_mode == VK_POLYGON_MODE_FILL;
   struct blob keys;
   blob_init(&keys);
   VkShaderStageFlags stages = 0;
   for (unsigned i = 0; i < count && keyed; ++i) {
      uint8_t stage_key[32];
      stages |= mesa_to_vk_shader_stage(infos[i].stage);
      keyed = msc_cache_key(dev->msc->cache, &infos[i], state,
                            msc_shader_emulation(dev, &infos[i]), stage_key);
      if (keyed)
         blob_write_bytes(&keys, stage_key, sizeof(stage_key));
   }
   if (keyed) {
      blake3_hash state_key;
      dev->vk.shader_ops->hash_state(dev->vk.physical, state,
         &dev->vk.enabled_features, stages, state_key);
      blob_write_bytes(&keys, state_key, sizeof(state_key));
      keyed = !keys.out_of_memory && keys.size <= UINT32_MAX;
      if (keyed)
         CC_SHA256(keys.data, keys.size, key);
   }
   blob_finish(&keys);
   VkResult result = kk_prepare_pending_shaders(dev, count, infos, state, alloc, out);
   if (result != VK_SUCCESS) {
      msc_future_destroy(data);
      return result;
   }
   msc_future_event(data, "enqueue", VK_SUCCESS, 0);
   struct kk_future *job = kk_future_submit(dev->msc->future_pool,
      keyed ? key : NULL, count == 1 && infos[0].stage == MESA_SHADER_COMPUTE,
      data, msc_future_run, msc_future_destroy);
   if (!job) {
      for (unsigned i = 0; i < count; ++i) {
         out[i]->ops->destroy(&dev->vk, out[i], alloc);
         out[i] = NULL;
      }
      return VK_ERROR_OUT_OF_HOST_MEMORY;
   }
   for (unsigned i = 0; i < count; ++i) {
      struct kk_shader *s = container_of(out[i], struct kk_shader, vk);
      s->future = job;
      s->future_stage = i;
      if (i)
         kk_future_ref(job);
   }
   return VK_SUCCESS;
}

void
kk_msc_future_unref(struct kk_shader *shader)
{
   kk_future_unref(shader->future);
   shader->future = NULL;
}

VkResult
kk_msc_future_status(struct kk_shader *shader, bool wait)
{
   struct kk_future *job = shader->future;
   if (!job)
      return VK_SUCCESS;
   if (wait) {
      return kk_future_wait(job, debug_get_option_msc_pipeline_promote());
   }
   int32_t result;
   return kk_future_ready_result(job, &result) ? result : VK_NOT_READY;
}

struct kk_shader *
kk_msc_future_resolve(struct kk_cmd_buffer *cmd, struct kk_shader *shader,
                      const char *reason)
{
   if (!shader || !shader->future)
      return shader;
   struct kk_future *job = shader->future;
   struct kk_msc_future_data *data = job->data;
   int32_t ready;
   if (kk_future_ready_result(job, &ready) && ready == VK_SUCCESS) {
      if (!__atomic_exchange_n(&data->first_use_recorded, 1, __ATOMIC_ACQ_REL))
         msc_future_use_event(data, "ready", VK_SUCCESS, 0, "ready", cmd);
      uint64_t zero = 0, now = os_time_get_nano();
      __atomic_compare_exchange_n(&data->first_use_ns, &zero, now, false,
                                  __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE);
      return container_of(data->out[shader->future_stage], struct kk_shader, vk);
   }
   __atomic_store_n(&data->first_use_recorded, 1, __ATOMIC_RELEASE);
   int64_t started = os_time_get_nano();
   VkResult result = kk_msc_future_status(shader, true);
   msc_future_use_event(data, "wait", result, os_time_get_nano() - started,
                        reason ? reason : "other-caller", cmd);
   if (result != VK_SUCCESS) {
      vk_command_buffer_set_error(&cmd->vk, VK_ERROR_DEVICE_LOST);
      vk_device_set_lost(&data->dev->vk, "deferred pipeline compilation failed (%d)", result);
      return NULL;
   }
   uint64_t zero = 0, now = os_time_get_nano();
   __atomic_compare_exchange_n(&data->first_use_ns, &zero, now, false,
                               __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE);
   return container_of(data->out[shader->future_stage], struct kk_shader, vk);
}

#include "kk_draw_skip.h"
