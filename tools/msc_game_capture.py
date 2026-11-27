#!/usr/bin/env python3
"""Prepare or verify the opt-in MSC game capture boundary; never start a VM/game."""
from __future__ import annotations
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat

ROOT = Path(__file__).resolve().parents[1]
LAYERS = {
    "VkLayer_LIMEN_msc_device_capture.json":
        ("VK_LAYER_LIMEN_msc_device_capture", "liblimen_msc_device_capture.so"),
    "VkLayer_LIMEN_private_fossilize.json":
        ("VK_LAYER_VALVE_steam_fossilize_1", "libVkLayer_steam_fossilize.so"),
}
GUEST_SETTINGS = "/mnt/mac/Shared/LimenSettings/msc-capture"
GUEST_LOGS = "/mnt/mac/Shared/LimenLogs/msc-capture"
# Capture admission is by Steam AppID, never by executable or engine name:
# launchers and games can create several devices using different translators.
MULTIGAME_APP_IDS = (
    "230410",   # Warframe
    "238960",   # Path of Exile
    "570",      # Dota 2 (Windows/Proton)
    "12210",    # Grand Theft Auto IV
    "5353770",  # CarSim Racing Demo
    "2938050",  # Real Car Drift Racing
    "2249600",  # Drag Racing 3D: Streets 2
    "2231770",  # Resident Evil 4 Chainsaw Demo
    "2738000",  # Final Fantasy XVI Demo
    "1224230",  # Detroit: Become Human Demo
    "754730",   # Wolfenstein II Demo
)


def digest(path):
    with Path(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def regular(path):
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
        raise ValueError(f"not a private regular artifact: {path}")
    return info


def prepare(source, output, session, app_ids):
    if not re.fullmatch(r"[a-z0-9][a-z0-9_-]{0,95}", session):
        raise ValueError("invalid capture session")
    if (not app_ids or len(set(app_ids)) != len(app_ids) or len(app_ids) > 32
            or any(not re.fullmatch(r"[1-9][0-9]{0,9}", appid)
                   or int(appid) > 0xffffffff for appid in app_ids)):
        raise ValueError("invalid capture app IDs")
    source = Path(source).resolve(strict=True)
    output = Path(output).absolute()
    owned = ROOT / "build/results"
    if ".." in output.parts or not output.is_relative_to(owned) or output == owned:
        raise ValueError("output must be a new directory inside this checkout's build/results")
    if any(path.is_symlink() or not path.is_dir() for path in (ROOT / "build", owned)):
        raise ValueError("results root is not a regular directory")
    current = owned
    for part in output.relative_to(owned).parts:
        current /= part
        if current.is_symlink() or (current.exists() and not current.is_dir()):
            raise ValueError("output path is redirected")
    if output.exists():
        raise ValueError("refusing to overwrite an existing capture staging directory")
    payloads = {}
    for manifest, (layer_name, library) in LAYERS.items():
        for name in (manifest, library):
            path = source / name
            if regular(path).st_size > 64 * 1024 * 1024:
                raise ValueError("capture artifact exceeds size limit")
            payloads[name] = path.read_bytes()
        layer = json.loads(payloads[manifest]).get("layer", {})
        if (layer.get("name") != layer_name or layer.get("type") != "GLOBAL"
                or layer.get("library_path") != "./" + library):
            raise ValueError("capture manifest redirects its layer")
        elf = payloads[library]
        if elf[:6] != b"\x7fELF\x02\x01" or int.from_bytes(elf[18:20], "little") != 183:
            raise ValueError("capture library is not native AArch64 ELF")
    output.mkdir(parents=True, exist_ok=False)
    for name, data in payloads.items():
        (output / name).write_bytes(data)
    config = dict(schema_version=1, session=session, app_ids=app_ids,
                  artifacts={name: hashlib.sha256(data).hexdigest()
                             for name, data in sorted(payloads.items())})
    (output / "game-capture.json").write_text(json.dumps(config, indent=2) + "\n")
    # No game launch and no parent-process Vulkan injection. The source adapter
    # applies the frozen configuration after Steam/Proton set the child env.
    launcher = """#!/bin/sh
set -eu
capture_error() {
    printf '%s\\n' "$1" >&2
    if test -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" \\
        && test -x /usr/local/bin/limen-quick-settings; then
        /usr/local/bin/limen-quick-settings --error 'Recording Couldn’t Start' "$1" || true
    fi
    exit 1
}
test "$#" -eq 0 || capture_error 'Open Record With Steam without adding a game.'
test "$(id -un)" = limen || capture_error 'Open Record With Steam from the Limen desktop.'
test -r "@SETTINGS@/game-capture.json" || \\
    capture_error "Recording settings are missing. Prepare recording again, then try again."
records=@LOGS@/@SESSION@
mkdir -p "$records/proton" || \\
    capture_error "Limen couldn’t save the recording log. Check available storage, then try again."
if ! ( : >> "$records/launcher.log" ); then
    capture_error "Limen couldn’t save the recording log. Check available storage, then try again."
fi
test -x /usr/local/bin/limen-steam || \\
    capture_error "Steam is unavailable. Update Limen, then try again."
steam_running() {
    if pgrep -u "$(id -u)" -x 'steam|steam.sh|steamwebhelper|reaper' >/dev/null 2>&1; then
        return 0
    else
        process_status=$?
        test "$process_status" -eq 1 || \\
            capture_error "Limen couldn’t check whether Steam is open. Try again."
        return 1
    fi
}
if steam_running; then
    if test -z "${DISPLAY:-}${WAYLAND_DISPLAY:-}" \\
        || ! test -x /usr/local/bin/limen-quick-settings; then
        capture_error "Steam is already open. Choose Quit Steam, then open Record With Steam again."
    fi
    test -x /usr/local/bin/limen-steam-observer || \\
        capture_error "Steam couldn’t restart. Update Limen, then try again."
    if /usr/local/bin/limen-quick-settings --confirm 'Restart Steam for Recording?' \\
        'Save and close your game first. Steam needs to restart to turn on recording.'; then
        /usr/local/bin/limen-steam-observer --shutdown-session limen >> "$records/launcher.log" 2>&1 || \\
            capture_error "Steam is still closing. Finish any Steam confirmation or cloud sync, then try again."
        if steam_running; then
            capture_error "Steam opened again. Choose Quit Steam, then try recording again."
        fi
    else
        exit 0
    fi
fi
export LIMEN_MSC_CAPTURE_SESSION=@SESSION@
export PRESSURE_VESSEL_FILESYSTEMS_RO="${PRESSURE_VESSEL_FILESYSTEMS_RO:+$PRESSURE_VESSEL_FILESYSTEMS_RO:}@SETTINGS@"
export PRESSURE_VESSEL_FILESYSTEMS_RW="${PRESSURE_VESSEL_FILESYSTEMS_RW:+$PRESSURE_VESSEL_FILESYSTEMS_RW:}$records"
export PROTON_LOG=1 PROTON_LOG_DIR="$records/proton"
export LIMEN_SHADER_PRECOMPILE=off
export LIMEN_STEAM_DIALOG_OWNER=recording
# A failed exec exits a noninteractive shell. Keep the dialog in the parent so
# a broken executable or a log redirection failure cannot disappear silently.
if (exec /usr/local/bin/limen-steam >> "$records/launcher.log" 2>&1); then
    exit 0
else
    launch_status=$?
    printf 'LIMEN_RECORDING_STEAM_FAILED:status=%s\\n' "$launch_status" >&2
    capture_error "Steam couldn’t start. Try again."
fi
"""
    launcher = launcher.replace("@SETTINGS@", GUEST_SETTINGS).replace("@LOGS@", GUEST_LOGS).replace("@SESSION@", session)
    (output / "start-steam-capture.sh").write_text(launcher)
    (output / "start-steam-capture.sh").chmod(0o755)
    (output / "Record With Steam.desktop").write_text(
        "[Desktop Entry]\nType=Application\nName=Record With Steam\n"
        "Exec=/usr/local/bin/limen-steam-record\nIcon=steam\nTerminal=false\n")
    (output / "Record With Steam.desktop").chmod(0o755)
    # Explicit per-session intent; ordinary desktops have no such marker.
    (output / "defer-steam-autostart").write_text("capture-launcher-v1\n")
    receipt = dict(schema_version=1, status="prepared-no-game-or-vm",
                   source=str(source), output=str(output), session=session,
                   app_ids=app_ids, required_runtime_hook="configure_msc_capture after Proton init_session",
                   artifacts={name: digest(output / name)
                              for name in (*payloads, "game-capture.json", "start-steam-capture.sh", "defer-steam-autostart", "Record With Steam.desktop")},
                   runtime_installed=False, actual_game_capture_verified=False)
    (output / "preparation.json").write_text(json.dumps(receipt, indent=2) + "\n")
    return receipt


def validate(route_path, proton_log, capture_root):
    """Check actual loader/path records and output presence, not GPU correctness."""
    route_path, proton_log, capture_root = map(Path, (route_path, proton_log, capture_root))
    regular(route_path)
    regular(proton_log)
    route = json.loads(route_path.read_text())
    if route.get("schema_version") != 1 or route.get("status") != "configured-before-game-exec":
        raise ValueError("not a game-boundary capture receipt")
    env = route["selected_environment"]
    wanted_layer = GUEST_SETTINGS + "/libVkLayer_steam_fossilize.so"
    wanted_prefix = env["STEAM_FOSSILIZE_DUMP_PATH"]
    text = proton_log.read_text(errors="replace")
    layers = re.findall(r'Insert(?:ed)? (?:instance|device) layer "([^"]*fossilize[^"]*)" \(([^)]+)\)', text)
    if not layers or set(layers) != {("VK_LAYER_VALVE_steam_fossilize_1", wanted_layer)}:
        raise ValueError("actual loader evidence does not prove exactly the private Fossilize layer")
    chains = re.findall(
        r'vkCreateDevice layer callstack setup to:(.*?)'
        r'\[Vulkan Loader\] DRIVER:\s+<Device>', text, re.S)
    if not chains or any(
            re.findall(r'^\[Vulkan Loader\] LAYER:\s+(VK_LAYER_\S*fossilize\S*)\s*$',
                       chain, re.M) != ["VK_LAYER_VALVE_steam_fossilize_1"]
            for chain in chains):
        raise ValueError("actual device call chains do not contain exactly one Fossilize layer")
    targets = re.findall(r'Fossilize INFO: Overriding serialization path: "([^"]+)"', text)
    if not targets or set(targets) != {wanted_prefix}:
        raise ValueError("actual Fossilize path is missing or escaped the private game route")
    if capture_root.is_symlink() or not capture_root.is_dir():
        raise ValueError("capture root is missing or redirected")
    regular(capture_root / "route.json")
    if (capture_root / "route.json").read_bytes() != route_path.read_bytes():
        raise ValueError("capture root does not match the selected launch receipt")
    rows = []
    for path in sorted((capture_root / "fossilize").glob("*.foz")):
        info = regular(path)
        rows.append(dict(name=path.name, bytes=info.st_size, sha256=digest(path)))
    if not any(row["bytes"] > 0 for row in rows):
        raise ValueError("private Fossilize capture has no nonempty output")
    return dict(schema_version=1, status="PASS-routing-and-nonempty-output",
                route_sha256=digest(route_path), proton_log_sha256=digest(proton_log),
                app_id=route["app_id"], session=route["session"], files=rows,
                actual_single_private_fossilize_layer=True, actual_private_output_path=True,
                pipeline_database_parse_verified=False, strict_coverage_verified=False,
                gpu_pixels_verified=False)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    prep = sub.add_parser("prepare")
    prep.add_argument("--source", type=Path, required=True)
    prep.add_argument("--output", type=Path, required=True)
    prep.add_argument("--session", required=True)
    selection = prep.add_mutually_exclusive_group(required=True)
    selection.add_argument("--app-id", action="append", dest="app_ids")
    selection.add_argument("--multigame", action="store_true",
                           help="capture all eleven games in the current test set")
    check = sub.add_parser("validate")
    check.add_argument("--route", type=Path, required=True)
    check.add_argument("--proton-log", type=Path, required=True)
    check.add_argument("--capture-root", type=Path, required=True)
    args = parser.parse_args()
    if args.action == "prepare":
        value = prepare(args.source, args.output, args.session,
                        list(MULTIGAME_APP_IDS) if args.multigame else args.app_ids)
    else:
        value = validate(args.route, args.proton_log, args.capture_root)
    print(json.dumps(value, indent=2))


if __name__ == "__main__":
    main()
