/* SPDX-License-Identifier: MIT. Assisted-by: LLM.
 * Real GPU test: clear survives a skipped draw; repeat submission re-encodes
 * the original command buffer and restores its draw after the future is ready.
 * The existing colour oracle checks every pixel of that final submission.
 */
#define _POSIX_C_SOURCE 200809L
#ifdef LIMEN_USE_VOLK
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>
#include "volk.h"
#endif
#define main existing_shader_control_main
#define color_control baseline_color_control
#include "shader_pipelines.c"
#undef main
#undef color_control
#include <time.h>
#include <assert.h>
#include <stdbool.h>

static uint32_t *mapped;
static VkCommandBuffer recorded;
static unsigned test_index;
static bool should_skip, use_query, synchronous_baseline;
static bool precise_query, statistics_query;
static bool skip_occlusion;
static bool protect_targets;
static bool explicit_clear;
static VkQueryPool queries;
static VkDevice test_device;
static VkSemaphore frame_marker;
static uint64_t frame_count;
static uint64_t draw_elapsed_ns;

static uint64_t now_ns(void) {
    struct timespec ts; assert(!clock_gettime(CLOCK_MONOTONIC, &ts));
    return (uint64_t)ts.tv_sec * 1000000000ull + ts.tv_nsec;
}
static VkResult map_pixels(VkDevice d, VkDeviceMemory m, VkDeviceSize o,
                          VkDeviceSize n, VkMemoryMapFlags f, void **p) {
    VkResult r = vkMapMemory(d,m,o,n,f,p); if (r == VK_SUCCESS) mapped = *p; return r;
}
static void draw(VkCommandBuffer cmd, uint32_t n, uint32_t instances,
                 uint32_t first, uint32_t first_instance) {
    if (use_query) {
        vkCmdBeginQuery(cmd, queries, 0, precise_query ? VK_QUERY_CONTROL_PRECISE_BIT : 0);
    }
    uint64_t start = now_ns();
    if (!explicit_clear) vkCmdDraw(cmd,n,instances,first,first_instance);
    draw_elapsed_ns = now_ns()-start;
    if (use_query) vkCmdEndQuery(cmd, queries, 0);
}
static void begin_pass(VkCommandBuffer cmd, const VkRenderPassBeginInfo *info,
                       VkSubpassContents contents) {
    if (use_query) vkCmdResetQueryPool(cmd, queries, 0, 1);
    vkCmdBeginRenderPass(cmd,info,contents);
    if (explicit_clear) {
        VkClearAttachment clear = {.aspectMask=VK_IMAGE_ASPECT_COLOR_BIT,.colorAttachment=0,
            .clearValue={.color={.uint32={11,0,0,0}}}};
        VkClearRect rect = {.rect={{0,0},{4,4}},.layerCount=1};
        vkCmdClearAttachments(cmd,1,&clear,1,&rect);
    }
}
static VkResult submit(VkQueue q, uint32_t n, const VkSubmitInfo *info, VkFence f) {
    assert(n == 1 && info->commandBufferCount == 1);
    recorded = info->pCommandBuffers[0];
    return vkQueueSubmit(q,n,info,f);
}
static VkResult wait_and_repeat(VkQueue queue) {
    VkResult r = vkQueueWaitIdle(queue); if (r != VK_SUCCESS) return r;
    if (test_index == 0) {
        bool omitted = should_skip && !protect_targets &&
            (!use_query || (skip_occlusion && !statistics_query));
        uint32_t expected = omitted ? 9 : 37;
        if (explicit_clear) expected = 11;
        for (unsigned i = 0; i < 16; ++i) assert(mapped[i] == expected);
#ifndef LIMEN_USE_VOLK
        if (!explicit_clear && !synchronous_baseline) {
            if (omitted) assert(draw_elapsed_ns < 100000000ull);
            else assert(draw_elapsed_ns > 150000000ull);
        }
#endif
        printf("DRAW_SKIP:first_pixels=%u draw_ms=%.3f query=%d\n",expected,draw_elapsed_ns/1e6,use_query);
        if (use_query) {
            uint64_t samples = UINT64_MAX;
            CHECK(vkGetQueryPoolResults(test_device,queries,0,1,sizeof(samples),&samples,
                sizeof(samples),VK_QUERY_RESULT_64_BIT|VK_QUERY_RESULT_WAIT_BIT));
            if (omitted) assert(samples == 0);
            else if (precise_query) assert(samples == 16);
            else if (statistics_query) assert(samples == 3);
            else assert(samples > 0);
            printf("DRAW_SKIP:first_query=%llu omitted=%d\n",(unsigned long long)samples,omitted);
        }
    }
    /* Diagnostic device-idle drain completes compile futures as well as GPU
     * work. Queue idle alone deliberately does not wait for skipped work.
     * No re-record in
     * the test: the driver's repeat-submit path must restore the skipped draw. */
    CHECK(vkDeviceWaitIdle(test_device));
    VkSubmitInfo info = { .sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,
        .commandBufferCount=1,.pCommandBuffers=&recorded };
    CHECK(vkQueueSubmit(queue,1,&info,VK_NULL_HANDLE));
    CHECK(vkQueueWaitIdle(queue));
    if (use_query) {
        uint64_t visible = 0;
        CHECK(vkGetQueryPoolResults(test_device,queries,0,1,sizeof(visible),&visible,
            sizeof(visible),VK_QUERY_RESULT_64_BIT|VK_QUERY_RESULT_WAIT_BIT));
        /* Boolean, precise and IA-statistics queries keep their results exact. */
        assert(visible > 0);
        if (precise_query) assert(visible == 16);
        if (statistics_query) assert(visible == 3);
    }
    if (frame_marker) {
        VkSemaphoreSignalInfo signal = {.sType=VK_STRUCTURE_TYPE_SEMAPHORE_SIGNAL_INFO,
            .semaphore=frame_marker,.value=UINT64_C(0x4c494d4500000000)+ ++frame_count};
        CHECK(vkSignalSemaphore(test_device,&signal));
    }
    ++test_index;
    return VK_SUCCESS;
}
#define vkMapMemory map_pixels
#define vkCmdBeginRenderPass begin_pass
#define vkCmdDraw draw
#define vkQueueSubmit submit
#define vkQueueWaitIdle wait_and_repeat
#define LIMEN_COLOR_CONTROL_EXPECTED(t) (explicit_clear ? 11 : ((t) == 1 ? 9 : 37))
#include "pipeline_color_control.h"
#undef LIMEN_COLOR_CONTROL_EXPECTED
#undef vkMapMemory
#undef vkCmdBeginRenderPass
#undef vkCmdDraw
#undef vkQueueSubmit
#undef vkQueueWaitIdle

int main(int argc,char **argv) {
    if (argc != 5) return 2;
#ifdef LIMEN_USE_VOLK
    CHECK(volkInitialize());
#endif
    should_skip = strcmp(argv[3],"off") != 0;
    /* The blocking baseline finishes creation before draw. The artificial
     * deferred-worker delay therefore isn't a draw-time expectation there. */
    synchronous_baseline = !strcmp(argv[4], "sync");
    assert(!synchronous_baseline || !should_skip);
    use_query = !strcmp(argv[4],"query");
    precise_query = !strcmp(argv[4],"precise") || !strcmp(argv[4],"fail-precise");
    statistics_query = !strcmp(argv[4],"statistics");
    use_query |= precise_query || statistics_query;
    protect_targets = !strcmp(argv[4],"frames");
    explicit_clear = !strcmp(argv[4],"clear");
    bool other = !strcmp(argv[4],"other");
    const char *app_name = other ? "OtherGame.exe" : "Warframe.x64.exe";
    skip_occlusion = getenv("LIMEN_KK_DRAW_SKIP_OCCLUSION") &&
        !strcmp(getenv("LIMEN_KK_DRAW_SKIP_OCCLUSION"),"1");
    if (!strcmp(argv[4],"fail") || !strcmp(argv[4],"fail-precise")) setenv("LIMEN_KK_PIPELINE_TEST_FAIL_APP",app_name,1);
    setenv("LIMEN_KK_DRAW_SKIP",argv[3],1);
    setenv("LIMEN_KK_DRAW_SKIP_WAIT_MS","10",1);
    setenv("LIMEN_KK_DRAW_SKIP_MIN_FRAMES",protect_targets ? "2" : "0",1);
    setenv("LIMEN_KK_PIPELINE_TEST_DELAY_APP",app_name,1);
    setenv("LIMEN_KK_PIPELINE_TEST_DELAY_MS","250",1);
    setenv("LIMEN_KK_FUTURE_WAIT_IDLE","1",1);
    setenv("LIMEN_SHADER_INTEGER_NO_BLEND","1",1);
    VkApplicationInfo app={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,
        .pApplicationName=app_name,.apiVersion=VK_API_VERSION_1_3};
    VkInstanceCreateInfo ici={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,.pApplicationInfo=&app};
    VkInstance instance;CHECK(vkCreateInstance(&ici,NULL,&instance));
#ifdef LIMEN_USE_VOLK
    volkLoadInstance(instance);
#endif
    uint32_t count=1;VkPhysicalDevice physical;CHECK(vkEnumeratePhysicalDevices(instance,&count,&physical));
    const char *expect_gpl = getenv("LIMEN_EXPECT_GPL");
    if (expect_gpl) {
        uint32_t extension_count = 0;
        CHECK(vkEnumerateDeviceExtensionProperties(physical, NULL, &extension_count, NULL));
        VkExtensionProperties *extensions = calloc(extension_count, sizeof(*extensions));
        assert(extensions);
        CHECK(vkEnumerateDeviceExtensionProperties(physical, NULL, &extension_count, extensions));
        bool found = false;
        for (uint32_t i = 0; i < extension_count; ++i)
            found |= !strcmp(extensions[i].extensionName, "VK_EXT_graphics_pipeline_library");
        free(extensions);
        assert(found == !strcmp(expect_gpl, "1"));
        fprintf(stderr, "LIMEN_GPL_POLICY_CONTROL:application=%s expected=%s actual=%u\n", app_name, expect_gpl, found);
    }
    uint32_t families=0;vkGetPhysicalDeviceQueueFamilyProperties(physical,&families,NULL);
    VkQueueFamilyProperties *props=calloc(families,sizeof(*props));assert(props);
    vkGetPhysicalDeviceQueueFamilyProperties(physical,&families,props);
    uint32_t family=0;while(family<families && !(props[family].queueFlags & VK_QUEUE_GRAPHICS_BIT))++family;
    free(props);assert(family<families);
    float priority=1;
    VkDeviceQueueCreateInfo qci={.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        .queueFamilyIndex=family,.queueCount=1,.pQueuePriorities=&priority};
    VkPhysicalDeviceTimelineSemaphoreFeatures timeline={
        .sType=VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES,.timelineSemaphore=VK_TRUE};
    VkPhysicalDeviceFeatures enabled={.occlusionQueryPrecise=precise_query,
        .pipelineStatisticsQuery=statistics_query};
    VkDeviceCreateInfo dci={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,.pNext=&timeline,
        .queueCreateInfoCount=1,.pQueueCreateInfos=&qci,.pEnabledFeatures=&enabled};
    VkDevice device;CHECK(vkCreateDevice(physical,&dci,NULL,&device));
#ifdef LIMEN_USE_VOLK
    volkLoadDevice(device);
#endif
    test_device = device;
    if (protect_targets) {
        VkSemaphoreTypeCreateInfo type={.sType=VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO,
            .semaphoreType=VK_SEMAPHORE_TYPE_TIMELINE,.initialValue=UINT64_C(0x4c494d4500000000)};
        VkSemaphoreCreateInfo info={.sType=VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO,.pNext=&type};
        CHECK(vkCreateSemaphore(device,&info,NULL,&frame_marker));
    }
    VkQueryPoolCreateInfo qi={.sType=VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO,
        .queryType=statistics_query ? VK_QUERY_TYPE_PIPELINE_STATISTICS : VK_QUERY_TYPE_OCCLUSION,
        .queryCount=1,.pipelineStatistics=statistics_query ? VK_QUERY_PIPELINE_STATISTIC_INPUT_ASSEMBLY_VERTICES_BIT : 0};
    if(use_query)CHECK(vkCreateQueryPool(device,&qi,NULL,&queries));
    color_control(physical,device,family,argv[1],argv[2]);
    if(use_query)vkDestroyQueryPool(device,queries,NULL);
    if(frame_marker)vkDestroySemaphore(device,frame_marker,NULL);
    vkDestroyDevice(device,NULL);vkDestroyInstance(instance,NULL);
    puts("DRAW_SKIP:clear, barrier, copy, restored repeated command buffer and colour oracle pass");
    return 0;
}
