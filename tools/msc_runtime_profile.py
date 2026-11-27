#!/usr/bin/env python3
"""Prepare one data-driven exact-profile Fossilize replay build.

The generated C++ accepts bounded runtime JSON, never generated C++ from a
game's capture. This does not establish corpus-to-device association. No VM,
game or Vulkan device is started. Assisted-by: LLM. SPDX-License-Identifier: MIT
"""
import argparse
import difflib
import json
from pathlib import Path
import subprocess
import re
import xml.etree.ElementTree as ET

import msc_guest_profile as capture

ROOT = Path(__file__).resolve().parents[1]
REVISION = "556da9ff7d7616704dda515756219ab1dab693ec"
REGISTRY = "264d0d7350e37d70c82407fb430d085040fc01a9a961d43dec8c2d6ed1dfd183"


def registry(path):
    """Include extension providers of registry aliases, e.g. robustness2 EXT/KHR."""
    reg = capture.registry(path)
    if reg["sha256"] != REGISTRY:
        raise ValueError("runtime profile mapping requires the reviewed Vulkan registry")
    tree = ET.parse(path).getroot()
    aliases = {item.get("name"): item.get("alias") for item in tree.findall("./types/type")
               if item.get("alias")}
    for source in [*tree.findall("./feature"), *tree.findall("./extensions/extension")]:
        if source.get("api", "vulkan") == "vulkansc" or source.get("supported") == "disabled":
            continue
        provider = re.sub(r"^VK_(?:BASE|COMPUTE|GRAPHICS)_VERSION_", "VK_VERSION_", source.get("name", ""))
        for item in source.findall("./require/type"):
            name = item.get("name")
            while name in aliases:
                name = aliases[name]
            if name in reg["features"]:
                providers = reg["features"][name]["providers"]
                reg["features"][name]["providers"] = sorted(set([*providers, provider]))
    return reg


def generate(reg):
    if reg["sha256"] != REGISTRY:
        raise ValueError("runtime profile mapping requires the reviewed Vulkan registry")
    declarations, assign, clear, checks, providers = [], [], [], [], []
    for name in reg["core"]:
        checks.append(f'        if (features2.features.{name} && !supported.features2.features.{name}) return error("unsupported-core-feature");')
    for index, (name, spec) in enumerate(reg["features"].items()):
        if not spec["providers"]:
            continue
        guard = "#if " + " || ".join(f"defined({x})" for x in spec["providers"])
        declarations += [guard, f"    {name} f{index} = {{ {spec['stype']} }};", "#endif"]
        assign += [guard, f'            if (!strcmp(name, "{name}")) {{',
                   f'                if (fields.MemberCount() != {len(spec["fields"])}) return error("feature-field-count");']
        for field in spec["fields"]:
            assign += [f'                if (!field_value(fields, "{field}", f{index}.{field})) return error("feature-field-value");']
        assign += [f"                node = reinterpret_cast<VkBaseOutStructure *>(&f{index});", "            }", "#endif"]
        alternatives = []
        for provider in spec["providers"]:
            if provider.startswith("VK_VERSION_"):
                major, minor = provider.removeprefix("VK_VERSION_").split("_")
                alternatives.append(f"api_version >= VK_MAKE_VERSION({major}, {minor}, 0)")
            else:
                alternatives.append(f'has_extension(available, "{provider}")')
        providers += [guard, f'            if (!strcmp(name, "{name}") && !(' + " || ".join(alternatives) + ')) return error("unsupported-feature-structure-provider");', "#endif"]
        clear += [guard, *[f"        f{index}.{field} = VK_FALSE;" for field in spec["fields"]], "#endif"]
        checks += [guard, *[f'        if (f{index}.{field} && !supported.f{index}.{field}) return error("unsupported-extension-feature");'
                           for field in spec["fields"]], "#endif"]
    validate_limits, log_limits = [], []
    for name, spec in reg["limits"].items():
        expr = f'limits["{name}"]'
        validate_limits += [f'        if (!limits.HasMember("{name}")) return error("missing-observed-limit");']
        if spec["count"] > 1:
            validate_limits += [f'        if (!{expr}.IsArray() || {expr}.Size() != {spec["count"]}) return error("observed-limit-array");']
        for i in range(spec["count"]):
            value = expr + (f"[{i}]" if spec["count"] > 1 else "")
            method = {"float": "IsNumber", "int32_t": "IsInt", "uint32_t": "IsUint",
                      "VkDeviceSize": "IsUint64", "size_t": "IsUint64",
                      "VkBool32": "IsUint", "VkSampleCountFlags": "IsUint"}[spec["type"]]
            validate_limits += [f'        if (!{value}.{method}()) return error("observed-limit-type");']
            host = f'host.{name}' + (f"[{i}]" if spec["count"] > 1 else "")
            label = name + (f"[{i}]" if spec["count"] > 1 else "")
            log_limits += [f'        if (double({host}) != {value}.GetDouble()) fprintf(stderr, "LIMEN_FOSSILIZE_PROFILE_LIMIT_DIFFERENCE field={label} guest=%.17g host=%.17g\\n", {value}.GetDouble(), double({host}));']
    replacements = {
        "REGISTRY_SHA256": REGISTRY,
        "CORE_COUNT": str(len(reg["core"])),
        "LIMIT_COUNT": str(len(reg["limits"])),
        "ASSIGN_CORE": "\n".join(f'        if (!field_value(core, "{name}", features2.features.{name})) return error("core-feature-value");'
                                 for name in reg["core"]),
        "FEATURE_MEMBERS": "\n".join(declarations),
        "ASSIGN_CHAIN": "\n".join(assign),
        "CLEAR_FEATURES": "\n".join(clear),
        "CHECK_FEATURES": "\n".join(checks),
        "CHECK_PROVIDERS": "\n".join(providers),
        "VALIDATE_LIMITS": "\n".join(validate_limits),
        "LOG_LIMITS": "\n".join(log_limits),
    }
    text = (ROOT / "tools/msc_runtime_profile.hpp.in").read_text().replace("static bool field(", "static bool field_value(")
    for key, value in replacements.items():
        marker = "@" + key + "@"
        if marker not in text:
            raise ValueError("runtime parser template is missing " + key)
        text = text.replace(marker, value)
    if "@" in text:
        raise ValueError("unexpanded runtime parser marker")
    return text


def replace_once(text, old, new):
    if text.count(old) != 1:
        raise ValueError("reviewed Fossilize transformation anchor differs: " + old[:60])
    return text.replace(old, new, 1)


def transform_device(text):
    text = replace_once(text, '#include "logging.hpp"',
        '#include "logging.hpp"\n#include "limen_runtime_profile.hpp"\n'
        'namespace Fossilize {\n'
        'int limen_runtime_profile_inspect() { return limen_runtime_profile().inspect(); }\n'
        'bool limen_runtime_profile_native_shaders() { return limen_runtime_profile().valid; }\n'
        'bool limen_runtime_profile_accept_application(const VkApplicationInfo *app) {\n'
        '    auto &profile = limen_runtime_profile();\n'
        '    return profile.valid && profile.matches_application(app);\n'
        '}\n'
        'void limen_runtime_profile_prewarm_wait(VkDevice device) {\n'
        '    const char *mode = getenv("LIMEN_FOSSILIZE_PREWARM");\n'
        '    if (!mode || (strcmp(mode, "1") && strcmp(mode, "2"))) return;\n'
        '    bool legacy_timeline = !strcmp(mode, "1");\n'
        '    if (legacy_timeline && !limen_runtime_profile().enabled("timelineSemaphore")) {\n'
        '        LOGE("LIMEN_PREWARM: unsupported captured profile: timelineSemaphore is disabled.\\n");\n'
        '        exit(EXIT_FAILURE);\n'
        '    }\n'
        '    // Mode 2 uses a normal binary semaphore in a private replay context.\n'
        '    // Keep mode 1 for explicitly selected legacy driver/replayer pairs.\n'
        '    VkSemaphoreTypeCreateInfo type = { VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO };\n'
        '    type.semaphoreType = VK_SEMAPHORE_TYPE_TIMELINE;\n'
        '    type.initialValue = UINT64_C(0x4c494d5000000000);\n'
        '    VkSemaphoreCreateInfo info = { VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO };\n'
        '    info.pNext = legacy_timeline ? &type : nullptr;\n'
        '    VkSemaphore semaphore = VK_NULL_HANDLE;\n'
        '    VkResult result = vkCreateSemaphore(device, &info, nullptr, &semaphore);\n'
        '    if (result != VK_SUCCESS) {\n'
        '        LOGE("LIMEN_PREWARM: pipeline completion failed: %d\\n", int(result));\n'
        '        exit(EXIT_FAILURE);\n'
        '    }\n'
        '    vkDestroySemaphore(device, semaphore, nullptr);\n'
        '}\n}\n')
    text = replace_once(text, "bool VulkanDevice::init_device(const Options &opts)\n{",
        "bool VulkanDevice::init_device(const Options &incoming_opts)\n{\n"
        "\tauto &guest_profile = limen_runtime_profile();\n"
        "\tif (!guest_profile.valid || !guest_profile.matches_application(incoming_opts.application_info) ||\n"
        "\t    incoming_opts.null_device) return false;\n"
        "\tVkApplicationInfo guest_app = guest_profile.application_info();\n"
        "\tOptions opts = incoming_opts;\n"
        "\topts.application_info = guest_profile.application_present() ? &guest_app : nullptr;")
    text = replace_once(text,
        "\tuint32_t target_api_version = opts.application_info ? opts.application_info->apiVersion : instance_api_version;",
        "\tuint32_t target_api_version = guest_profile.effective_api_version();")
    text = replace_once(text,
        "\tinstance_info.pApplicationInfo = opts.application_info ? opts.application_info : &app;",
        "\tinstance_info.pApplicationInfo = opts.application_info;")
    text = replace_once(text,
        '\tVkApplicationInfo app = { VK_STRUCTURE_TYPE_APPLICATION_INFO };\n'
        '\tapp.apiVersion = instance_api_version;\n'
        '\tapp.pApplicationName = "Fossilize Replayer";\n'
        '\tapp.pEngineName = "Fossilize";\n', '')
    text = replace_once(text,
        "filter_instance_extension(ext.extensionName, instance_info.pApplicationInfo->apiVersion)",
        "filter_instance_extension(ext.extensionName, target_api_version)")
    text = replace_once(text,
        "\tif (!opts.application_info)\n\t\ttarget_api_version = instance_api_version < gpu_api_version ? instance_api_version : gpu_api_version;",
        "\t// Missing application metadata requests Vulkan 1.0, not the host maximum.")
    # Core 1.1 query names may be absent on an API-1.0 instance. Upstream
    # enables the KHR instance extension; use its identical query entrypoints.
    aliases = ['Features', 'Properties', 'FormatProperties', 'ImageFormatProperties',
               'QueueFamilyProperties', 'MemoryProperties', 'SparseImageFormatProperties']
    text = replace_once(text, "\tvolkLoadInstance(instance);",
        "\tvolkLoadInstance(instance);\n" + '\n'.join(
            f'\tif (!vkGetPhysicalDevice{name}2) vkGetPhysicalDevice{name}2 = vkGetPhysicalDevice{name}2KHR;'
            for name in aliases))
    start = text.index("\tfor (auto &ext : device_ext_props)\n")
    end = text.index("\n\tsupports_pipeline_feedback =", start)
    text = text[:start] + (
        "\t// Runtime-captured enablement; supported values are only an admission test.\n"
        "\tif (!guest_profile.check(gpu, device_ext_props, api_version)) return false;\n"
        "\tactive_device_extensions = guest_profile.extensions();\n"
        "\tbool has_device_features2 = true;\n"
        "\tVkPhysicalDeviceFeatures2 &gpu_features2 = guest_profile.features2;\n"
        "\tVkPhysicalDeviceProperties2 gpu_props2 = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2 };\n"
        "\tstd::vector<const char *> queried_property_extensions;\n"
        "\tfor (auto &ext : device_ext_props) queried_property_extensions.push_back(ext.extensionName);\n"
        "\tgpu_props2.pNext = build_pnext_chain(props, api_version, queried_property_extensions.data(),\n"
        "\t                                     uint32_t(queried_property_extensions.size()));\n"
        "\tvkGetPhysicalDeviceProperties2(gpu, &gpu_props2);\n"
        "\tguest_profile.log_limits(gpu_props2.properties.limits);\n"
    ) + text[end:]
    text = replace_once(text,
        "\tsupports_module_identifiers = features.shader_module_identifier.shaderModuleIdentifier == VK_TRUE;",
        '\tsupports_module_identifiers = guest_profile.enabled("shaderModuleIdentifier");\n'
        '\tpipeline_stats = guest_profile.enabled("pipelineExecutableInfo");')
    text = replace_once(text, 'if (env && strcmp(env, "1") == 0)',
        'if (env && strcmp(env, "1") == 0)\n'
        '\t{\n\t\tLOGE("Runtime guest profile forbids adding pipelineBinary for a diagnostic.\\n");\n'
        '\t\treturn false;\n\t}\n\tif (false)')
    text = replace_once(text,
        "\tdevice_info.pQueueCreateInfos = &queue_info;\n\tdevice_info.queueCreateInfoCount = 1;",
        "\tdevice_info.pQueueCreateInfos = guest_profile.queues().data();\n"
        "\tdevice_info.queueCreateInfoCount = uint32_t(guest_profile.queues().size());")
    text = replace_once(text, "\tvolkLoadDevice(device);",
        "\tguest_profile.success();\n\tvolkLoadDevice(device);")
    return text


def transform_replay(text):
    # A native capture must make the same module calls as the game. Detroit
    # declares DrawParameters without enabling the logical feature, yet KK
    # accepts it. Keep vkCreateDevice byte-for-byte faithful; do not add a
    # feature merely to satisfy Fossilize's extra SPIR-V capability prefilter.
    # The ordinary/community replayer retains that filter. Driver failures
    # and missing pipeline coverage are rejected by the verified job runner.
    text = replace_once(text,
        '\t\tif (!device->get_feature_filter().shader_module_is_supported(create_info))',
        '\t\tif (!limen_runtime_profile_native_shaders() &&\n'
        '\t\t    !device->get_feature_filter().shader_module_is_supported(create_info))')
    # Upstream normally destroys non-library pipelines immediately. With whole
    # pipeline futures that cancels queued compilation. The product-only barrier
    # runs before every destruction, including LRU resets and library teardown.
    pattern = r'(?m)^(\s*)(vkDestroyPipeline\(device->get_device\(\), [^\n]+;)'
    text, count = re.subn(pattern,
        r'\1{ limen_runtime_profile_prewarm_wait(device->get_device()); \2 }', text)
    if count != 5:
        raise ValueError('reviewed Fossilize pipeline destruction sites differ')
    text = replace_once(text, "int main(int argc, char *argv[])\n{",
        "int main(int argc, char *argv[])\n{\n"
        "\t// Validate runtime data without loading Vulkan or dispatching a wrapper.\n"
        '\tif (argc == 2 && !strcmp(argv[1], "--limen-profile-check"))\n'
        "\t\treturn limen_runtime_profile_inspect();")
    anchor = (
        "\t\tif (get_per_thread_data().expected_tag != RESOURCE_APPLICATION_INFO)\n"
        "\t\t\treturn;\n\n\t\tif (!device_was_init)")
    text = replace_once(text, anchor,
        "\t\tif (get_per_thread_data().expected_tag != RESOURCE_APPLICATION_INFO)\n"
        "\t\t\treturn;\n\n"
        "\t\t// Reject every mismatching application record, including later databases.\n"
        "\t\tif (!limen_runtime_profile_accept_application(app))\n"
        "\t\t{\n\t\t\tLOGE(\"Runtime guest profile rejected application record.\\n\");\n"
        "\t\t\texit(EXIT_FAILURE);\n\t\t}\n\n\t\tif (!device_was_init)")
    # Upstream always sends a null sentinel after this phase, even when real
    # application records already initialized the device. Exact replay needs
    # it only to reject an archive with no application record at all.
    text = replace_once(text, "\t\tif (tag == RESOURCE_APPLICATION_INFO)\n\t\t{",
                        "\t\tif (tag == RESOURCE_APPLICATION_INFO && resource_hash_count == 0)\n\t\t{")
    old = ('\t\t\tif (!state_replayer.parse(replayer, resolver.get(), state_json.data(), state_json.size()))\n'
           '\t\t\t\tLOGW("Did not replay blob (tag: %s, hash: %016" PRIx64 "). See previous logs for context.\\n", tag_names[tag], hash);')
    new = ('\t\t\tif (!state_replayer.parse(replayer, resolver.get(), state_json.data(), state_json.size()))\n\t\t\t{\n'
           '\t\t\t\tLOGW("Did not replay blob (tag: %s, hash: %016" PRIx64 "). See previous logs for context.\\n", tag_names[tag], hash);\n'
           '\t\t\t\tif (tag == RESOURCE_APPLICATION_INFO) return EXIT_FAILURE;\n\t\t\t}')
    return replace_once(text, old, new)


def prepare(source, registry_path, output):
    source, output = Path(source).resolve(), Path(output).resolve()
    if not output.is_relative_to((ROOT / "build/results").resolve()):
        raise ValueError("preparation output must be under build/results")
    originals = {}
    for path in ("cli/device.cpp", "cli/device.hpp", "cli/fossilize_replay.cpp", "cli/CMakeLists.txt"):
        original = subprocess.check_output(["git", "-C", str(source), "show", REVISION + ":" + path]).decode()
        if (source / path).read_text() != original:
            raise ValueError("source differs from the reviewed Fossilize revision: " + path)
        originals[path] = original
    reg = registry(registry_path)
    generated = {
        "cli/limen_runtime_profile.hpp": generate(reg),
        "cli/device.cpp": transform_device(originals["cli/device.cpp"]),
        "cli/device.hpp": originals["cli/device.hpp"] +
            "\nnamespace Fossilize {\nint limen_runtime_profile_inspect();\nbool limen_runtime_profile_native_shaders();\nbool limen_runtime_profile_accept_application(const VkApplicationInfo *app);\nvoid limen_runtime_profile_prewarm_wait(VkDevice device);\n}\n",
        "cli/fossilize_replay.cpp": transform_replay(originals["cli/fossilize_replay.cpp"]),
        "cli/CMakeLists.txt": replace_once(originals["cli/CMakeLists.txt"],
            "target_include_directories(cli-utils PUBLIC ${CMAKE_CURRENT_SOURCE_DIR})",
            "target_include_directories(cli-utils PUBLIC ${CMAKE_CURRENT_SOURCE_DIR})\n"
            "target_include_directories(cli-utils PRIVATE ${CMAKE_CURRENT_SOURCE_DIR}/../rapidjson/include)"),
    }
    output.mkdir(parents=True, exist_ok=False)
    patch = []
    for path, text in generated.items():
        target = output / path
        target.parent.mkdir(exist_ok=True)
        target.write_text(text)
        patch.extend(difflib.unified_diff(originals.get(path, "").splitlines(True), text.splitlines(True),
                                         fromfile="a/" + path if path in originals else "/dev/null", tofile="b/" + path))
    (output / "runtime-profile.patch").write_text("".join(patch))
    result = dict(schema=1, source_revision=REVISION, registry_sha256=REGISTRY,
                  runtime_environment="LIMEN_FOSSILIZE_DEVICE_PROFILE",
                  generated_files=sorted(generated), compiled=False, gpu_replay=False,
                  corpus_device_association="unverified", generated_game_code=False)
    (output / "preparation.json").write_text(json.dumps(result, indent=2) + "\n")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--registry", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    print(json.dumps(prepare(args.source, args.registry, args.output)))


if __name__ == "__main__":
    main()
