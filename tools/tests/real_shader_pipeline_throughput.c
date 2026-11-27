// Based on the 2026-10-20 converter comparison probe. Run the identical
// corpus natively and in the guest; module and pipeline timings are separate.
// This compiles real shaders but does not dispatch/qualify their results.
// Time vkCreateShaderModule + vkCreateComputePipelines on the pinned
// KosmicKrisp driver for SPIR-V compute shaders. Descriptor set layouts are
// reflected from the SPIR-V so the pipeline layout matches the shader.
#define _POSIX_C_SOURCE 200809L
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <pthread.h>
#include <vulkan/vulkan.h>

static double now_ms(void) {
   struct timespec ts;
   clock_gettime(CLOCK_MONOTONIC, &ts);
   return (double)ts.tv_sec * 1000.0 + (double)ts.tv_nsec / 1e6;
}

#define MAXID 65536
typedef struct { int op; unsigned a[8]; } TypeInfo;
static TypeInfo ty[MAXID];
static int dset[MAXID], dbind[MAXID], block[MAXID], bufblock[MAXID];
static unsigned constval[MAXID];

typedef struct { unsigned set, binding, count; VkDescriptorType type; } Binding;

static VkDescriptorType desc_type(unsigned sc, unsigned t) {
   while (ty[t].op == 28 || ty[t].op == 29) t = ty[t].a[0];
   switch (ty[t].op) {
   case 25: { unsigned dim = ty[t].a[1], sampled = ty[t].a[5];
      if (dim == 5) return sampled == 2 ? VK_DESCRIPTOR_TYPE_STORAGE_TEXEL_BUFFER : VK_DESCRIPTOR_TYPE_UNIFORM_TEXEL_BUFFER;
      return sampled == 2 ? VK_DESCRIPTOR_TYPE_STORAGE_IMAGE : VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE; }
   case 26: return VK_DESCRIPTOR_TYPE_SAMPLER;
   case 27: return VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER;
   case 5341: return VK_DESCRIPTOR_TYPE_ACCELERATION_STRUCTURE_KHR;
   case 30:
      if (sc == 12 || bufblock[t]) return VK_DESCRIPTOR_TYPE_STORAGE_BUFFER;
      return VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER;
   }
   return VK_DESCRIPTOR_TYPE_MAX_ENUM;
}

static unsigned reflect(const unsigned *w, size_t n, Binding *out, int *push) {
   memset(ty, 0, sizeof(ty)); memset(block, 0, sizeof(block)); memset(bufblock, 0, sizeof(bufblock));
   for (int i = 0; i < MAXID; i++) dset[i] = dbind[i] = -1;
   unsigned nb = 0; *push = 0;
   struct { unsigned id, ptr, sc; } vars[4096]; unsigned nv = 0;
   for (size_t i = 5; i < n;) {
      unsigned op = w[i] & 0xffff, len = w[i] >> 16;
      if (!len) break;
      const unsigned *o = w + i + 1;
      switch (op) {
      case 71: if (o[0] < MAXID) { if (o[1] == 34) dset[o[0]] = o[2]; else if (o[1] == 33) dbind[o[0]] = o[2];
                                   else if (o[1] == 2) block[o[0]] = 1; else if (o[1] == 3) bufblock[o[0]] = 1; } break;
      case 43: if (o[1] < MAXID) constval[o[1]] = o[2]; break;
      case 25: case 26: case 27: case 28: case 29: case 30: case 32: case 5341:
         if (o[0] < MAXID) { ty[o[0]].op = op; for (unsigned k = 0; k < 8 && k + 1 < len - 1 + 1 && k + 1 < len; k++) ty[o[0]].a[k] = o[k + 1]; }
         break;
      case 59: if (nv < 4096) { vars[nv].ptr = o[0]; vars[nv].id = o[1]; vars[nv].sc = o[2]; nv++; } break;
      }
      i += len;
   }
   for (unsigned v = 0; v < nv; v++) {
      unsigned sc = vars[v].sc, id = vars[v].id;
      if (sc == 9) { *push = 1; continue; }
      if (sc != 0 && sc != 2 && sc != 12) continue;
      if (dset[id] < 0 || dbind[id] < 0) continue;
      unsigned pointee = ty[vars[v].ptr].a[1];
      unsigned count = 1, t = pointee;
      if (ty[t].op == 28) count = constval[ty[t].a[1]];
      else if (ty[t].op == 29) count = 1024;
      VkDescriptorType dt = desc_type(sc, t);
      if (dt == VK_DESCRIPTOR_TYPE_MAX_ENUM) continue;
      out[nb++] = (Binding){ (unsigned)dset[id], (unsigned)dbind[id], count ? count : 1, dt };
   }
   return nb;
}

#include <pthread.h>
typedef struct { const char *path; unsigned *words; size_t nwords; VkPipelineLayout layout; double module_ms, ms; VkResult result; } Job;
static VkDevice g_dev; static Job *g_jobs; static int g_n; static int g_next;
static void *worker(void *arg) {
   (void)arg;
   for (;;) {
      int i = __atomic_fetch_add(&g_next, 1, __ATOMIC_RELAXED);
      if (i >= g_n) return NULL;
      Job *j = &g_jobs[i];
      double t0 = now_ms();
      VkShaderModuleCreateInfo smci = { VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO, .codeSize = j->nwords * 4, .pCode = j->words };
      VkShaderModule sm = VK_NULL_HANDLE;
      j->result = vkCreateShaderModule(g_dev, &smci, NULL, &sm);
      j->module_ms = now_ms() - t0;
      if (j->result != VK_SUCCESS) continue;
      VkComputePipelineCreateInfo cpci = { VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
         .stage = { VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_COMPUTE_BIT, .module = sm, .pName = "main" },
         .layout = j->layout };
      VkPipeline p = VK_NULL_HANDLE;
      t0 = now_ms();
      j->result = vkCreateComputePipelines(g_dev, VK_NULL_HANDLE, 1, &cpci, NULL, &p);
      j->ms = now_ms() - t0;
      if (p) vkDestroyPipeline(g_dev, p, NULL);
      vkDestroyShaderModule(g_dev, sm, NULL);
   }
}

int main(int argc, char **argv) {
   if (argc < 2) { fprintf(stderr, "usage: kk_probe file.comp.spv...\n"); return 2; }
   VkApplicationInfo app = { VK_STRUCTURE_TYPE_APPLICATION_INFO, .apiVersion = VK_API_VERSION_1_3 };
   VkInstanceCreateInfo ici = { VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo = &app };
#ifdef __APPLE__
   const char *iext[] = { VK_KHR_PORTABILITY_ENUMERATION_EXTENSION_NAME };
   ici.flags = VK_INSTANCE_CREATE_ENUMERATE_PORTABILITY_BIT_KHR;
   ici.enabledExtensionCount = 1;
   ici.ppEnabledExtensionNames = iext;
#endif
   VkInstance inst; if (vkCreateInstance(&ici, NULL, &inst)) { fprintf(stderr, "instance failed\n"); return 1; }
   uint32_t pc = 1; VkPhysicalDevice pd; vkEnumeratePhysicalDevices(inst, &pc, &pd);
   VkPhysicalDeviceDriverProperties drv = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES };
   VkPhysicalDeviceProperties2 props = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, &drv };
   vkGetPhysicalDeviceProperties2(pd, &props);
   fprintf(stderr, "driver: %s %s\n", drv.driverName, drv.driverInfo);
   VkPhysicalDeviceVulkan13Features f13 = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES };
   VkPhysicalDeviceVulkan12Features f12 = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES, &f13 };
   VkPhysicalDeviceVulkan11Features f11 = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES, &f12 };
   VkPhysicalDeviceFeatures2 f2 = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2, &f11 };
   vkGetPhysicalDeviceFeatures2(pd, &f2);
   uint32_t ne = 0; vkEnumerateDeviceExtensionProperties(pd, NULL, &ne, NULL);
   VkExtensionProperties *ep = calloc(ne, sizeof(*ep)); vkEnumerateDeviceExtensionProperties(pd, NULL, &ne, ep);
   const char **en = calloc(ne, sizeof(char *)); uint32_t nen = 0;
   for (uint32_t i = 0; i < ne; i++) if (!strstr(ep[i].extensionName, "VK_EXT_descriptor_buffer")) en[nen++] = ep[i].extensionName;
   float prio = 1; VkDeviceQueueCreateInfo qci = { VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, .queueCount = 1, .pQueuePriorities = &prio };
   VkDeviceCreateInfo dci = { VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, &f2, .queueCreateInfoCount = 1, .pQueueCreateInfos = &qci,
                              .enabledExtensionCount = nen, .ppEnabledExtensionNames = en };
   VkDevice dev; VkResult r = vkCreateDevice(pd, &dci, NULL, &dev);
   if (r) { fprintf(stderr, "device failed %d\n", r); return 1; }
   int nf = argc - 1;
   Job *jobs = calloc(nf, sizeof(Job));
   static unsigned words[1 << 22]; static Binding b[4096];
   for (int f = 0; f < nf; f++) {
      FILE *fp = fopen(argv[f + 1], "rb");
      if (!fp) { perror(argv[f + 1]); return 2; }
      size_t n = fread(words, 4, 1 << 22, fp); fclose(fp);
      if (n < 5 || words[0] != 0x07230203 || words[3] > MAXID) return 2;
      jobs[f].path = argv[f + 1]; jobs[f].nwords = n; jobs[f].words = malloc(n * 4); memcpy(jobs[f].words, words, n * 4);
      int push; unsigned nb = reflect(words, n, b, &push);
      unsigned maxset = 0;
      for (unsigned i = 0; i < nb; i++) if (b[i].set + 1 > maxset) maxset = b[i].set + 1;
      if (maxset > 8) maxset = 8;
      VkDescriptorSetLayout sl[8] = {0};
      for (unsigned s = 0; s < maxset; s++) {
         VkDescriptorSetLayoutBinding lb[512]; VkDescriptorBindingFlags fl[512]; unsigned c = 0;
         for (unsigned i = 0; i < nb && c < 512; i++) if (b[i].set == s) {
            lb[c] = (VkDescriptorSetLayoutBinding){ b[i].binding, b[i].type, b[i].count, VK_SHADER_STAGE_COMPUTE_BIT, NULL };
            fl[c] = VK_DESCRIPTOR_BINDING_PARTIALLY_BOUND_BIT; c++; }
         VkDescriptorSetLayoutBindingFlagsCreateInfo bf = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_BINDING_FLAGS_CREATE_INFO, NULL, c, fl };
         VkDescriptorSetLayoutCreateInfo lci = { VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, &bf, 0, c, lb };
         if (vkCreateDescriptorSetLayout(dev, &lci, NULL, &sl[s]) != VK_SUCCESS) return 1;
      }
      VkPushConstantRange pr = { VK_SHADER_STAGE_COMPUTE_BIT, 0, props.properties.limits.maxPushConstantsSize };
      VkPipelineLayoutCreateInfo plci = { VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO, .setLayoutCount = maxset, .pSetLayouts = sl,
                                          .pushConstantRangeCount = push ? 1 : 0, .pPushConstantRanges = &pr };
      if (vkCreatePipelineLayout(dev, &plci, NULL, &jobs[f].layout) != VK_SUCCESS) return 1;
      for (unsigned s = 0; s < maxset; s++) vkDestroyDescriptorSetLayout(dev, sl[s], NULL);
   }
   g_dev = dev; g_jobs = jobs; g_n = nf;
   int threads = getenv("PROBE_THREADS") ? atoi(getenv("PROBE_THREADS")) : 1;
   if (threads < 1 || threads > 64) return 2;
   pthread_t th[64];
   double w0 = now_ms();
   for (int i = 0; i < threads; i++) if (pthread_create(&th[i], NULL, worker, NULL)) return 1;
   for (int i = 0; i < threads; i++) pthread_join(th[i], NULL);
   double wall = now_ms() - w0;
   printf("file,stage,ok,module_ms,pipeline_ms,total_ms,result\n");
   for (int f = 0; f < nf; f++) {
      const char *base = strrchr(jobs[f].path, '/');
      printf("%s,comp,%d,%.3f,%.3f,%.3f,%d\n", base ? base + 1 : jobs[f].path, jobs[f].result == VK_SUCCESS, jobs[f].module_ms, jobs[f].ms, jobs[f].module_ms + jobs[f].ms, jobs[f].result);
      vkDestroyPipelineLayout(dev, jobs[f].layout, NULL);
      free(jobs[f].words);
   }
   printf("#wall_ms=%.1f threads=%d shaders=%d\n", wall, threads, nf);
   vkDestroyDevice(dev, NULL); vkDestroyInstance(inst, NULL);
   free(jobs); free(en); free(ep);
   return 0;
}
