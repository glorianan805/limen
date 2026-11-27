/* SPDX-License-Identifier: MIT
 * Assisted-by: LLM. Diagnostic identity only; excluded from compiler keys. */
DEBUG_GET_ONCE_BOOL_OPTION(msc_audit, "LIMEN_KK_MSC_AUDIT", false)
#define msc_audit_enabled debug_get_option_msc_audit

static void
msc_audit_lowering(nir_shader *nir, const char *phase)
{
   if (!msc_audit_enabled()) return;
   unsigned instructions = 0, textures = 0;
   nir_foreach_function_impl(impl, nir) {
      nir_foreach_block(block, impl) {
         nir_foreach_instr(instr, block) {
            ++instructions;
            textures += instr->type == nir_instr_type_tex;
         }
      }
   }
   fprintf(stderr, "LIMEN_MSC_LOWERING:worker=%u:timestamp-ns=%lld:stage=%u:phase=%s:instructions=%u:textures=%u\n",
           (unsigned)getpid(), (long long)os_time_get_nano(), nir->info.stage,
           phase, instructions, textures);
}

static void
msc_audit_stage(struct kk_device *dev, struct vk_shader_compile_info *info,
                uint32_t emulation, const uint8_t *key)
{
   if (!msc_audit_enabled()) return;
   uint64_t thread = 0;
   pthread_threadid_np(NULL, &thread);
   unsigned instructions = 0, textures = 0, uab = 0;
   nir_foreach_function_impl(impl, info->nir) {
      nir_foreach_block(block, impl) {
         nir_foreach_instr(instr, block) {
            ++instructions;
            textures += instr->type == nir_instr_type_tex;
         }
      }
   }
   for (unsigned s = 0; s < info->set_layout_count; ++s)
      if (info->set_layouts[s])
         uab |= !!(vk_to_kk_descriptor_set_layout(info->set_layouts[s])->flags &
                    VK_DESCRIPTOR_SET_LAYOUT_CREATE_UPDATE_AFTER_BIND_POOL_BIT);
   fprintf(stderr, "LIMEN_MSC_AUDIT:worker=%u:thread=%llu:future=%llu:stage=%u:key=%s:lean=%d:requested-lean=%s:prune=%d:view-min-lod-feature=%u:custom-border-feature=%u:sampler-minmax-feature=%u:emulation=%u:uab=%u:shader-flags=%u:compatibility=525:source-nir-instructions=%u:source-nir-textures=%u:observed-policy=%d:sparse-feature=%u\n",
           (unsigned)getpid(), (unsigned long long)thread,
           (unsigned long long)kk_pipeline_future_id, info->stage,
           key ? msc_key_string(key).UTF8String : "none", msc_lean(),
           getenv("LIMEN_KK_MSC_LEAN") ?: "unset", msc_prune(),
           dev->vk.enabled_features.minLod, dev->vk.enabled_features.customBorderColors,
           dev->vk.enabled_features.samplerFilterMinmax, emulation, uab,
           info->flags, instructions, textures, kk_msc_observed_enabled(),
           dev->vk.enabled_features.sparseBinding);
}

static void
msc_audit_air(dispatch_data_t data, const uint8_t *key)
{
   if (!msc_audit_enabled() || !key) return;
   const char *directory = getenv("LIMEN_KK_MSC_AUDIT_DIR");
   if (!directory || directory[0] != '/') return;
   NSString *root = [@(directory) stringByResolvingSymlinksInPath];
   if (![root containsString:@"/limen-diagnostics/"]) return;
   if (![[NSFileManager defaultManager] createDirectoryAtPath:root withIntermediateDirectories:YES
         attributes:@{NSFilePosixPermissions:@0700} error:NULL]) return;
   const void *bytes = NULL;
   size_t size = 0;
   dispatch_data_t mapped = dispatch_data_create_map(data, &bytes, &size);
   if (mapped) {
      [[NSData dataWithBytes:bytes length:size] writeToFile:
         [root stringByAppendingPathComponent:[msc_key_string(key) stringByAppendingString:@".metallib"]]
         atomically:YES];
      dispatch_release(mapped);
   }
}
