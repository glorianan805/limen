"""Prepare isolated live app checks; execute native UI actions only with --quiet.

Game launch and visual review remain explicit human checks. This does not infer
correct guest frames from AX success or change Steam's compatibility settings.
"""
import argparse
import json
from pathlib import Path
import plistlib
import shutil
import subprocess
import time

ROOT = Path(__file__).resolve().parents[1]


def quiet_power_allowed(power, source):
    return "AC Power" in source and any(
        line.split() in (["powermode", "0"], ["powermode", "2"])
        for line in power.splitlines())


def checked_plan(bundle, data_root):
    bundle = bundle.resolve(strict=True)
    data_root = data_root.resolve(strict=True)
    if not bundle.is_relative_to(ROOT / "build/bundles"):
        raise ValueError("requires an owned build/bundles app")
    if data_root.parent != ROOT / "build/results":
        raise ValueError("requires a direct owned build/results test root")
    if not data_root.name.startswith("app-controller-"):
        raise ValueError("requires an app-controller-* test root")
    info = plistlib.loads((bundle / "Contents/Info.plist").read_bytes())
    if info.get("LimenTestApplicationSupportRoot") != str(data_root):
        raise ValueError("signed isolated data root must match; no user-root fallback")
    return dict(
        bundle=str(bundle), data_root=str(data_root),
        steps=[
            "prepare runtime in the signed test root and boot Home",
            "open and close Settings twice; verify one window and saved global options",
            "open View > Library; review Steam status and installed titles",
            "stop the desktop; launch an installed title with its selected stack",
            "review the actual game frame, input and loader proof (quiet); Steam login is user",
            "quit normally, offline fsck, reopen; verify the same disk, saves and settings",
        ],
        automatic_qualification=False,
    )


def quiet_ui(plan, output):
    # Refuse alongside any VMM. Never stop an existing app or worker.
    for name in ("limen-vmm", "Limen"):
        if subprocess.run(["pgrep", "-x", name], capture_output=True).returncode == 0:
            raise ValueError(f"{name} already exists; leave it alone")
    power = subprocess.check_output(["pmset", "-g"], text=True)
    source = subprocess.check_output(["pmset", "-g", "batt"], text=True)
    gpu = subprocess.check_output(["ioreg", "-l"], text=True)
    import re
    utilization = [int(value) for value in re.findall(r'"Device Utilization %"\s*=\s*(\d+)', gpu)]
    if (not quiet_power_allowed(power, source)
            or not utilization or max(utilization) >= 10
            or shutil.disk_usage("/System/Volumes/Data").free < 100 * 1024**3):
        raise ValueError("quiet checks require AC, powermode 0 or 2, idle GPU and 100 GiB free")
    output.mkdir(parents=True, exist_ok=False)
    (output / "preflight.json").write_text(json.dumps(dict(power=power, source=source, gpu=utilization), indent=2))
    executable = Path(plan["bundle"]) / "Contents/MacOS/Limen"
    subprocess.run([str(executable), "--prepare-runtime-in-test-root", plan["data_root"]], check=True)
    with (output / "app-dyld.log").open("w") as log:
        import os
        process = subprocess.Popen([str(executable)], stdout=log, stderr=log,
                                   env=dict(os.environ, DYLD_PRINT_LIBRARIES="1"))
        (output / "owned-app-pid.txt").write_text(str(process.pid))
        # The app owns boot and graceful termination; don't manufacture a pass
        # by killing it or reading the disk while a child is still alive.
        from profiling_input import backend
        controls = None
        for _ in range(60):
            if process.poll() is not None:
                raise RuntimeError("isolated app exited before Home became available")
            try:
                controls = backend(process.pid, output)
                break
            except (RuntimeError, subprocess.CalledProcessError):
                time.sleep(1)
        if controls is None:
            raise RuntimeError("Home unavailable; owned app PID recorded for graceful shutdown")
        controls._require_frontmost()
        controls.capture("home")
        for action in ['keystroke "," using command down', 'keystroke "w" using command down',
                       'keystroke "," using command down', 'keystroke "w" using command down',
                       'keystroke "l" using command down']:
            controls._require_frontmost()
            controls._applescript(f'''tell application "System Events"
tell first process whose unix id is {process.pid}
{action}
end tell
end tell''')
            time.sleep(0.5)
        (output / "remaining-checks.json").write_text(json.dumps(plan["steps"][2:], indent=2))
        print("UI actions sent to the isolated app. Review Library, then finish the recorded game/reopen checks and quit normally. This is not a qualification pass.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bundle", type=Path, required=True)
    parser.add_argument("--data-root", type=Path, required=True)
    parser.add_argument("--quiet", action="store_true")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    plan = checked_plan(args.bundle, args.data_root)
    print(json.dumps(plan, indent=2))
    if args.quiet:
        if not args.output:
            parser.error("--quiet requires a fresh evidence --output")
        quiet_ui(plan, args.output)


if __name__ == "__main__":
    main()
