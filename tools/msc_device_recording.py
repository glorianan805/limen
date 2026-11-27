#!/usr/bin/env python3
"""Prepare opt-in device-bound capture in a pinned Fossilize layer and bridge.

No game/VM or GPU is started. Changes are applied only to a fresh disposable
source copy. The original diagnostic capture source stays unchanged.
Assisted-by: LLM. SPDX-License-Identifier: MIT
"""
import argparse
import difflib
import json
from pathlib import Path
import re
import subprocess

import msc_guest_profile as capture
import msc_runtime_profile as runtime

ROOT = Path(__file__).resolve().parents[1]


def once(text, old, new):
    return runtime.replace_once(text, old, new)


def bridge(text):
    text = once(text, '#include "msc_guest_profile_registry.h"',
                      '#include "msc_guest_profile_registry.h"\n#include "limen_capture_launch.h"')
    text = once(text, "    PFN_vkGetDeviceProcAddr gdpa;\n    struct device_state *next;",
        "    PFN_vkGetDeviceProcAddr gdpa;\n    char *profile_data;\n    size_t profile_size;\n"
        "    uint32_t reservation_slot;\n    struct device_state *next;")
    text = once(text, "const VkDeviceCreateInfo *info, int *complete)\n{",
                      "const VkDeviceCreateInfo *info, int *complete, device_state *captured)\n{")
    begin = text.index('    const char *dir = getenv("LIMEN_MSC_DEVICE_CAPTURE_DIR");')
    finish = text.index("    *complete = info->flags == 0;", begin)
    text = text[:begin] + r'''    const char *dir = getenv("LIMEN_MSC_DEVICE_CAPTURE_DIR");
    int requested = getenv("LIMEN_FOSSILIZE_CAPTURE_DIR") != NULL;
    if (requested && !limen_capture_selected(state->name)) return NULL;
    FILE *out = NULL;
    if (requested && limen_capture_mode() == 2) {
        /* Reserve before allocating or serializing. The fixed memory stream
         * cannot write an unbounded raw profile to the shared launch tree. */
        captured->reservation_slot = limen_capture_reserve();
        if (!captured->reservation_slot) return NULL;
        captured->profile_data = calloc(LIMEN_CAPTURE_PROFILE_BYTES + 1, 1);
        if (!captured->profile_data) return NULL;
        out = fmemopen(captured->profile_data, LIMEN_CAPTURE_PROFILE_BYTES + 1, "w+");
        if (!out) {
            free(captured->profile_data); captured->profile_data = NULL;
            return NULL;
        }
    } else {
        if (!dir || !*dir) return NULL;
        unsigned long seq;
        pthread_mutex_lock(&state_lock);
        seq = ++capture_sequence;
        pthread_mutex_unlock(&state_lock);
        if (requested && seq > 8) return NULL;
        char *path = NULL;
        if (asprintf(&path, "%s/device-%ld-%lu.json", dir, (long)getpid(), seq) < 0) return NULL;
        int fd = open(path, O_RDWR | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0600);
        free(path);
        if (fd < 0) {
            fprintf(stderr, "LIMEN_MSC_DEVICE_CAPTURE_ERROR cannot_create_record\n");
            return NULL;
        }
        out = fdopen(fd, "w+");
        if (!out) { close(fd); return NULL; }
    }
''' + text[finish:]
    start = text.index("static void capture_finish(")
    end = text.index("\nstatic VKAPI_ATTR PFN_vkVoidFunction", start)
    text = text[:start] + r'''static void capture_finish(FILE *out, int complete, VkResult result, device_state *state)
{
    if (!out) return;
    int valid = complete && !ferror(out) && result == VK_SUCCESS;
    fprintf(out, ",\"complete\":%s,\"vkCreateDevice_result\":%d}\n",
            complete && !ferror(out) ? "true" : "false", result);
    if (fflush(out) || ferror(out)) valid = 0;
    if (valid && getenv("LIMEN_FOSSILIZE_CAPTURE_DIR")) {
        long size = ftell(out);
        if (size > 0 && size <= LIMEN_CAPTURE_PROFILE_BYTES) {
            if (state->reservation_slot) {
                state->profile_size = (size_t)size;
            } else if (!fseek(out, 0, SEEK_SET)) {
                state->profile_data = malloc((size_t)size);
                if (state->profile_data && fread(state->profile_data, 1, (size_t)size, out) == (size_t)size)
                    state->profile_size = (size_t)size;
            }
        }
    }
    if (fclose(out)) {
        valid = 0;
        fprintf(stderr, "LIMEN_MSC_DEVICE_CAPTURE_ERROR cannot_finish_record\n");
    }
    if (!valid || !state->profile_size) {
        free(state->profile_data); state->profile_data = NULL; state->profile_size = 0;
    }
}

/* Private adjacent-layer handshake, keyed by the actual returned device.
 * Bytes are the immutable capture snapshot from that successful call, not a
 * profile path that could refer to a different device or be overwritten. */
static VKAPI_ATTR VkResult VKAPI_CALL vkLimenGetEnabledDeviceProfileLIMEN(
    VkDevice device, size_t *size, void *data)
{
    if (!size) return VK_ERROR_INITIALIZATION_FAILED;
    VkResult result = VK_ERROR_INITIALIZATION_FAILED;
    pthread_mutex_lock(&state_lock);
    for (device_state *state = devices; state; state = state->next) {
        if (state->device != device || !state->profile_size) continue;
        if (!data) { *size = state->profile_size; result = VK_SUCCESS; }
        else if (*size >= state->profile_size) {
            memcpy(data, state->profile_data, state->profile_size);
            *size = state->profile_size; result = VK_SUCCESS;
        } else { *size = state->profile_size; result = VK_INCOMPLETE; }
        break;
    }
    pthread_mutex_unlock(&state_lock);
    return result;
}

/* Reservation ownership follows that same successful device. No first-device,
 * filename, application-hash or process-global profile association is used. */
static VKAPI_ATTR VkResult VKAPI_CALL vkLimenGetDeviceCaptureReservationLIMEN(
    VkDevice device, uint32_t *slot)
{
    if (!slot) return VK_ERROR_INITIALIZATION_FAILED;
    VkResult result = VK_ERROR_INITIALIZATION_FAILED;
    pthread_mutex_lock(&state_lock);
    for (device_state *state = devices; state; state = state->next) {
        if (state->device != device || !state->profile_size || !state->reservation_slot) continue;
        *slot = state->reservation_slot;
        result = VK_SUCCESS;
        break;
    }
    pthread_mutex_unlock(&state_lock);
    return result;
}
''' + text[end:]
    text = once(text, "    FILE *record = capture_begin(state, physical, info, &complete);",
                      "    FILE *record = capture_begin(state, physical, info, &complete, next);")
    text = once(text, "    capture_finish(record, complete, result);",
                      "    capture_finish(record, complete, result, next);")
    text = once(text, "    if (destroy) destroy(device, allocator);\n    free(state);",
                      "    if (destroy) destroy(device, allocator);\n    free(state->profile_data);\n    free(state);")
    text = once(text, '    if (!strcmp(name, "vkGetDeviceProcAddr")) return (PFN_vkVoidFunction)vkGetDeviceProcAddr;',
        '    if (!strcmp(name, "vkLimenGetEnabledDeviceProfileLIMEN")) return (PFN_vkVoidFunction)vkLimenGetEnabledDeviceProfileLIMEN;\n'
        '    if (!strcmp(name, "vkLimenGetDeviceCaptureReservationLIMEN")) return (PFN_vkVoidFunction)vkLimenGetDeviceCaptureReservationLIMEN;\n'
        '    if (!strcmp(name, "vkGetDeviceProcAddr")) return (PFN_vkVoidFunction)vkGetDeviceProcAddr;')
    return text


def core(text):
    text = once(text, "#include <mutex>", "#include <mutex>\n#include <atomic>")
    text = once(text, "struct StateRecorder::Impl\n{", """struct StateRecorder::Impl
{
    // Local opt-in capture budget. Immutable after its recording thread starts.
    bool limen_capture_enabled = false;
    uint64_t limen_call_limit = 0, limen_calls = 0;
    size_t limen_pending_peak_limit = 0;
    std::atomic<bool> limen_capture_error{false};
    bool limen_failure() {
        if (limen_capture_enabled) limen_capture_error.store(true, std::memory_order_relaxed);
        return false;
    }
    bool limen_admit_locked(bool oversized = false) {
        if (!limen_capture_enabled) return true;
        if (limen_capture_error.load(std::memory_order_relaxed)) return false;
        if (oversized || limen_calls >= limen_call_limit ||
            temp_allocator.get_peak_memory_consumption() + ycbcr_temp_allocator.get_peak_memory_consumption()
                >= limen_pending_peak_limit) {
            limen_capture_error.store(true, std::memory_order_relaxed);
            LOGW_LEVEL("Limen device recording reached its capture budget.\\n");
            return false;
        }
        ++limen_calls;
        return true;
    }""")
    start = text.index("bool StateRecorder::record_sampler(")
    end = text.index("\nvoid StateRecorder::Impl::record_end()", start)
    section = text[start:end]
    section = section.replace("return false;", "return impl->limen_failure();")
    method = re.compile(r"(bool StateRecorder::(record_[a-z0-9_]+)\([^{}]*?\)\n\{)")
    def add_guard(match):
        oversized = "create_info.codeSize > 8u * 1024 * 1024" if match[2] == "record_shader_module" else "false"
        return match[1] + (f"\n    if (impl->limen_capture_enabled) {{\n"
            "        std::lock_guard<std::mutex> lock(impl->record_lock);\n"
            f"        if (!impl->limen_admit_locked({oversized})) return true;\n"
            "    }")
    section, count = method.subn(add_guard, section)
    if count != 11:
        raise ValueError("reviewed recorder methods changed: " + str(count))
    text = text[:start] + section + text[end:]
    text += """
namespace Fossilize {
void StateRecorder::set_limen_recording_limits(uint64_t calls, size_t pending_peak) {
    std::lock_guard<std::mutex> lock(impl->record_lock);
    impl->limen_capture_enabled = true;
    impl->limen_call_limit = calls;
    impl->limen_pending_peak_limit = pending_peak;
    impl->limen_calls = 0;
    impl->limen_capture_error.store(false, std::memory_order_relaxed);
}
bool StateRecorder::limen_recording_failed() {
    std::lock_guard<std::mutex> lock(impl->record_lock);
    return impl->limen_capture_error.load(std::memory_order_relaxed) ||
        (impl->limen_capture_enabled &&
         impl->temp_allocator.get_peak_memory_consumption() + impl->ycbcr_temp_allocator.get_peak_memory_consumption()
             > impl->limen_pending_peak_limit);
}
}
"""
    return text


def layer_manifests():
    layers = {
        "VkLayer_LIMEN_msc_device_capture.json": dict(
            name="VK_LAYER_LIMEN_msc_device_capture", library_path="./liblimen_msc_device_capture.so",
            description="Opt-in same-device enabled-profile bridge"),
        "VkLayer_LIMEN_device_fossilize.json": dict(
            name="VK_LAYER_fossilize", library_path="./libVkLayer_fossilize.so",
            description="Opt-in per-device Fossilize capture",
            functions=dict(vkGetInstanceProcAddr="VK_LAYER_fossilize_GetInstanceProcAddr",
                           vkGetDeviceProcAddr="VK_LAYER_fossilize_GetDeviceProcAddr")),
    }
    return {name: dict(file_format_version="1.2.0", layer=dict(
                layer, type="GLOBAL", api_version="1.4.0", implementation_version="1"))
            for name, layer in layers.items()}


def prepare(source, registry_path, output):
    source, output = Path(source).resolve(), Path(output).resolve()
    if not output.is_relative_to((ROOT / "build/results").resolve()):
        raise ValueError("output must be under build/results")
    paths = ("fossilize.cpp", "fossilize.hpp", "layer/device.cpp", "layer/device.hpp",
             "layer/dispatch.cpp", "layer/CMakeLists.txt")
    originals = {}
    for path in paths:
        expected = subprocess.check_output(["git", "-C", str(source), "show",
                                           runtime.REVISION + ":" + path]).decode()
        if (source / path).read_text() != expected:
            raise ValueError("source differs from reviewed pin: " + path)
        originals[path] = expected
    reg = runtime.registry(registry_path)
    changed = dict(originals)
    changed["fossilize.cpp"] = core(originals["fossilize.cpp"])
    changed["fossilize.hpp"] = once(originals["fossilize.hpp"],
        "\tStateRecorder();\n\t~StateRecorder();",
        "\tStateRecorder();\n\t~StateRecorder();\n"
        "\tvoid set_limen_recording_limits(uint64_t calls, size_t pending_peak);\n"
        "\tbool limen_recording_failed();")
    changed["layer/device.hpp"] = once(originals["layer/device.hpp"], "class StateRecorder;",
                                      "class StateRecorder;\nclass LimenDeviceRecording;")
    changed["layer/device.hpp"] = once(changed["layer/device.hpp"], "\tDevice();",
        "\tDevice();\n\t~Device();\n\tvoid finishLimenRecording();")
    changed["layer/device.hpp"] = once(changed["layer/device.hpp"], "\tStateRecorder *recorder = nullptr;",
        "\tStateRecorder *recorder = nullptr;\n\tstd::unique_ptr<LimenDeviceRecording> limen_recording;")
    changed["layer/device.cpp"] = once(originals["layer/device.cpp"], '#include "device.hpp"',
        '#include "device.hpp"\n#include "limen_device_recording.hpp"')
    changed["layer/device.cpp"] = once(changed["layer/device.cpp"], "Device::Device()",
        "Device::~Device() = default;\n"
        "void Device::finishLimenRecording() { if (limen_recording) limen_recording->finish(); }\n\n"
        "Device::Device()")
    changed["layer/device.cpp"] = once(changed["layer/device.cpp"],
        "\trecorder = pInstance->getStateRecorderForDevice(&props2, pInstance->getApplicationInfo(), device_pnext);",
        "\tif (LimenDeviceRecording::requested()) {\n"
        "\t\tlimen_recording.reset(new LimenDeviceRecording(device, pTable->GetDeviceProcAddr,\n"
        "\t\t    pInstance->getApplicationInfo(), device_pnext,\n"
        "\t\t    !pInstance->capturesParanoid() && !pInstance->enablesPrecompileQA() && pInstance->recordsImmutableSamplers()));\n"
        "\t\trecorder = limen_recording->recorder();\n"
        "\t} else\n"
        "\t\trecorder = pInstance->getStateRecorderForDevice(&props2, pInstance->getApplicationInfo(), device_pnext);")
    changed["layer/dispatch.cpp"] = once(originals["layer/dispatch.cpp"],
        "\tlayer->getTable()->DestroyDevice(device, pAllocator);\n\tdestroyLayerData(key, deviceData);",
        "\tlayer->getTable()->DestroyDevice(device, pAllocator);\n"
        "\tlayer->finishLimenRecording();\n\tdestroyLayerData(key, deviceData);")
    changed["layer/CMakeLists.txt"] = once(originals["layer/CMakeLists.txt"],
        "add_library(VkLayer_fossilize SHARED\n",
        "add_library(VkLayer_fossilize SHARED\n\tlimen_device_recording.cpp\n\tlimen_device_recording.hpp\n")
    for name in ("msc_device_recording.hpp", "msc_device_recording.cpp", "msc_capture_launch.h"):
        changed["layer/" + name.replace("msc_", "limen_")] = (ROOT / "tools" / name).read_text()
    output.mkdir(parents=True, exist_ok=False)
    patch = []
    for path, text in changed.items():
        target = output / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text)
        patch.extend(difflib.unified_diff(originals.get(path, "").splitlines(True), text.splitlines(True),
            fromfile="a/" + path if path in originals else "/dev/null", tofile="b/" + path))
    (output / "device-recording.patch").write_text("".join(patch))
    capture_out = output / "capture"
    capture_out.mkdir()
    (capture_out / "msc_guest_profile_layer.c").write_text(bridge((ROOT / "tools/msc_guest_profile_layer.c").read_text()))
    (capture_out / "msc_guest_profile_registry.h").write_text(capture.capture_header(reg))
    (capture_out / "limen_capture_launch.h").write_text((ROOT / "tools/msc_capture_launch.h").read_text())
    layers = output / "layers"
    layers.mkdir()
    for name, manifest in layer_manifests().items():
        (layers / name).write_text(json.dumps(manifest, indent=2) + "\n")
    result = dict(schema=1, source_revision=runtime.REVISION, registry_sha256=runtime.REGISTRY,
                  generated_files=sorted(changed), gpu_run=False, opt_in=True,
                  association="same-successful-VkDevice-via-next-layer-callback")
    (output / "preparation.json").write_text(json.dumps(result, indent=2) + "\n")
    return result


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--source", type=Path, required=True)
    p.add_argument("--registry", type=Path, required=True)
    p.add_argument("--output", type=Path, required=True)
    a = p.parse_args()
    print(json.dumps(prepare(a.source, a.registry, a.output)))


if __name__ == "__main__":
    main()
