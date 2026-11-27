// Create-only replay of first-seen stream order, with the existing exact-device
// profile adapter. Never presents frames or sends input. Local diagnostic tool.
// Assisted-by: LLM. SPDX-License-Identifier: MIT
#include "device.hpp"
#include "fossilize.hpp"
#include "fossilize_db.hpp"
#include <atomic>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <fstream>
#include <memory>
#include <mutex>
#include <thread>
#include <vector>

namespace Fossilize {
bool limen_runtime_profile_accept_application(const VkApplicationInfo *app);
}
using namespace Fossilize;

static std::mutex log_mutex;
static std::mutex sampler_mutex;
static std::mutex drain_mutex;
static uint64_t clock_ns() {
    return std::chrono::duration_cast<std::chrono::nanoseconds>(
        std::chrono::steady_clock::now().time_since_epoch()).count();
}

struct Creator : StateCreatorInterface {
    VulkanDevice &device;
    bool initialize, valid = true;
    uint64_t sequence = 0;
    std::vector<VkSampler> samplers;
    std::vector<VkDescriptorSetLayout> sets;
    std::vector<VkPipelineLayout> layouts;
    std::vector<VkShaderModule> modules;
    std::vector<VkRenderPass> passes;
    std::vector<VkPipeline> pipelines;
    explicit Creator(VulkanDevice &d, bool init = false) : device(d), initialize(init) {}
    ~Creator() override {
        if (!device.get_device()) return;
        for (auto p : pipelines) vkDestroyPipeline(device.get_device(), p, nullptr);
        for (auto p : modules) vkDestroyShaderModule(device.get_device(), p, nullptr);
        for (auto p : layouts) vkDestroyPipelineLayout(device.get_device(), p, nullptr);
        for (auto p : sets) vkDestroyDescriptorSetLayout(device.get_device(), p, nullptr);
        for (auto p : passes) vkDestroyRenderPass(device.get_device(), p, nullptr);
        for (auto p : samplers) vkDestroySampler(device.get_device(), p, nullptr);
    }
    void set_application_info(Hash, const VkApplicationInfo *app,
                              const VkPhysicalDeviceFeatures2 *features) override {
        valid = valid && limen_runtime_profile_accept_application(app);
        if (valid && initialize) {
            VulkanDevice::Options options;
            options.application_info = app;
            options.features = features;
            valid = device.init_device(options);
            initialize = false;
        }
    }
    bool enqueue_create_sampler(Hash, const VkSamplerCreateInfo *info, VkSampler *out) override {
        // The shared device helper retains YCbCr conversions in a vector.
        std::lock_guard<std::mutex> lock(sampler_mutex);
        if (!valid || device.create_sampler_with_ycbcr_remap(info, out) != VK_SUCCESS) return valid = false;
        samplers.push_back(*out); return true;
    }
#define RESOURCE(method, Info, Handle, call, storage) \
    bool method(Hash, const Info *info, Handle *out) override { \
        if (!valid || call(device.get_device(), info, nullptr, out) != VK_SUCCESS) return valid = false; \
        storage.push_back(*out); return true; \
    }
    RESOURCE(enqueue_create_descriptor_set_layout, VkDescriptorSetLayoutCreateInfo, VkDescriptorSetLayout, vkCreateDescriptorSetLayout, sets)
    RESOURCE(enqueue_create_pipeline_layout, VkPipelineLayoutCreateInfo, VkPipelineLayout, vkCreatePipelineLayout, layouts)
    RESOURCE(enqueue_create_shader_module, VkShaderModuleCreateInfo, VkShaderModule, vkCreateShaderModule, modules)
    RESOURCE(enqueue_create_render_pass, VkRenderPassCreateInfo, VkRenderPass, vkCreateRenderPass, passes)
#undef RESOURCE
    bool enqueue_create_render_pass2(Hash, const VkRenderPassCreateInfo2 *info, VkRenderPass *out) override {
        auto create = vkCreateRenderPass2 ? vkCreateRenderPass2 : vkCreateRenderPass2KHR;
        if (!valid || !create || create(device.get_device(), info, nullptr, out) != VK_SUCCESS) return valid = false;
        passes.push_back(*out); return true;
    }
#define PIPELINE(method, Info, call, tag) \
    bool method(Hash hash, const Info *info, VkPipeline *out) override { \
        if (!valid) return false; \
        *out = VK_NULL_HANDLE; \
        auto begin = clock_ns(); \
        auto result = call(device.get_device(), VK_NULL_HANDLE, 1, info, nullptr, out); \
        auto end = clock_ns(); \
        { std::lock_guard<std::mutex> lock(log_mutex); \
          fprintf(stderr, "LIMEN_REPLAY_PIPELINE:{\"sequence\":%llu,\"tag\":%u,\"hash\":\"%016llx\",\"start_ns\":%llu,\"duration_ns\":%llu,\"result\":%d}\n", \
             (unsigned long long)sequence, unsigned(tag), (unsigned long long)hash, \
             (unsigned long long)begin, (unsigned long long)(end - begin), int(result)); } \
        if (*out) pipelines.push_back(*out); \
        return valid = result == VK_SUCCESS && *out != VK_NULL_HANDLE; \
    }
    PIPELINE(enqueue_create_graphics_pipeline, VkGraphicsPipelineCreateInfo, vkCreateGraphicsPipelines, RESOURCE_GRAPHICS_PIPELINE)
    PIPELINE(enqueue_create_compute_pipeline, VkComputePipelineCreateInfo, vkCreateComputePipelines, RESOURCE_COMPUTE_PIPELINE)
#undef PIPELINE
    bool enqueue_create_raytracing_pipeline(Hash, const VkRayTracingPipelineCreateInfoKHR *, VkPipeline *) override {
        return valid = false;
    }
};

static bool parse(StateReplayer &replayer, Creator &creator, DatabaseInterface &db, ResourceTag tag, Hash hash) {
    size_t size = 0;
    if (!db.read_entry(tag, hash, &size, nullptr, 0) || size > 128u * 1024 * 1024) return false;
    std::vector<uint8_t> data(size);
    return db.read_entry(tag, hash, &size, data.data(), 0) &&
        replayer.parse(creator, &db, data.data(), data.size()) && creator.valid;
}

int main(int argc, char **argv) {
    if (argc != 4) {
        fprintf(stderr, "usage: limen-ordered-replay DATABASE ORDER.tsv THREADS\n"); return 2;
    }
    char *end = nullptr;
    long threads = strtol(argv[3], &end, 10);
    if (!end || *end || threads < 1 || threads > 32) return 2;
    struct Item { ResourceTag tag; Hash hash; };
    std::vector<Item> order;
    std::ifstream stream(argv[2]);
    unsigned tag; Hash hash;
    while (stream >> tag >> std::hex >> hash >> std::dec) {
        if (tag != RESOURCE_GRAPHICS_PIPELINE && tag != RESOURCE_COMPUTE_PIPELINE) return 2;
        order.push_back({ResourceTag(tag), hash});
        if (order.size() > 1000000) return 2;
    }
    if (!stream.eof() || order.empty()) return 2;
    auto open = [&]() {
        return std::unique_ptr<DatabaseInterface>(create_stream_archive_database(argv[1], DatabaseMode::ReadOnly));
    };
    auto db = open();
    if (!db || !db->prepare()) return 2;
    size_t app_count = 0;
    if (!db->get_hash_list_for_resource_tag(RESOURCE_APPLICATION_INFO, &app_count, nullptr) || app_count != 1) return 2;
    Hash app;
    if (!db->get_hash_list_for_resource_tag(RESOURCE_APPLICATION_INFO, &app_count, &app)) return 2;
    VulkanDevice device;
    Creator bootstrap(device, true);
    StateReplayer init;
    if (!parse(init, bootstrap, *db, RESOURCE_APPLICATION_INFO, app)) return 1;
    std::atomic<bool> failed{false};
    std::atomic<size_t> next{0}, completed{0};
    std::vector<std::thread> workers;
    for (long t = 0; t < threads; t++) workers.emplace_back([&]() {
        auto local_db = open();
        Creator creator(device);
        StateReplayer replayer;
        if (!local_db || !local_db->prepare() || !parse(replayer, creator, *local_db, RESOURCE_APPLICATION_INFO, app)) {
            failed = true; return;
        }
        // StateReplayer resolves pipeline libraries recursively, but ordinary
        // layouts/modules must already have been replayed. Preparing these
        // objects does not create a pipeline or change pipeline call order.
        for (unsigned tag = RESOURCE_SAMPLER; tag <= RESOURCE_RENDER_PASS; tag++) {
            size_t count = 0;
            if (!local_db->get_hash_list_for_resource_tag(ResourceTag(tag), &count, nullptr)) {
                failed = true; return;
            }
            std::vector<Hash> hashes(count);
            if (!local_db->get_hash_list_for_resource_tag(ResourceTag(tag), &count, hashes.data())) {
                failed = true; return;
            }
            for (auto key : hashes) if (!parse(replayer, creator, *local_db, ResourceTag(tag), key)) {
                failed = true; return;
            }
        }
        if (getenv("LIMEN_REPLAY_PRIMARY_RING")) {
            // Venus marks threads which create descriptor pools as hot. Use
            // the real entry point to exercise that upstream heuristic; this
            // setup is outside the measured pipeline calls.
            VkDescriptorPoolSize size{VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER, 1};
            VkDescriptorPoolCreateInfo info{VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO};
            info.maxSets = 1;
            info.poolSizeCount = 1;
            info.pPoolSizes = &size;
            VkDescriptorPool pool = VK_NULL_HANDLE;
            auto result = vkCreateDescriptorPool(device.get_device(), &info, nullptr, &pool);
            fprintf(stderr, "LIMEN_REPLAY_PRIMARY_RING:descriptor_pool_marker=1 result=%d\n", int(result));
            if (result != VK_SUCCESS) { failed = true; return; }
            vkDestroyDescriptorPool(device.get_device(), pool, nullptr);
        }
        while (!failed) {
            size_t index = next.fetch_add(1);
            if (index >= order.size()) break;
            creator.sequence = index;
            if (!parse(replayer, creator, *local_db, order[index].tag, order[index].hash)) {
                failed = true; break;
            }
            completed++;
        }
        if (getenv("LIMEN_REPLAY_DRAIN")) {
            std::lock_guard<std::mutex> lock(drain_mutex);
            auto begin = clock_ns();
            auto result = vkDeviceWaitIdle(device.get_device());
            fprintf(stderr, "LIMEN_REPLAY_DRAIN:diagnostic=1 duration_ns=%llu result=%d\n",
                    (unsigned long long)(clock_ns() - begin), int(result));
            if (result != VK_SUCCESS) failed = true;
        }
    });
    for (auto &thread : workers) thread.join();
    fprintf(stderr, "LIMEN_REPLAY_RESULT:requested=%zu completed=%zu threads=%ld failed=%d order=first-seen-database\n",
            order.size(), completed.load(), threads, int(failed.load()));
    // Optional diagnostic window for host vmmap/dyld inspection. Pipeline
    // timings and the completion record precede this idle hold.
    const char *hold_text = getenv("LIMEN_REPLAY_HOLD_MS");
    if (!failed && hold_text) {
        char *hold_end = nullptr;
        long hold = strtol(hold_text, &hold_end, 10);
        if (!hold_end || *hold_end || hold < 0 || hold > 30000) return 2;
        fprintf(stderr, "LIMEN_REPLAY_HOLD:ms=%ld excluded_from_pipeline_timings=1\n", hold);
        std::this_thread::sleep_for(std::chrono::milliseconds(hold));
    }
    return failed || completed != order.size() ? 1 : 0;
}
