// Device identity comes from a direct callback to the next capture layer.
// No application hash, filename heuristic or process-global path mutation.
// Assisted-by: LLM. SPDX-License-Identifier: MIT
#include "limen_device_recording.hpp"
#include "limen_capture_launch.h"
#include "fossilize_db.hpp"
#include <atomic>
#include <array>
#include <cerrno>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <memory>
#include <string>
#include <sys/stat.h>
#include <unistd.h>
#include <unordered_set>
#include <vector>

namespace Fossilize {
namespace {
constexpr uint64_t MAX_BYTES = LIMEN_CAPTURE_LAUNCH_FOZ_BYTES;
constexpr uint64_t MAX_ENTRIES = 250000;
constexpr uint64_t MAX_CALLS = 100000;
constexpr size_t MAX_PENDING_PEAK = 64u * 1024 * 1024;
constexpr size_t MAX_PROFILE = LIMEN_CAPTURE_PROFILE_BYTES;
static std::atomic<uint64_t> capture_attempts{0}, directory_sequence{0};
using GetProfile = VkResult (VKAPI_PTR *)(VkDevice, size_t *, void *);
using GetReservation = VkResult (VKAPI_PTR *)(VkDevice, uint32_t *);

uint64_t budget(const char *name, uint64_t maximum) {
    const char *v = getenv(name);
    if (!v) return maximum;
    if (!*v) return 0;
    for (const char *p = v; *p; p++) if (*p < '0' || *p > '9') return 0;
    errno = 0;
    char *end = nullptr;
    auto n = strtoull(v, &end, 10);
    return !errno && !*end && n && n <= maximum ? n : 0;
}
bool selected(const VkApplicationInfo *app) {
    return limen_capture_selected(app ? app->pApplicationName : nullptr);
}
bool small_file(int dir, const char *name, const void *data, size_t size) {
    int fd = openat(dir, name, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0600);
    if (fd < 0) return false;
    const auto *bytes = static_cast<const uint8_t *>(data);
    size_t done = 0;
    while (done < size) {
        ssize_t count = write(fd, bytes + done, size - done);
        if (count < 0 && errno == EINTR) continue;
        if (count <= 0) break;
        done += size_t(count);
    }
    bool ok = done == size;
    if (close(fd)) ok = false;
    return ok;
}

// A private v6 stream has no shared read-only inputs and cannot accidentally
// deduplicate an object against another device's database. Compression is
// deliberately off here; the bounded byte count is the exact serialized size.
class BoundDatabase : public DatabaseInterface {
public:
    int directory = -1;
    uint64_t maximum_bytes = 0, maximum_entries = 0;
    uint64_t bytes = 0, entries = 0;
    bool failed = false, closed = false;
    FILE *file = nullptr;
    std::array<std::unordered_set<Hash>, RESOURCE_COUNT> keys;
    BoundDatabase() : DatabaseInterface(DatabaseMode::ExclusiveOverWrite) {}
    ~BoundDatabase() override { close_file(); }
    bool prepare() override {
        if (maximum_bytes < 16) { failed = true; return true; }
        int fd = openat(directory, "recording.foz", O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0600);
        if (fd >= 0) file = fdopen(fd, "wb");
        if (!file) {
            if (fd >= 0) close(fd);
            failed = true;
        } else {
            static const uint8_t magic[] = {0x81,'F','O','S','S','I','L','I','Z','E','D','B',0,0,0,6};
            failed = fwrite(magic, 1, sizeof(magic), file) != sizeof(magic);
            bytes = sizeof(magic);
        }
        // Returning false makes upstream retain objects for monolithic
        // serialization in memory. Stay a discard sink after any I/O failure.
        return true;
    }
    bool read_entry(ResourceTag, Hash, size_t *, void *, PayloadReadFlags) override { return false; }
    bool has_entry(ResourceTag tag, Hash hash) override {
        return failed || unsigned(tag) >= RESOURCE_COUNT || keys[tag].count(hash);
    }
    bool write_entry(ResourceTag tag, Hash hash, const void *data, size_t size, PayloadWriteFlags flags) override {
        if (failed || !file || closed || unsigned(tag) >= RESOURCE_COUNT) return false;
        if (keys[tag].count(hash)) return true;
        if (flags || size > UINT32_MAX || entries >= maximum_entries ||
            bytes > maximum_bytes || size + 56 > maximum_bytes - bytes) {
            failed = true; return false;
        }
        char key[41];
        snprintf(key, sizeof(key), "%024x%016llx", unsigned(tag), (unsigned long long)hash);
        uint8_t header[16] = {};
        uint32_t words[4] = { uint32_t(size), 1, 0, uint32_t(size) };
        for (unsigned i = 0; i < 4; i++)
            for (unsigned j = 0; j < 4; j++) header[i * 4 + j] = uint8_t(words[i] >> (8 * j));
        if (fwrite(key, 1, 40, file) != 40 || fwrite(header, 1, 16, file) != 16 ||
            fwrite(data, 1, size, file) != size) {
            failed = true; return false;
        }
        keys[tag].insert(hash); ++entries; bytes += size + 56;
        // Wine can terminate its Unix process without vkDestroyDevice or C++
        // destructors. Make each accepted object a complete on-disk record;
        // the collector can seal this recorded subset only after all writers
        // have exited. A torn record still fails the collector's framing check.
        flush();
        if (failed) return false;
        return true;
    }
    bool get_hash_list_for_resource_tag(ResourceTag tag, size_t *count, Hash *out) override {
        if (unsigned(tag) >= RESOURCE_COUNT || !count) return false;
        if (!out) { *count = keys[tag].size(); return true; }
        if (*count != keys[tag].size()) return false;
        for (auto key : keys[tag]) *out++ = key;
        return true;
    }
    const char *get_db_path_for_hash(ResourceTag, Hash) override { return nullptr; }
    void flush() override {
        if (file && (fflush(file) || ferror(file))) failed = true;
    }
    bool close_file() {
        if (!closed) {
            flush();
            if (file && fclose(file)) failed = true;
            file = nullptr; closed = true;
        }
        return !failed;
    }
};
}

struct LimenDeviceRecording::Impl {
    std::unique_ptr<StateRecorder> state{new StateRecorder};
    std::unique_ptr<BoundDatabase> database{new BoundDatabase};
    std::string token;
    size_t profile_bytes = 0;
    bool active = false, finished = false;
    int directory = -1;

    Impl() { state->set_limen_recording_limits(0, 0); }
    ~Impl() {
        // An unclosed VkDevice/process exit may drain for cleanup, but never
        // publishes a completion receipt. Only explicit finish() can do that.
        state.reset(); database.reset();
        if (directory >= 0) close(directory);
    }
    void start(VkDevice device, PFN_vkGetDeviceProcAddr next,
               const VkApplicationInfo *app, const void *features, bool allowed) {
#ifdef __linux__
        const char *root = getenv("LIMEN_FOSSILIZE_CAPTURE_DIR");
        if (!allowed || !root || *root != '/' || !selected(app) ||
            capture_attempts.fetch_add(1, std::memory_order_relaxed) >= 8 || !next)
            return;
        uint32_t reservation = 0;
        bool application_mode = limen_capture_mode() == 2;
        if (application_mode) {
            auto get_reservation = reinterpret_cast<GetReservation>(next(device, "vkLimenGetDeviceCaptureReservationLIMEN"));
            if (!get_reservation || get_reservation(device, &reservation) != VK_SUCCESS ||
                !reservation || reservation > LIMEN_CAPTURE_LAUNCH_DEVICES) return;
        }
        auto get_profile = reinterpret_cast<GetProfile>(next(device, "vkLimenGetEnabledDeviceProfileLIMEN"));
        size_t size = 0;
        if (!get_profile || get_profile(device, &size, nullptr) != VK_SUCCESS || !size || size > MAX_PROFILE)
            return;
        std::vector<uint8_t> profile(size);
        if (get_profile(device, &size, profile.data()) != VK_SUCCESS || size != profile.size())
            return;
        auto max_bytes = budget("LIMEN_FOSSILIZE_CAPTURE_MAX_BYTES", MAX_BYTES);
        auto max_entries = budget("LIMEN_FOSSILIZE_CAPTURE_MAX_ENTRIES", MAX_ENTRIES);
        auto max_calls = budget("LIMEN_FOSSILIZE_CAPTURE_MAX_CALLS", MAX_CALLS);
        if (!max_bytes || !max_entries || !max_calls) return;
        int root_fd = application_mode ? limen_capture_launch_open() :
            open(root, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
        struct stat info = {};
        if (root_fd < 0) return;
        if (fstat(root_fd, &info) || info.st_uid != getuid() || (info.st_mode & 0077) ||
            (application_mode && !limen_capture_reservation_owned(root_fd, reservation))) {
            close(root_fd); return;
        }
        for (unsigned attempt = 0; attempt < 64; attempt++) {
            char name[96];
            auto serial = application_mode ? uint64_t(reservation) :
                directory_sequence.fetch_add(1, std::memory_order_relaxed) + 1;
            snprintf(name, sizeof(name), "device-%ld-%llu", long(getpid()), (unsigned long long)serial);
            if (!mkdirat(root_fd, name, 0700)) {
                token = name;
                directory = openat(root_fd, name, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
                break;
            }
            if (application_mode || errno != EEXIST) break;
        }
        close(root_fd);
        if (directory < 0 || !small_file(directory, "profile.json", profile.data(), profile.size())) return;
        profile_bytes = profile.size();
        database->directory = directory;
        database->maximum_bytes = max_bytes;
        database->maximum_entries = max_entries;
        if ((app && !state->record_application_info(*app)) ||
            !state->record_physical_device_features(features)) return;
        state->set_limen_recording_limits(max_calls, MAX_PENDING_PEAK);
        state->set_database_enable_compression(false);
        state->set_database_enable_checksum(false);
        // Same device owns the profile snapshot, recorder and output file.
        // Nothing refers to globalRecorders or read-only cache inputs.
        active = true;
        state->init_recording_thread(database.get());
#else
        (void)device; (void)next; (void)app; (void)features; (void)allowed;
#endif
    }
    void finish() {
        if (finished) return;
        finished = true;
        if (!active) return;
        state->tear_down_recording_thread();
        bool recorder_error = state->limen_recording_failed();
        state.reset();
        if (!database->close_file() || recorder_error || !database->entries ||
            !database->keys[RESOURCE_APPLICATION_INFO].size()) return;
        std::string receipt =
            "{\"schema\":1,\"origin\":\"limen-fossilize-device-capture-v1\","
            "\"source_revision\":\"556da9ff7d7616704dda515756219ab1dab693ec\","
            "\"association\":\"successful-vkCreateDevice\",\"closed\":true,"
            "\"profile\":\"profile.json\",\"database\":\"recording.foz\","
            "\"coverage\":\"unverified\",\"device_token\":\"" + token + "\","
            "\"pid\":" + std::to_string(getpid()) + ","
            "\"profile_bytes\":" + std::to_string(profile_bytes) + ","
            "\"database_bytes\":" + std::to_string(database->bytes) + ","
            "\"database_entries\":" + std::to_string(database->entries) + "}\n";
        if (!small_file(directory, "complete.tmp", receipt.data(), receipt.size()) ||
            renameat(directory, "complete.tmp", directory, "complete.json")) return;
        fprintf(stderr, "LIMEN_FOSSILIZE_DEVICE_RECORDING_CLOSED %s\n", token.c_str());
    }
};

bool LimenDeviceRecording::requested() { return getenv("LIMEN_FOSSILIZE_CAPTURE_DIR") != nullptr; }
LimenDeviceRecording::LimenDeviceRecording(VkDevice device, PFN_vkGetDeviceProcAddr next,
    const VkApplicationInfo *app, const void *features, bool allowed) : impl(new Impl) {
    impl->start(device, next, app, features, allowed);
    if (!impl->active) fprintf(stderr, "LIMEN_FOSSILIZE_DEVICE_RECORDING_INELIGIBLE\n");
}
LimenDeviceRecording::~LimenDeviceRecording() { delete impl; }
StateRecorder *LimenDeviceRecording::recorder() { return impl->state.get(); }
void LimenDeviceRecording::finish() { impl->finish(); }
}
