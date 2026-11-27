#!/usr/bin/env python3
"""Derive one bounded descriptor-pressure case without changing the canonical suite.

Generated-by: LLM
Assisted-by: LLM
"""
import argparse
import hashlib
import json
from pathlib import Path

BASE_SHA256 = "b424390f0cdaf6999d9b7958b6f8f259e83ef7ef2c70b775684d130f629ffa36"
p = argparse.ArgumentParser(description=__doc__)
p.add_argument("--base", type=Path, default=Path(__file__).resolve().parents[1] / "gfxsuite.c")
p.add_argument("--out", type=Path, required=True)
a = p.parse_args()
original = a.base.read_bytes()
if hashlib.sha256(original).hexdigest() != BASE_SHA256:
    raise SystemExit("Canonical source differs from the reviewed base. Review/rebase this generator before use.")
a.out.mkdir(parents=True, exist_ok=True)
target = a.out / "gfxsuite-descriptor-pressure.c"
if target.resolve() == a.base.resolve():
    raise SystemExit("Generated source must be separate from canonical gfxsuite.c")
text = original.decode()
changes = []

def change(label, old, new):
    global text
    if text.count(old) != 1:
        raise SystemExit(f"{label}: expected one source anchor, found {text.count(old)}")
    text = text.replace(old, new)
    changes.append({"label": label, "old_sha256": hashlib.sha256(old.encode()).hexdigest(),
                    "new_sha256": hashlib.sha256(new.encode()).hexdigest()})

change("bounded parameters", "static uint32_t warmup_ms = 750;", r'''static uint32_t warmup_ms = 750;
/* Extra descriptors are initialized, bound, shader-unused read-only views.
 * They vary runtime resource-proof work without changing shader/GPU arithmetic. */
enum { PRESSURE_MAX = 64 };
static uint32_t pressure_count = 1, pressure_draws = 64, pressure_limit;
static VkImageView pressure_views[PRESSURE_MAX];
static uint32_t pressure_env(const char *name, uint32_t fallback, uint32_t maximum) {
   const char *text = getenv(name);
   if (!text) return fallback;
   char *end = NULL;
   unsigned long value = strtoul(text, &end, 10);
   if (!*text || *end || *text == '-' || value < 1 || value > maximum) {
      fprintf(stderr, "%s must be in [1,%u]\n", name, maximum);
      exit(2);
   }
   return (uint32_t)value;
}''')
change("case id", "COMPUTE_FEEDS, COMPUTE_MANY,\n", "COMPUTE_FEEDS, COMPUTE_MANY, DESCRIPTOR_PRESSURE,\n")
change("case description", '   {"compute_many", "compute", "64 light dispatches", COMPUTE_MANY},',
       '   {"descriptor_pressure", "diagnostic", "initialized descriptor arrays, pending compute and repeated disjoint draws", DESCRIPTOR_PRESSURE},\n'
       '   {"compute_many", "compute", "64 light dispatches", COMPUTE_MANY},')
change("parameters", "   work_scale = cs->work ? cs->work : 1;",
       '''   if (cs->id == DESCRIPTOR_PRESSURE) {
      pressure_count = pressure_env("GFXSUITE_PRESSURE_DESCRIPTORS", 16, PRESSURE_MAX);
      pressure_draws = pressure_env("GFXSUITE_PRESSURE_DRAWS", 64, 128);
   }
   work_scale = cs->work ? cs->work : 1;''')
change("reported descriptor limits", "   VkPhysicalDeviceFeatures features; vkGetPhysicalDeviceFeatures(phys, &features);", r'''   VkPhysicalDeviceFeatures features; vkGetPhysicalDeviceFeatures(phys, &features);
   const VkPhysicalDeviceLimits *limits = &props.properties.limits;
   pressure_limit = limits->maxPerStageDescriptorSampledImages;
#define PRESSURE_MIN(v) do { if ((v) < pressure_limit) pressure_limit = (v); } while (0)
   PRESSURE_MIN(limits->maxPerStageDescriptorSamplers);
   PRESSURE_MIN(limits->maxDescriptorSetSampledImages);
   PRESSURE_MIN(limits->maxDescriptorSetSamplers);
   PRESSURE_MIN(limits->maxPerStageResources > 2 ? (limits->maxPerStageResources - 2) / 2 : 0);
#undef PRESSURE_MIN
   if (pressure_count > pressure_limit) {
      printf("{\"case\":\"%s\",\"skipped\":\"descriptor limit\",\"requested\":%u,\"limit\":%u}\n",
             cs->name, pressure_count, pressure_limit);
      vkDestroyInstance(inst, NULL);
      return 3;
   }''')
change("pressure image storage", "static struct image color0, depth0, depth1, atlas, tex, tex_upload, store;",
       "static struct image color0, depth0, depth1, atlas, tex, tex_upload, store;\nstatic struct image pressure_images[PRESSURE_MAX];")
change("create distinct images and views", "   rp_clear = render_pass(VK_FORMAT_R8G8B8A8_UNORM, VK_ATTACHMENT_LOAD_OP_CLEAR);",
       '''   for (uint32_t d = 0; d < pressure_count; d++) {
      pressure_images[d] = image(VK_FORMAT_R8G8B8A8_UNORM, 8, 8,
         VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_DST_BIT);
      pressure_views[d] = pressure_images[d].view;
   }
   rp_clear = render_pass(VK_FORMAT_R8G8B8A8_UNORM, VK_ATTACHMENT_LOAD_OP_CLEAR);''')
change("graphics descriptor array",
       "{2, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, VK_SHADER_STAGE_FRAGMENT_BIT}};",
       "{2, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, pressure_count, VK_SHADER_STAGE_FRAGMENT_BIT}};")
change("compute descriptor array",
       '''   CHECK(vkCreateDescriptorSetLayout(dev, &(VkDescriptorSetLayoutCreateInfo){ST(DESCRIPTOR_SET_LAYOUT_CREATE_INFO),
      .bindingCount = 1, .pBindings = &(VkDescriptorSetLayoutBinding){0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 1,
         VK_SHADER_STAGE_COMPUTE_BIT}}, NULL, &cdsl));''',
       '''   VkDescriptorSetLayoutBinding compute_bindings[2] = {
      {0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 1, VK_SHADER_STAGE_COMPUTE_BIT},
      {1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, pressure_count, VK_SHADER_STAGE_COMPUTE_BIT}};
   CHECK(vkCreateDescriptorSetLayout(dev, &(VkDescriptorSetLayoutCreateInfo){ST(DESCRIPTOR_SET_LAYOUT_CREATE_INFO),
      .bindingCount = 2, .pBindings = compute_bindings}, NULL, &cdsl));''')
change("pool capacity", "{VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 3}, {VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 1}",
       "{VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 4 * pressure_count}, {VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 1}")
change("initialize every graphics descriptor", "      VkWriteDescriptorSet writes[3] = {",
       '''      VkDescriptorImageInfo pressure_infos[PRESSURE_MAX];
      for (uint32_t d = 0; d < pressure_count; d++)
         pressure_infos[d] = (VkDescriptorImageInfo){sampler, i == 2 ? store.view : pressure_views[d],
            i == 2 ? VK_IMAGE_LAYOUT_GENERAL : VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
      VkWriteDescriptorSet writes[3] = {''')
change("write graphics array",
       '''         {ST(WRITE_DESCRIPTOR_SET), .dstSet = *sets[i], .dstBinding = 2, .descriptorCount = 1,
          .descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, .pImageInfo = &(VkDescriptorImageInfo){sampler,
             i == 2 ? store.view : tex.view, i == 2 ? VK_IMAGE_LAYOUT_GENERAL : VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL}}};''',
       '''         {ST(WRITE_DESCRIPTOR_SET), .dstSet = *sets[i], .dstBinding = 2, .descriptorCount = pressure_count,
          .descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, .pImageInfo = pressure_infos}};''')
change("initialize every compute descriptor", "   double t_compile = now_ms();",
       '''   VkDescriptorImageInfo compute_pressure[PRESSURE_MAX];
   for (uint32_t d = 0; d < pressure_count; d++)
      compute_pressure[d] = (VkDescriptorImageInfo){sampler, pressure_views[d], VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL};
   vkUpdateDescriptorSets(dev, 1, &(VkWriteDescriptorSet){ST(WRITE_DESCRIPTOR_SET), .dstSet = set_compute,
      .dstBinding = 1, .descriptorCount = pressure_count, .descriptorType = VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER,
      .pImageInfo = compute_pressure}, 0, NULL);

   double t_compile = now_ms();''')
change("initialize sampled image contents",
       "   /* LOAD always sees defined contents, including untouched atlas tiles. */",
       '''   for (uint32_t d = 0; d < pressure_count; d++) {
      transition(cmd, &pressure_images[d], VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL);
      vkCmdClearColorImage(cmd, pressure_images[d].image, VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL,
         &(VkClearColorValue){.float32 = {0.25f, 0.5f, 0.75f, 1.0f}}, 1,
         &(VkImageSubresourceRange){VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1});
      transition(cmd, &pressure_images[d], VK_IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL, VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL);
   }
   /* LOAD always sees defined contents, including untouched atlas tiles. */''')
change("bounded recorded work", "   case COMPUTE_ONLY: dispatch(cmd, COMPUTE_ITERS * work_scale); break;",
       '''   case DESCRIPTOR_PRESSURE:
      /* The compute output, sampled textures and depth target have distinct allocations.
       * Shared sampled views are read-only in both sets; no dependency is omitted. */
      dispatch(cmd, COMPUTE_ITERS);
      pass_begin(cmd, rpd_clear, fb_d1, 0, 0, D1, D1);
      bind_scene(cmd, p_depth, set_a, (struct pc){0, 0, 0.5f, 0});
      for (uint32_t d = 0; d < pressure_draws; d++)
         vkCmdDrawIndexed(cmd, 6, 1, quad_first_index, quad_vertex_base, 0);
      end_pass(cmd);
      break;
   case COMPUTE_ONLY: dispatch(cmd, COMPUTE_ITERS * work_scale); break;''')
change("read back compute output",
       "id == COMPUTE_ATLAS_TILE || id == COMPUTE_ATLAS_PRIOR || id == COMPUTE_FEEDS)",
       "id == COMPUTE_ATLAS_TILE || id == COMPUTE_ATLAS_PRIOR || id == COMPUTE_FEEDS || id == DESCRIPTOR_PRESSURE)")
change("read back render output",
       "id == COMPUTE_RENDER_BARRIER || id == PASS_ALTERNATE)",
       "id == COMPUTE_RENDER_BARRIER || id == PASS_ALTERNATE || id == DESCRIPTOR_PRESSURE)")
change("counts metadata", "   output_checksums(cs->id, cmds[0], fence);", r'''   if (cs->id == DESCRIPTOR_PRESSURE)
      printf("\"descriptor_pressure\":{\"sampled_descriptors_per_set\":%u,\"distinct_extra_views\":%u,"
             "\"sampled_texture_allocations\":%u,\"compute_storage_images\":1,\"draws_per_frame\":%u,"
             "\"dispatches_per_frame\":1,\"checked_descriptor_limit\":%u,"
             "\"extra_descriptors_shader_unused\":true,\"separate_compute_output\":true},",
             pressure_count, pressure_count, pressure_count, pressure_draws, pressure_limit);
   output_checksums(cs->id, cmds[0], fence);''')
change("destroy extra views",
       "   struct image *images[] = {&color0, &depth0, &depth1, &atlas, &tex, &tex_upload, &store};",
       '''   for (uint32_t d = 0; d < pressure_count; d++) {
      vkDestroyImageView(dev, pressure_images[d].view, NULL);
      vkDestroyImage(dev, pressure_images[d].image, NULL);
      vkFreeMemory(dev, pressure_images[d].memory, NULL);
   }
   struct image *images[] = {&color0, &depth0, &depth1, &atlas, &tex, &tex_upload, &store};''')
text = "/* Separate bounded diagnostic derived from canonical gfxsuite.c; not part of its 50-case results. */\n" + text
target.write_text(text)
receipt = {"base": str(a.base.resolve()), "base_sha256": BASE_SHA256, "output": str(target.resolve()),
           "output_sha256": hashlib.sha256(target.read_bytes()).hexdigest(),
           "generator_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
           "status": "source generated only; compilation and GPU validation are separate gates", "changes": changes}
(a.out / "source-receipt.json").write_text(json.dumps(receipt, indent=2) + "\n")
print(json.dumps(receipt, indent=2))
