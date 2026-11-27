"""Native workload adapter, edits only a new disposable profiling clone."""
from __future__ import annotations
import importlib.machinery
import importlib.util
import json
import hashlib
import os
import re
from pathlib import Path
import shlex
import shutil
import subprocess
from graphics_backends import configure_host_vulkan_environment, host_vulkan_identity
from ext4_image import read_only_check, write_check_log, verified_clean

ROOT = Path(__file__).resolve().parents[1]


def probe_helpers():
    loader = importlib.machinery.SourceFileLoader("native_capability_helpers", str(ROOT / "scripts/run-guest-capability-probe"))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


def sevenzip_command(scene: str) -> list[str]:
    root = "/opt/limen/benchmarks/7zip"
    if scene == "sevenzip-native":
        command = [f"{root}/7zz"]
    elif scene == "sevenzip-linux-x64":
        command = ["/usr/bin/FEX", f"{root}/7zzs-x64"]
    elif scene in ("sevenzip-x86", "sevenzip-x64"):
        binary = "7za-x86.exe" if scene == "sevenzip-x86" else "7za-x64.exe"
        command = ["/usr/local/bin/proton-run", f"{root}/{binary}"]
    else:
        raise ValueError("unsupported CPU benchmark scene")
    return command + ["b", "10", "-mmt=4", "-md=22"]


def wrapper(workload: str, driver: str, profile: str, duration: int, warmup: int, scene: str, tools: bool, gdb: bool = False) -> str:
    if workload == "glmark2":
        if scene not in ("build", "texture", "shading", "bump", "refract"):
            raise ValueError("unsupported glmark2 scene")
        command = ["glmark2", "--size", "1280x720", "--benchmark", f"{scene}:duration={duration}"]
    elif workload == "vkcube":
        command = ["timeout", "-s", "TERM", str(duration), "/root/vkcube-native", "--wsi", "xcb", "--c", "1000000", "--width", "1280", "--height", "720"]
    elif workload == "vkmark":
        command = ["vkmark", "--size", "1280x720", "--benchmark", f"build:duration={duration}"]
    elif workload == "cpu":
        command = sevenzip_command(scene)
    else:
        raise ValueError("unsupported native workload")
    if gdb:
        diagnostic = ['gdb', '--batch', '-ex', 'run', '-ex', 'info registers',
                      '-ex', 'x/8i $pc', '-ex', 'thread apply all bt',
                      '-ex', 'info sharedlibrary', '--args']
        command = command[:4] + diagnostic + command[4:] if workload == 'vkcube' else diagnostic + command
    setup = "tar -C / -xf /root/native-tools.tar\n" if tools else ""
    setup += f"export LIMEN_GRAPHICS_PROFILE={shlex.quote(profile)}\n. /usr/local/lib/limen/graphics-profile-env\n"
    if workload == "cpu":
        setup += "export FEX_TSOENABLED=1 FEX_PROFILESTATS=1 PROTON_LOG=1\n"
        if scene == 'sevenzip-linux-x64':
            setup += 'export FEX_ROOTFS=/\n/usr/bin/FEXGetConfig --tso-emulation-info\n'
    phase_setup = ""
    phase_finish = ""
    shutdown = ""
    if workload == 'cpu' and scene == 'sevenzip-linux-x64':
        shutdown = '/usr/bin/FEXServer --kill || status=$?\ntimeout 15 /usr/bin/FEXServer --wait || status=$?\n'
    if workload == "cpu":
        phase_setup = 'export PROTON_LOG_DIR="/root/proton-cpu-$phase"\n mkdir -p "$PROTON_LOG_DIR"\n '
        phase_finish = 'if test -f "$PROTON_LOG_DIR/steam-480.log"; then cat "$PROTON_LOG_DIR/steam-480.log" >> "/root/pathway-$phase.log"; fi\n '
    if driver == "zink":
        setup += "export LD_LIBRARY_PATH=/opt/limen/zink/lib/aarch64-linux-gnu\nexport LIBGL_DRIVERS_PATH=/opt/limen/zink/lib/aarch64-linux-gnu/dri\nexport MESA_LOADER_DRIVER_OVERRIDE=zink GALLIUM_DRIVER=zink\n"
    elif workload == "glmark2":
        setup += "export MESA_LOADER_DRIVER_OVERRIDE=virtio_gpu GALLIUM_DRIVER=virgl\n"
    return """#!/bin/sh
set -u
export DISPLAY=:99 XDG_RUNTIME_DIR=/tmp
export PATH=/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
export LIBGL_DEBUG=verbose VK_LOADER_DEBUG=driver
export VK_DRIVER_FILES=/usr/share/vulkan/icd.d/virtio_icd.json
mkdir -p /mnt/mac/Shared
mountpoint -q /mnt/mac/Shared || mount -t virtiofs Shared /mnt/mac/Shared || exit 1
test -d /mnt/mac/Shared/LimenProfileControl || exit 1
ln -s /mnt/mac/Shared/LimenProfileControl /root/pathway-control
""" + setup + f"sleep {warmup}\n" + """status=0
for phase in cold warm; do
 until test -f "/root/pathway-control/begin-$phase"; do sleep .2; done
 echo "LIMEN_PROFILE_PHASE_BEGIN:$phase"
 touch "/root/pathway-control/ready-$phase"
 """ + phase_setup + shlex.join(command) + """ > /root/pathway-$phase.log 2>&1 &
 app=$!
 sleep 1
 cat /proc/$app/maps > /root/pathway-$phase-maps.txt 2>&1 || true
 if command -v perf >/dev/null 2>&1; then
   perf stat -I 1000 -x , -e task-clock,context-switches,cpu-migrations,page-faults -p "$app" -o /root/pathway-$phase-perf.txt -- sleep """ + str(max(1, duration - 2)) + """ &
   collector=$!
 else
   echo 'guest perf unavailable' > /root/pathway-$phase-perf.txt
   collector=
 fi
 wait "$app"; result=$?
 if test -n "$collector"; then kill -INT "$collector" 2>/dev/null || true; wait "$collector" || true; fi
 """ + phase_finish + """
 cat /root/pathway-$phase.log
 echo "LIMEN_PROFILE_PHASE_END:$phase:$result"
 echo "$result" > "/root/pathway-control/done-$phase"
 """ + ("test \"$result\" = 0 || test \"$result\" = 124 || status=$result" if workload == "vkcube" else "test \"$result\" = 0 || status=$result") + """
 until test -f "/root/pathway-control/finish-$phase"; do sleep .2; done
done
""" + shutdown + 'exit "$status"\n'


def desktop_release_parameter(enabled: bool, workload: str | None, profile: str) -> str:
    if not enabled:
        return ''
    if workload != 'desktop' or profile != 'zink-venus':
        raise ValueError('source-read release fences require the experimental Zink desktop')
    return ' virtio_gpu.limen_scanout_release=1'


def guest_environment_exports(values: list[str]) -> list[str]:
    exports = []
    for variable in values:
        key, separator, value = variable.partition('=')
        if not separator or not re.fullmatch(r'[A-Za-z_][A-Za-z0-9_]*', key):
            raise ValueError('invalid guest environment name')
        exports.append(f'export {key}={shlex.quote(value)}')
    return exports


def uses_venus_desktop_control(native, profile, client, transport, client_gl='session'):
    """An explicit Venus client may compare compositors on the same host ICD."""
    return (native == 'desktop' and profile == 'virgl-angle' and
            (client == 'vkcube' or (client == 'firefox' and client_gl == 'zink')) and
            transport == 'venus')


def collection_target(native, scene, requested=None):
    from guest_profile import process_target
    target = 'labwc' if native == 'desktop' else native
    if native == 'cpu':
        target = {'sevenzip-native': '7zz', 'sevenzip-linux-x64': '7zzs-x64',
                  'sevenzip-x86': '7za-x86.exe', 'sevenzip-x64': '7za-x64.exe'}[scene]
    return process_target(Path(target), requested)


def prepare(args, selected, scratch: Path, evidence: Path):
    exports = guest_environment_exports(args.guest_env)
    gfxstream = selected.transport_id == 'gfxstream'
    candidate = gfxstream_inputs(args, gfxstream)
    if selected.name == "dxmt":
        raise ValueError("native Neptune adapter is not implemented")
    h = probe_helpers()
    seed = args.seed.resolve() if args.seed else ROOT / "build/guest/runtime-dev.ext4"
    if not seed.is_relative_to(ROOT / "build") or "app-support" in seed.parts:
        raise ValueError("native seed must be a developer artifact under checkout .cache")
    disk = scratch / "runtime.ext4"
    if disk.exists():
        raise ValueError("native disposable disk already exists")
    desktop = args.native == 'desktop'
    if args.desktop_profile == 'zink-venus' and not desktop:
        raise ValueError('experimental Zink desktop is supported only by --native desktop')
    if not desktop:
        h.extract_seed(seed, disk)
    def identity_file(path):
        with path.open('rb') as stream:
            return hashlib.file_digest(stream, 'sha256').hexdigest()
    guest_identity = dict(seed_sha256=identity_file(seed), native_tools_sha256=identity_file(args.native_tools.resolve()) if args.native_tools else None)
    if gfxstream:
        runtime = candidate['guest_runtime']
        for line in (runtime / 'artifacts.sha256').read_text().splitlines():
            expected, relative = line.split(maxsplit=1)
            source = runtime / relative.strip()
            if not source.resolve().is_relative_to(runtime) or identity_file(source) != expected:
                raise ValueError('gfxstream guest artifact checksum mismatch')
        for directory in ('/opt/limen', '/opt/limen/gfxstream', '/opt/limen/gfxstream/lib', '/opt/limen/gfxstream/icd.d'):
            h.guest_mkdir(disk, directory)
        for relative in ('lib/libvulkan_gfxstream.so', 'icd.d/gfxstream_icd.json'):
            h.guest_write(disk, runtime / relative, '/opt/limen/gfxstream/' + relative,
                          executable=relative.endswith('.so'))
            guest_identity['gfxstream_' + relative] = identity_file(runtime / relative)
        guest_identity['gfxstream_build_lock_sha256'] = identity_file(runtime / 'build.lock')
    host = "kosmickrisp" if "kosmickrisp" in selected.name else "moltenvk"
    driver = args.native_driver
    if desktop and args.desktop_profile == 'zink-venus' and selected.transport_id != 'venus':
        raise ValueError('Zink desktop requires an explicit Venus backend')
    mixed_venus_control = uses_venus_desktop_control(
        args.native, args.desktop_profile,
        getattr(args, 'desktop_client', 'firefox'), selected.transport_id,
        getattr(args, 'desktop_client_gl', 'session'))
    if desktop and args.desktop_profile.startswith('virgl') and selected.name not in ('wined3d-gl', 'virgl-cgl') and not mixed_venus_control:
        raise ValueError('VirGL desktop profiling requires its explicit backend')
    if desktop and args.desktop_profile.startswith('virgl') and args.desktop_renderer != 'gles2':
        raise ValueError('VirGL desktop requires the GLES renderer; Vulkan would change transport')
    if args.native == "glmark2" and driver == "virgl" and selected.name not in ("wined3d-gl", "virgl-cgl"):
        raise ValueError("native VirGL requires the explicit wined3d-gl or virgl-cgl backend")
    if args.native == "glmark2" and driver == "zink" and selected.name in ("wined3d-gl", "virgl-cgl"):
        raise ValueError("native Zink requires an explicit Venus backend")
    if args.desktop_profile == "virgl-cgl" and (selected.name != "virgl-cgl" or (driver != "virgl" and not desktop)):
        raise ValueError("mixed CGL/Venus native imports are not qualified")
    if desktop:
        from desktop_profile_workload import prepare as prepare_desktop
        guest_identity.update(prepare_desktop(args, seed, disk, scratch, evidence, h))
    elif driver == "zink" and args.native == "glmark2":
        h.copy_zink(disk, ROOT / "build/runtime/zink-guest")
        guest_identity['zink_build_lock_sha256'] = identity_file(ROOT / 'build/runtime/zink-guest/build.lock')
    if args.native == "vkcube":
        h.guest_dump(disk, "/usr/bin/vkcube", scratch / "vkcube-native")
        h.guest_write(disk, scratch / "vkcube-native", "/root/vkcube-native", executable=True)
    if args.native_tools:
        h.guest_write(disk, args.native_tools.resolve(), "/root/native-tools.tar")
    script = scratch / "workload.sh"
    if not desktop:
        profile = 'dxvk-' + host if gfxstream else selected.graphics_profile
        script.write_text(wrapper(args.native, driver, profile, args.duration, args.warmup, args.native_scene, bool(args.native_tools), getattr(args, 'native_gdb', False)))
        if gfxstream:
            script.write_text(script.read_text().replace('status=0\n',
                'export VK_DRIVER_FILES=/opt/limen/gfxstream/icd.d/gfxstream_icd.json\nstatus=0\n'))
    if not desktop:
        script.write_text(script.read_text().replace("status=0\n", "\n".join(exports)+"\nstatus=0\n"))
        guest_identity['workload_script_sha256'] = identity_file(script)
        h.guest_write(disk, script, "/usr/bin/vkcube", executable=True)
        h.guest_write(disk, ROOT / "guest/runtime/limen-runtime-init", "/usr/sbin/limen-runtime-init", executable=True)
    h.guest_write(disk, ROOT / "guest/runtime/graphics-profile-env", "/usr/local/lib/limen/graphics-profile-env", executable=True)
    from guest_profile import install
    target = collection_target(args.native, args.native_scene,
                               getattr(args, 'guest_process_name', None))
    diagnostic = install(disk, target)
    (evidence / "guest-profile-injection.json").write_text(json.dumps(diagnostic, indent=2)+"\n")
    checked = read_only_check(disk)
    write_check_log(checked, evidence / "fsck-before-boot.log")
    if not verified_clean(checked):
        raise ValueError("native edited clone failed fsck")
    vmm = (args.vmm or (ROOT / "build/runtime/virgl-cgl/limen-vmm" if args.desktop_profile == "virgl-cgl" else ROOT / "target/release/limen-vmm")).resolve()
    env = os.environ.copy()
    env['LIMEN_DESKTOP_CONTEXT_NAMES'] = 'labwc' if args.native == 'desktop' else 'Xorg'
    if getattr(args, 'background_window', False):
        env['LIMEN_BACKGROUND_WINDOW'] = '1'
    lane = configure_host_vulkan_environment(env, ROOT, host)
    if not env.get("VK_DRIVER_FILES"):
        icd = evidence / "host-driver.json"
        icd.write_text(json.dumps({"file_format_version":"1.0.0", "ICD":{"library_path":env["VIRGL_VULKAN_LIBRARY"],"api_version":"1.4.0","is_portability_driver":True}}, indent=2)+"\n")
        env["VK_DRIVER_FILES"] = str(icd)
    renderer = ROOT / ("build/build/virgl-cgl" if args.desktop_profile == "virgl-cgl" else "build/upstream/virglrenderer/build-limen")
    common_renderer = getattr(args, 'native_renderer_build_dir', None)
    if common_renderer:
        renderer = common_renderer.resolve()
        if not renderer.is_relative_to(ROOT / 'build') or not all((renderer / p).is_file() for p in
                ('server/virgl_render_server', 'src/libvirglrenderer.dylib')):
            raise ValueError('native renderer must be a prepared checkout .cache build')
        if gfxstream and renderer != candidate['renderer']:
            raise ValueError('native renderer and gfxstream renderer must match')
    if gfxstream:
        renderer = candidate['renderer']
        env['LIMEN_GFXSTREAM_CAPSET_FILE'] = str(candidate['capset'])
    env["RENDER_SERVER_EXEC_PATH"] = str(renderer / "server/virgl_render_server")
    dirs = [str(renderer / "src"), str(ROOT / ("build/runtime/epoxy-cgl/lib" if args.desktop_profile == "virgl-cgl" else "build/runtime/epoxy-angle/lib"))]
    if common_renderer:
        dirs.append(str(ROOT / 'build/runtime/gfxstream/lib'))
    if args.desktop_profile == "virgl-angle":
        dirs.append(str(ROOT / "build/runtime/angle/lib"))
    dirs += ["/opt/homebrew/opt/libslirp/lib", "/opt/homebrew/opt/glib/lib", "/opt/homebrew/opt/gettext/lib", "/opt/homebrew/opt/pcre2/lib"]
    env["DYLD_LIBRARY_PATH"] = os.pathsep.join([env.get("DYLD_LIBRARY_PATH", ""), *dirs])
    if gfxstream:
        env['DYLD_LIBRARY_PATH'] = os.pathsep.join([
            str(ROOT / 'build/runtime/kosmickrisp/loader/lib'),
            str(ROOT / 'build/runtime/gfxstream/lib'), env['DYLD_LIBRARY_PATH']])
    env.update(LIMEN_PROFILE="1", LIMEN_PRESENTATION_TRACE="1", DYLD_PRINT_LIBRARIES="1")
    (evidence / "host-environment.json").write_text(json.dumps({k:env[k] for k in ["VK_DRIVER_FILES", "VIRGL_VULKAN_LIBRARY", "DYLD_LIBRARY_PATH", "RENDER_SERVER_EXEC_PATH", "LIMEN_PROFILE"]}, indent=2)+"\n")
    if getattr(args, 'background_window', False):
        (evidence / 'background-window.json').write_text(json.dumps({
            'LIMEN_BACKGROUND_WINDOW': env['LIMEN_BACKGROUND_WINDOW'],
            'capture_focus_retry': False,
        }, indent=2) + '\n')
    command_line = f"console=ttyAMA0 loglevel=3 root=/dev/vda rootfstype=ext4 rw init=/sbin/limen-runtime-init arm64.nosve arm64.nosme limen.vulkan_window=1 limen.vulkan_window_timeout_seconds=600 limen.vulkan_lane={host} limen.vulkan_lane_qualified=1"
    if desktop:
        profile = 'opengl-zink-' + host if args.desktop_profile == 'zink-venus' else 'opengl-virgl'
        command_line = f"console=ttyAMA0 loglevel=3 root=/dev/vda rootfstype=ext4 rw init=/sbin/limen-runtime-init arm64.nosve arm64.nosme limen.linux_shell=1 limen.linux_shell_test=1 limen.desktop=labwc limen.desktop_probe=1 limen.desktop_profile={profile} limen.labwc_renderer={args.desktop_renderer} limen.vulkan_lane={host} limen.vulkan_lane_qualified=1"
    command_line += " limen.control=1 limen.runtime_control=1"
    if desktop and getattr(args, 'desktop_image_trace', False):
        command_line += ' limen.desktop_image_trace=1'
    command_line += desktop_release_parameter(
        getattr(args, 'desktop_release_fence', False), args.native, args.desktop_profile)
    command = [str(vmm), "hvf-boot", "--kernel", str(ROOT / "build/boot/linux-6.18.52-4k/Image"), "--initrd", str(ROOT / "build/boot/alpine-3.24.2/initramfs-limen"), "--disk", str(disk), "--gpu", "--graphics", "--display", "--display-width", "1280", "--display-height", "720", "--cpus", str(args.cpus), "--memory-mib", str(args.memory_mib), "--command-line", command_line, "--success-marker", "LIMEN_RUNTIME_COMPLETE", "--wait-for-poweroff"]
    command += ['--control', '--keep-control-session']
    if desktop:
        command.append('--input')
    # Sign only an owned copy; don't change a caller's binary or installed app.
    owned_vmm = scratch / "limen-vmm"
    shutil.copy2(vmm, owned_vmm)
    subprocess.run(["codesign", "--force", "--sign", "-", "--entitlements", str(ROOT / "config/limen-vmm.entitlements"), str(owned_vmm)], check=True, capture_output=True)
    command[0] = str(owned_vmm)
    control = scratch / "control"
    control.mkdir()
    if desktop:
        control.chmod(0o777)
    command += ["--share", "LimenProfileControl="+str(control)]
    uses_virgl = ((args.native == "glmark2" and driver == "virgl") or
                  (desktop and args.desktop_profile.startswith('virgl') and not mixed_venus_control))
    identity = {"backend_resolution":dict(host_vulkan_lane=host_vulkan_identity(ROOT, host) if not uses_virgl else {}, host_driver=args.desktop_profile if uses_virgl else host, translator_id="native-opengl" if args.native == "glmark2" else "native-vulkan", transport="VirGL" if uses_virgl else "Venus", guest_artifacts=guest_identity, host_artifacts=dict(init_sha256=identity_file(ROOT / 'guest/runtime/limen-runtime-init'), graphics_policy_sha256=identity_file(ROOT / 'guest/runtime/graphics-profile-env')), presentation_identity=dict(vmm_sha256=identity_file(vmm), renderer_sha256=identity_file(renderer / 'src/libvirglrenderer.dylib')))}
    if gfxstream:
        resolution = identity['backend_resolution']
        loader = ROOT / 'build/runtime/kosmickrisp/loader/lib/libvulkan.dylib'
        configured = resolution['host_vulkan_lane']['library']
        if host == 'kosmickrisp' and identity_file(loader) != configured['sha256']:
            raise ValueError('gfxstream Vulkan loader alias differs from pinned loader')
        if host == 'kosmickrisp':
            resolution['host_vulkan_lane']['configured_library'] = configured
            resolution['host_vulkan_lane']['library'] = dict(path=str(loader), sha256=identity_file(loader))
        resolution['transport'] = 'gfxstream'
        resolution['guest_artifacts'].update(
            host_backend_sha256=identity_file(ROOT / 'build/runtime/gfxstream/lib/libgfxstream_backend.0.dylib'),
            capset_sha256=identity_file(candidate['capset']))
        resolution['experimental_native_probe'] = True
    if desktop:
        identity['backend_resolution']['translator_id'] = 'labwc-' + args.desktop_renderer
    if args.native == 'cpu':
        identity['backend_resolution']['translator_id'] = args.native_scene
    return command, env, disk, identity


def gfxstream_inputs(args, enabled: bool) -> dict:
    paths = [getattr(args, name, None) for name in
             ('gfxstream_renderer_build_dir', 'gfxstream_capset', 'gfxstream_guest_runtime')]
    if not enabled:
        if any(paths):
            raise ValueError('gfxstream inputs require a gfxstream backend')
        return {}
    if args.native not in ('vkcube', 'vkmark', 'glmark2') or args.desktop_profile != 'virgl-angle':
        raise ValueError('gfxstream native probes require the explicit VirGL/ANGLE desktop')
    if not all(paths):
        raise ValueError('gfxstream requires explicit renderer, capset and guest runtime')
    renderer, capset, guest = [p.resolve() for p in paths]
    if any(not p.is_relative_to(ROOT / 'build') for p in (renderer, capset, guest)):
        raise ValueError('gfxstream native probe components must be checkout .cache artifacts')
    if capset.stat().st_size != 112:
        raise ValueError('gfxstream capset must contain exactly 112 bytes')
    for path in (renderer / 'server/virgl_render_server', renderer / 'src/libvirglrenderer.dylib',
                 guest / 'build.lock', guest / 'artifacts.sha256'):
        if not path.is_file():
            raise ValueError(f'missing gfxstream component: {path}')
    return dict(renderer=renderer, capset=capset, guest_runtime=guest)


def finish(disk: Path, evidence: Path) -> dict:
    h = probe_helpers()
    from guest_profile import collect
    collect(disk, evidence)
    from desktop_profile_workload import collect as collect_desktop
    collect_desktop(disk, evidence, h)
    checked = read_only_check(disk)
    write_check_log(checked, evidence / "fsck.log")
    for phase in ["cold", "warm"]:
        for suffix in [".log", "-maps.txt", "-perf.txt"]:
            h.guest_dump(disk, f"/root/pathway-{phase}{suffix}", evidence / f"guest-{phase}{suffix}", required=False)
    return {"clean":verified_clean(checked), "raw_exit_status":checked.returncode}
