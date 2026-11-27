#!/usr/bin/env python3
"""Capture and replay actual guest vkCreateDevice state for MSC qualification.

No host feature advertisement, DXVK probe log, or partial Fossilize application
record is accepted as a guest device capture. This tool never launches a VM or
game. The layer observes calls; the private replay preparation is opt-in.
"""
import argparse
import difflib
import hashlib
import json
import math
from pathlib import Path
import re
import shutil
import xml.etree.ElementTree as ET

SCHEMA = 1
ORIGIN = "limen-vkCreateDevice-capture-v1"
LAYER = "VK_LAYER_LIMEN_msc_device_capture"
DEVICE_CPP_SHA256 = "a01031741fe956651e19ba50fb2cac20a53ca957b2b3269056d9809fc3175f8d"
GAMES = {"warframe": ("warframe.x64.exe", "DXVK"),
         "re4": ("re4.exe", "vkd3d")}
PROOF_PREFIX = "LIMEN_MSC_GUEST_PROFILE "
# Guest-only display and fd-sharing extensions. A native macOS replay may omit
# these when the host lacks them; they do not change shader compilation.
HOST_PLATFORM_EXTENSIONS = frozenset((
    "VK_KHR_external_memory_fd", "VK_KHR_external_semaphore_fd", "VK_KHR_external_semaphore",
    "VK_KHR_swapchain", "VK_KHR_swapchain_maintenance1", "VK_EXT_swapchain_maintenance1",
    "VK_KHR_swapchain_mutable_format", "VK_KHR_present_id2", "VK_EXT_hdr_metadata"))


def sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def load_json(path):
    def unique_pairs(items):
        result = {}
        for key, value in items:
            if key in result:
                raise ValueError(f"duplicate JSON key: {key}")
            result[key] = value
        return result
    return json.loads(Path(path).read_text(), object_pairs_hook=unique_pairs,
                      parse_constant=lambda x: (_ for _ in ()).throw(
                          ValueError(f"non-finite JSON value: {x}")))


def registry(path):
    tree = ET.parse(path).getroot()
    types = {x.get("name"): x for x in tree.findall("./types/type") if x.get("name")}
    providers = {}
    for source in [*tree.findall("./feature"), *tree.findall("./extensions/extension")]:
        if source.get("api", "vulkan") == "vulkansc" or source.get("supported") == "disabled":
            continue
        for item in source.findall("./require/type"):
            provider = re.sub(r"^VK_(?:BASE|COMPUTE|GRAPHICS)_VERSION_",
                              "VK_VERSION_", source.get("name", ""))
            providers.setdefault(item.get("name"), []).append(provider)
    features = {}
    for name, item in types.items():
        if item.get("alias") or item.get("api") == "vulkansc":
            continue
        parents = item.get("structextends", "").split(",")
        if not {"VkPhysicalDeviceFeatures2", "VkDeviceCreateInfo"}.issubset(parents):
            continue
        members = [m for m in item.findall("member")
                   if m.findtext("name") not in ("sType", "pNext")]
        if not members or any(m.findtext("type") != "VkBool32" for m in members):
            continue
        stype = next(m.get("values") for m in item.findall("member")
                     if m.findtext("name") == "sType")
        features[name] = dict(stype=stype,
                             fields=[m.findtext("name") for m in members],
                             providers=sorted(set(providers.get(name, []))))
    core = [m.findtext("name") for m in types["VkPhysicalDeviceFeatures"].findall("member")]
    limits = {}
    for m in types["VkPhysicalDeviceLimits"].findall("member"):
        name, kind = m.findtext("name"), m.findtext("type")
        tail = m.find("name").tail or ""
        array = re.search(r"\[(\d+)\]", tail)
        limits[name] = dict(type=kind, count=int(array[1]) if array else 1)
    return dict(sha256=sha256(path), features=features, core=core, limits=limits)


def _bool_map(value, names, label):
    if not isinstance(value, dict) or set(value) != set(names):
        raise ValueError(f"{label}: fields must exactly match the pinned registry")
    if any(type(v) is not int or v not in (0, 1) for v in value.values()):
        raise ValueError(f"{label}: feature fields must be integer 0 or 1")


def validate_capture(capture, reg, game):
    """Return a validated capture; absent/unknown data never becomes host defaults."""
    if game not in GAMES:
        raise ValueError("unsupported game identity")
    if not isinstance(capture, dict):
        raise ValueError("capture must be an object")
    for key in ("process", "application", "device", "physical_device"):
        if not isinstance(capture.get(key), dict):
            raise ValueError(f"missing or invalid {key} object")
    if (capture.get("schema"), capture.get("origin")) not in (
            (1, ORIGIN), (2, "limen-vkCreateDevice-capture-v2")):
        raise ValueError("not an actual device-create capture")
    if capture["schema"] == 2 and capture["application"].get("present") is not True:
        raise ValueError("game-bound capture requires application metadata")
    if capture.get("synthetic") is not False:
        raise ValueError("synthetic capture or missing production-capture marker")
    if (capture.get("complete") is not True
            or type(capture.get("vkCreateDevice_result")) is not int
            or capture["vkCreateDevice_result"] != 0):
        raise ValueError("capture incomplete or vkCreateDevice did not succeed")
    if capture.get("registry_sha256") != reg["sha256"]:
        raise ValueError("capture registry differs from the supplied pinned registry")
    process = capture.get("process", {})
    if process.get("platform") != "Linux" or process.get("machine") not in ("aarch64", "arm64"):
        raise ValueError("actual native ARM64 Linux guest capture required")
    if type(process.get("pid")) is not int or process["pid"] <= 0:
        raise ValueError("missing process identity")
    app = capture.get("application", {})
    expected_name, expected_engine = GAMES[game]
    basename = str(app.get("name", "")).replace("\\", "/").rsplit("/", 1)[-1].lower()
    if basename != expected_name or app.get("engine") != expected_engine:
        raise ValueError(f"wrong application/engine: {basename!r}/{app.get('engine')!r}")
    if not capture.get("session") or not re.fullmatch(r"[A-Za-z0-9_.-]{1,128}", capture["session"]):
        raise ValueError("missing explicit capture session identity")
    for name in ("api_version", "version", "engine_version"):
        if type(app.get(name)) is not int or not 0 <= app[name] <= 0xffffffff:
            raise ValueError(f"invalid application {name}")
    if app["api_version"] < (1 << 22 | 1 << 12):
        raise ValueError("exact-profile replayer currently requires Vulkan 1.1 or newer")
    device = capture.get("device", {})
    if device.get("flags") != 0 or device.get("unknown_pnext") != []:
        raise ValueError("unhandled device flags or pNext structures")
    extensions = device.get("extensions")
    if (not isinstance(extensions, list)
            or any(not isinstance(x, str) or not re.fullmatch(r"VK_[A-Za-z0-9_]+", x)
                   for x in extensions)
            or len(set(extensions)) != len(extensions)):
        raise ValueError("incomplete or invalid enabled extension list")
    _bool_map(device.get("core_features"), reg["core"], "core")
    if device.get("core_source") not in ("pEnabledFeatures", "VkPhysicalDeviceFeatures2", "none"):
        raise ValueError("missing core-feature source")
    chain = device.get("feature_chain")
    if not isinstance(chain, list):
        raise ValueError("missing feature chain")
    names = set()
    for item in chain:
        if not isinstance(item, dict):
            raise ValueError("feature-chain entry must be an object")
        name = item.get("name")
        if name not in reg["features"] or name in names:
            raise ValueError(f"unknown or duplicate feature structure: {name}")
        names.add(name)
        _bool_map(item.get("fields"), reg["features"][name]["fields"], name)
    queues = device.get("queues")
    if not isinstance(queues, list) or not queues:
        raise ValueError("missing device queue capture")
    for queue in queues:
        if not isinstance(queue, dict):
            raise ValueError("queue entry must be an object")
        if (queue.get("pnext") != [] or queue.get("flags") != 0
                or type(queue.get("family")) is not int or queue["family"] < 0
                or not isinstance(queue.get("priorities"), list) or not queue["priorities"]
                or any(type(v) not in (int, float) or not math.isfinite(v) or not 0 <= v <= 1
                       for v in queue["priorities"])):
            raise ValueError("unsupported or incomplete queue state")
    physical = capture.get("physical_device", {})
    limits = physical.get("limits")
    if not isinstance(limits, dict) or set(limits) != set(reg["limits"]):
        raise ValueError("incomplete observed VkPhysicalDeviceLimits")
    for name, field in reg["limits"].items():
        values = limits[name] if field["count"] > 1 else [limits[name]]
        if not isinstance(values, list) or len(values) != field["count"]:
            raise ValueError(f"invalid observed limit: {name}")
        expected = (int, float) if field["type"] == "float" else (int,)
        if any(type(v) not in expected or not math.isfinite(v) for v in values):
            raise ValueError(f"invalid observed limit value: {name}")
    for name in ("api_version", "driver_version", "vendor_id", "device_id"):
        if type(physical.get(name)) is not int:
            raise ValueError(f"missing physical-device {name}")
    if not isinstance(physical.get("name"), str) or not physical["name"]:
        raise ValueError("missing physical-device name")
    return capture


def verify_replay_profile(text, capture_sha256, game, allow_host_platform=False):
    """Exact proof by default; host-platform omissions only when allowed."""
    rows = []
    malformed = False
    for line in text.splitlines():
        if line.startswith(PROOF_PREFIX):
            try:
                rows.append(json.loads(line[len(PROOF_PREFIX):]))
            except (ValueError, TypeError):
                malformed = True
    exact = dict(schema=SCHEMA, capture_sha256=capture_sha256, game=game,
                 vkCreateDevice_result=0, exact_features=True, exact_extensions=True)
    good = not malformed and len(rows) == 1 and rows[0] == exact
    if not good and allow_host_platform and not malformed and len(rows) == 1:
        row = dict(rows[0])
        omitted = row.pop("omitted_platform_extensions", None)
        good = (isinstance(omitted, list) and bool(omitted)
                and all(isinstance(x, str) for x in omitted)
                and len(set(omitted)) == len(omitted)
                and set(omitted) <= HOST_PLATFORM_EXTENSIONS
                and row == dict(exact, exact_extensions=False,
                                variant="host-platform-extensions-omitted"))
    return dict(verified=good, records=rows, malformed=malformed)


def _json_fields(fields, base, formats=None):
    parts = ['fputc(\'{\', out);']
    for i, name in enumerate(fields):
        spec = (formats or {}).get(name, dict(type="VkBool32", count=1))
        parts.append(f'fputs({json.dumps(("" if i == 0 else ",") + json.dumps(name) + ":")}, out);')
        count = spec["count"]
        if count > 1:
            parts.append("fputc('[', out);")
        for index in range(count):
            expr = base + name + (f"[{index}]" if count > 1 else "")
            if index:
                parts.append("fputc(',', out);")
            if spec["type"] == "float":
                parts.append(f'fprintf(out, "%.9g", (double){expr});')
            elif spec["type"] == "int32_t":
                parts.append(f'fprintf(out, "%lld", (long long){expr});')
            else:
                parts.append(f'fprintf(out, "%llu", (unsigned long long){expr});')
        if count > 1:
            parts.append("fputc(']', out);")
    parts.append("fputc('}', out);")
    return "\n".join(parts)


def capture_header(reg):
    lines = ["/* Generated from the pinned public Vulkan registry; do not edit. */",
             f'#define LIMEN_PROFILE_REGISTRY_SHA256 "{reg["sha256"]}"',
             "static void profile_core(FILE *out, const VkPhysicalDeviceFeatures *f) {",
             _json_fields(reg["core"], "f->"), "}",
             "static void profile_limits(FILE *out, const VkPhysicalDeviceLimits *p) {",
             _json_fields(reg["limits"], "p->", reg["limits"]), "}",
             "static int profile_feature(FILE *out, const VkBaseInStructure *base) {",
             "switch (base->sType) {"]
    for name, spec in reg["features"].items():
        guards = spec["providers"]
        if not guards:
            continue
        lines += ["#if " + " || ".join(f"defined({x})" for x in guards),
                  f'case {spec["stype"]}: {{',
                  "if (!out) return 1;",
                  f"const {name} *f = (const {name} *)base;",
                  f'fputs({json.dumps(chr(123)+json.dumps("name")+":"+json.dumps(name)+","+json.dumps("fields")+":")}, out);',
                  _json_fields(spec["fields"], "f->"),
                  "fputc('}', out); return 1; }", "#endif"]
    lines += ["default: return 0;", "}", "}"]
    return "\n".join(lines) + "\n"


def replay_header(capture, reg, game, digest, host_platform=False):
    """Generate explicit structures; never derive enablement from host queries.

    With host_platform, captured HOST_PLATFORM_EXTENSIONS the host lacks are
    omitted and named in a non-exact proof; every captured feature remains
    required."""
    dev, app = capture["device"], capture["application"]
    lines = ["// Private, opt-in profile for the pinned Fossilize source.",
             "#pragma once", "#include <cstdio>", "#include <vector>", "#include <cstring>",
             "static std::vector<const char *> &limen_guest_omitted() { static std::vector<const char *> v; return v; }",
             "struct LimenGuestProfile {",
             "VkPhysicalDeviceFeatures2 features2 = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2 };"]
    for index, item in enumerate(dev["feature_chain"]):
        lines.append(f'{item["name"]} f{index} = {{ {reg["features"][item["name"]]["stype"]} }};')
    lines += ["LimenGuestProfile() {"]
    for name, value in dev["core_features"].items():
        lines.append(f"features2.features.{name} = {value};")
    for index, item in enumerate(dev["feature_chain"]):
        for name, value in item["fields"].items():
            lines.append(f"f{index}.{name} = {value};")
        if index == 0:
            lines.append("features2.pNext = &f0;")
        else:
            lines.append(f"f{index-1}.pNext = &f{index};")
    lines += ["}", "LimenGuestProfile(const LimenGuestProfile &) = delete;",
              "void clear_features() {", "features2.features = {};"]
    for index, item in enumerate(dev["feature_chain"]):
        for name in item["fields"]:
            lines.append(f"f{index}.{name} = VK_FALSE;")
    captured = "{" + ",".join(json.dumps(x) for x in dev["extensions"]) + "}"
    if host_platform:
        allowed = "{" + ",".join(json.dumps(x) for x in sorted(HOST_PLATFORM_EXTENSIONS)) + "}"
        lines += ["}", "std::vector<const char *> omitted;",
                  "std::vector<const char *> extensions() const { std::vector<const char *> r;",
                  "for (const char *name : std::vector<const char *>" + captured + ") { bool skip = false;",
                  "for (const char *o : omitted) skip |= strcmp(o, name) == 0;",
                  "if (!skip) r.push_back(name); } return r; }",
                  "bool check(VkPhysicalDevice gpu, const std::vector<VkExtensionProperties> &available) {",
                  "omitted.clear(); limen_guest_omitted().clear();",
                  "for (const char *name : std::vector<const char *>" + captured + ") { bool found = false;",
                  "for (const auto &ext : available) found |= strcmp(name, ext.extensionName) == 0;",
                  "bool platform = false;",
                  "for (const char *a : std::vector<const char *>" + allowed + ") platform |= strcmp(a, name) == 0;",
                  "if (!found && platform) { omitted.push_back(name); limen_guest_omitted().push_back(name); continue; }",
                  'if (!found) { fprintf(stderr, "LIMEN_MSC_GUEST_PROFILE_ERROR missing_extension=%s\\n", name); return false; } }']
    else:
        lines += ["}", "std::vector<const char *> extensions() const { return " + captured + "; }",
                  "bool check(VkPhysicalDevice gpu, const std::vector<VkExtensionProperties> &available) {",
                  "for (const char *name : extensions()) { bool found = false;",
                  "for (const auto &ext : available) found |= strcmp(name, ext.extensionName) == 0;",
                  'if (!found) { fprintf(stderr, "LIMEN_MSC_GUEST_PROFILE_ERROR missing_extension=%s\\n", name); return false; } }']
    lines += ["if (!vkGetPhysicalDeviceFeatures2) return false;",
              "LimenGuestProfile supported; supported.clear_features();",
              "vkGetPhysicalDeviceFeatures2(gpu, &supported.features2);"]
    pairs = [(f"features2.features.{name}", value) for name, value in dev["core_features"].items()]
    pairs += [(f"f{i}.{name}", value) for i, item in enumerate(dev["feature_chain"])
              for name, value in item["fields"].items()]
    for expr, value in pairs:
        if value:
            lines.append(f'if (!supported.{expr}) {{ fprintf(stderr, "LIMEN_MSC_GUEST_PROFILE_ERROR missing_feature={expr}\\n"); return false; }}')
    lines += ["return true;", "}", "};",
              "static VkApplicationInfo limen_guest_application_info() {",
              "VkApplicationInfo app = { VK_STRUCTURE_TYPE_APPLICATION_INFO };",
              f'app.pApplicationName = {json.dumps(app["name"])};',
              f'app.pEngineName = {json.dumps(app["engine"])};',
              f'app.apiVersion = {app["api_version"]}u;',
              f'app.applicationVersion = {app["version"]}u;',
              f'app.engineVersion = {app["engine_version"]}u;',
              "return app;", "}",
              "static void limen_guest_profile_success() {"]
    proof = dict(schema=SCHEMA, capture_sha256=digest, game=game, vkCreateDevice_result=0,
                 exact_features=True, exact_extensions=not host_platform)
    if host_platform:
        proof["variant"] = "host-platform-extensions-omitted"
        prefix = PROOF_PREFIX + json.dumps(proof, separators=(",", ":"))[:-1] + ',"omitted_platform_extensions":['
        lines += [f"fputs({json.dumps(prefix)}, stderr);",
                  "for (size_t i = 0; i < limen_guest_omitted().size(); i++)",
                  'fprintf(stderr, "%s\\"%s\\"", i ? "," : "", limen_guest_omitted()[i]);',
                  'fputs("]}\\n", stderr);']
    else:
        lines += [f"fputs({json.dumps(PROOF_PREFIX + json.dumps(proof, separators=(',', ':')) + chr(10))}, stderr);"]
    lines += ["}",
              "static void limen_guest_host_limits(const VkPhysicalDeviceLimits &host) {"]
    # Limits cannot be enabled through vkCreateDevice. Preserve actual host
    # properties and explicitly report differences rather than spoofing them.
    for name, spec in reg["limits"].items():
        guest = capture["physical_device"]["limits"][name]
        values = guest if spec["count"] > 1 else [guest]
        for index, value in enumerate(values):
            expr = name + (f"[{index}]" if spec["count"] > 1 else "")
            lines.append(f'if (host.{expr} != {repr(value)}) fprintf(stderr, "LIMEN_MSC_GUEST_LIMIT_DIFFERENCE field={expr} guest=%.17g host=%.17g\\n", (double){repr(value)}, (double)host.{expr});')
    lines += ["}"]
    return "\n".join(lines) + "\n"


def transform_fossilize(text, capture):
    """Pinned, narrow replacement of host feature policy; keeps replay machinery."""
    if hashlib.sha256(text.encode()).hexdigest() != DEVICE_CPP_SHA256:
        raise ValueError("Fossilize cli/device.cpp differs from reviewed upstream pin")
    def replace_once(old, new):
        nonlocal text
        if text.count(old) != 1:
            raise ValueError(f"private Fossilize transformation anchor differs: {old[:60]}")
        text = text.replace(old, new, 1)
    replace_once('#include "logging.hpp"',
                 '#include "logging.hpp"\n#include "limen_guest_profile.hpp"')
    replace_once("bool VulkanDevice::init_device(const Options &opts)\n{",
        "bool VulkanDevice::init_device(const Options &incoming_opts)\n{\n"
        "\tVkApplicationInfo guest_app = limen_guest_application_info();\n"
        "\tOptions opts = incoming_opts;\n"
        "\topts.application_info = &guest_app;")
    start = text.index("\tfor (auto &ext : device_ext_props)\n")
    end = text.index("\n\t// Just pick one graphics queue.", start)
    text = text[:start] + (
        "\t// Exact successful guest device enablement, never host defaults.\n"
        "\tLimenGuestProfile guest_profile;\n"
        "\tif (!guest_profile.check(gpu, device_ext_props)) return false;\n"
        "\tactive_device_extensions = guest_profile.extensions();\n"
        "\tbool has_device_features2 = true;\n"
        "\tVkPhysicalDeviceFeatures2 &gpu_features2 = guest_profile.features2;\n"
        "\tVkPhysicalDeviceProperties2 gpu_props2 = { VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2 };\n"
        "\t// Query, never enable, properties for every advertised extension: the\n"
        "\t// feature filter reads core-promoted limits (float controls, descriptor\n"
        "\t// indexing) that the capture's enabled list does not name.\n"
        "\tstd::vector<const char *> queried_property_extensions;\n"
        "\tfor (auto &ext : device_ext_props)\n"
        "\t\tqueried_property_extensions.push_back(ext.extensionName);\n"
        "\tgpu_props2.pNext = build_pnext_chain(props, api_version, queried_property_extensions.data(),\n"
        "\t                                     uint32_t(queried_property_extensions.size()));\n"
        "\tvkGetPhysicalDeviceProperties2(gpu, &gpu_props2);\n"
        "\tlimen_guest_host_limits(gpu_props2.properties.limits);\n"
    ) + text[end:]
    def enabled(field):
        return any(item["fields"].get(field) == 1 for item in capture["device"]["feature_chain"])
    replace_once("\tsupports_module_identifiers = features.shader_module_identifier.shaderModuleIdentifier == VK_TRUE;",
                 "\tsupports_module_identifiers = " + ("true" if enabled("shaderModuleIdentifier") else "false") +
                 ";\n\tpipeline_stats = " + ("true" if enabled("pipelineExecutableInfo") else "false") + ";")
    # The optional binary-key diagnostic would otherwise add an uncaptured feature.
    replace_once('if (env && strcmp(env, "1") == 0)',
                 'if (env && strcmp(env, "1") == 0)\n\t{\n'
                 '\t\tLOGE("Exact guest profile forbids adding pipelineBinary for a diagnostic.\\n");\n'
                 '\t\treturn false;\n\t}\n\tif (false)')
    replace_once("\tvolkLoadDevice(device);",
                 "\tlimen_guest_profile_success();\n\tvolkLoadDevice(device);")
    return text


def main():
    p = argparse.ArgumentParser(description=__doc__)
    sub = p.add_subparsers(dest="command", required=True)
    gen = sub.add_parser("generate-capture", help="prepare only; no compiler or VM is launched")
    gen.add_argument("--registry", type=Path, required=True)
    gen.add_argument("--output", type=Path, required=True)
    for command in ("validate", "prepare-replay"):
        q = sub.add_parser(command)
        q.add_argument("--capture", type=Path, required=True)
        q.add_argument("--registry", type=Path, required=True)
        q.add_argument("--game", choices=GAMES, required=True)
        if command == "prepare-replay":
            q.add_argument("--fossilize-source", type=Path, required=True)
            q.add_argument("--output", type=Path, required=True)
            q.add_argument("--host-platform-extensions", action="store_true",
                           help="omit missing guest-only display/fd-sharing extensions; proof is not exact")
    a = p.parse_args()
    try:
        reg = registry(a.registry)
        if a.command == "generate-capture":
            a.output.mkdir(parents=True, exist_ok=False)
            (a.output/"msc_guest_profile_registry.h").write_text(capture_header(reg))
            source = Path(__file__).with_name("msc_guest_profile_layer.c")
            shutil.copyfile(source, a.output/source.name)
            manifest = dict(file_format_version="1.2.0", layer=dict(name=LAYER,
                type="GLOBAL", library_path="./liblimen_msc_device_capture.so",
                api_version="1.4.0", implementation_version="1",
                description="Opt-in successful guest vkCreateDevice capture"))
            (a.output/"VkLayer_LIMEN_msc_device_capture.json").write_text(json.dumps(manifest, indent=2)+"\n")
            result = dict(schema=SCHEMA, prepared=True, compiled=False, guest_capture_run=False,
                          registry_sha256=reg["sha256"], source_sha256=sha256(source),
                          feature_structures=len(reg["features"]), core_fields=len(reg["core"]),
                          limits=len(reg["limits"]))
            (a.output/"preparation.json").write_text(json.dumps(result, indent=2)+"\n")
            print(json.dumps(result))
            return 0
        capture = validate_capture(load_json(a.capture), reg, a.game)
        digest = sha256(a.capture)
        if a.command == "validate":
            print(json.dumps(dict(valid=True, game=a.game, capture_sha256=digest,
                                  application=capture["application"])))
            return 0
        source = a.fossilize_source/"cli/device.cpp"
        original = source.read_text()
        modified = transform_fossilize(original, capture)
        header = replay_header(capture, reg, a.game, digest, a.host_platform_extensions)
        a.output.mkdir(parents=True, exist_ok=False)
        (a.output/"limen_guest_profile.hpp").write_text(header)
        (a.output/"device.cpp").write_text(modified)
        (a.output/"device.cpp.patch").write_text("".join(difflib.unified_diff(
            original.splitlines(True), modified.splitlines(True),
            fromfile="a/cli/device.cpp", tofile="b/cli/device.cpp")))
        result = dict(schema=SCHEMA, prepared=True, compiled=False, replay_run=False,
                      game=a.game, capture=str(a.capture.resolve()), capture_sha256=digest,
                      registry_sha256=reg["sha256"], source_sha256=DEVICE_CPP_SHA256,
                      exact_extensions=not a.host_platform_extensions,
                      generated_sha256={name: sha256(a.output/name) for name in
                          ("limen_guest_profile.hpp", "device.cpp", "device.cpp.patch")},
                      limits_policy="observed guest core limits retained; native host limits remain actual and differences are logged",
                      queue_policy="one native graphics queue for pipeline creation; guest queue allocation recorded, not recreated")
        (a.output/"preparation.json").write_text(json.dumps(result, indent=2)+"\n")
        print(json.dumps(result))
        return 0
    except (ValueError, KeyError, OSError, ET.ParseError) as error:
        p.error(str(error))


if __name__ == "__main__":
    raise SystemExit(main())
