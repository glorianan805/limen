"""Reject a freshly built host shell that accidentally packages old guest UX.

This is a read-only developer build gate, not a user-disk migration. The app
always copies its immutable seed before booting; no personal disk is read here.
"""
from __future__ import annotations

import argparse
import hashlib
from pathlib import Path
import subprocess
import sys


ASSETS = {
    "sshd_config": "/etc/limen/sshd_config",
    "console-login": "/usr/local/lib/limen/console-login",
    "limen-developer-access": "/usr/local/sbin/limen-developer-access",
    "limen-runtime-init": "/sbin/limen-runtime-init",
    "limen-desktop-session": "/usr/local/bin/limen-desktop-session",
    "limen-desktop-setup": "/usr/local/bin/limen-desktop-setup",
    "limen-steam-icons": "/usr/local/bin/limen-steam-icons",
    "limen-status": "/usr/local/bin/limen-status",
    "limen-quick-settings": "/usr/local/bin/limen-quick-settings",
    "limen-apps": "/usr/local/bin/limen-apps",
    "limen-settings.desktop": "/usr/share/applications/limen-settings.desktop",
    "limen-display-dimmer": "/usr/local/bin/limen-display-dimmer",
    "labwc-autostart": "/etc/xdg/labwc/autostart",
    "labwc-rc.xml": "/etc/xdg/labwc/rc.xml",
    "labwc-menu.xml": "/etc/xdg/labwc/menu.xml",
    "labwc-waybar-top.json": "/etc/xdg/waybar/limen-top.json",
    "limen-dock": "/usr/local/bin/limen-dock",
    "limen-dock.config": "/opt/limen/sfwbar/limen/limen-dock.config",
    "limen-dock-app": "/usr/local/bin/limen-dock-app",
    "labwc-waybar.css": "/etc/xdg/waybar/limen.css",
    "pcmanfm-qt-settings.conf": "/etc/xdg/pcmanfm-qt/limen/settings.conf",
    "limen-display-follow": "/usr/local/bin/limen-display-follow",
    "limen-wayland-display-follow": "/usr/local/bin/limen-wayland-display-follow",
    "limen-terminal": "/usr/local/bin/limen-terminal",
    "limen-wallpaper.png": "/usr/share/backgrounds/limen/limen-wallpaper.png",
    "limen-steam": "/usr/local/bin/limen-steam",
    "limen-steam-policy": "/usr/local/bin/limen-steam-policy",
    "limen-title-routes": "/usr/local/bin/limen-title-routes",
    "limen-open-exe": "/usr/local/bin/limen-open-exe",
    "limen-run-logged": "/usr/local/bin/limen-run-logged",
    "limen-deps": "/usr/local/bin/limen-deps",
    "limen-deps-wine": "/usr/local/bin/limen-deps-wine",
    "limen-pe-apis": "/usr/local/bin/limen-pe-apis",
    "proton-run": "/usr/local/bin/proton-run",
    "limen-proton-steam": "/usr/local/bin/limen-proton-steam",
    "limen-game-diagnostics": "/usr/local/bin/limen-game-diagnostics",
    "limen-launcher-lifecycle": "/usr/local/bin/limen-launcher-lifecycle",
    "tint2rc": "/etc/xdg/tint2/limen.tint2rc",
    "asound.conf": "/etc/asound.conf",
    "pipewire-limen.conf": "/etc/pipewire/pipewire.conf.d/90-limen.conf",
    "wireplumber-limen.conf": "/etc/wireplumber/wireplumber.conf.d/90-limen.conf",
    "limits-limen-audio.conf": "/etc/security/limits.d/90-limen-audio.conf",
    "audio-session": "/usr/local/lib/limen/audio-session",
    "limen-audio-session": "/usr/local/bin/limen-audio-session",
    "limen-volume": "/usr/local/bin/limen-volume",
    "openbox-menu.xml": "/etc/xdg/openbox/limen-menu.xml",
    "openbox-themerc": "/usr/share/themes/Limen/openbox-3/themerc",
    "picom.conf": "/etc/skel/.config/picom/picom.conf",
    "pcmanfm-desktop.conf": "/etc/skel/.config/pcmanfm/limen/desktop-items-0.conf",
    **{f"limen-{app}.desktop": f"/usr/share/applications/limen-{app}.desktop"
       for app in ("steam", "browser", "files", "downloads", "terminal", "exe")},
}

# These are runtime dependencies rather than source-controlled desktop files,
# so a byte-for-byte source comparison cannot catch a seed that was assembled
# from an older container image.  Keep this list focused on product-critical
# desktop/Steam closure that has previously caused a packaged app to look
# healthy while failing only after the native Steam updater completed.
REQUIRED_PATHS = (
    "/usr/local/bin/launcher-process-watch.exe",
    "/opt/limen/steam-compat/limen-launcher-lifecycle",
    "/opt/limen/steam-compat/launcher-process-watch.exe",
    "/opt/limen/steam-compat-diagnostics/limen-launcher-lifecycle",
    "/opt/limen/steam-compat-diagnostics/launcher-process-watch.exe",
    "/usr/local/share/limen/steam-runtime-packages.json",
    "/opt/limen/steam-compat/steam-runtime-packages.json",
    "/opt/limen/steam-compat-diagnostics/steam-runtime-packages.json",
    "/usr/sbin/sshd",
    "/usr/lib/openssh/sshd-session",
    "/usr/lib/openssh/sshd-auth",
    "/usr/bin/ssh-keygen",
    "/usr/sbin/agetty",
    "/etc/pam.d/sshd",
    "/usr/lib/aarch64-linux-gnu/libwrap.so.0",
    "/usr/lib/aarch64-linux-gnu/libwtmpdb.so.0",
    "/usr/bin/cabextract",
    "/usr/bin/unzip",
    "/opt/limen/dependencies/winetricks",
    "/opt/limen/dependencies/dependency-table.json",
    "/opt/limen/dependencies/native/cabextract",
    "/opt/limen/dependencies/native/libmspack.so.0",
    "/opt/limen/steam-compat/limen-deps",
    "/opt/limen/steam-compat/limen-deps-wineserver",
    "/usr/local/bin/limen-fossilize-replay-exact",
    "/opt/limen/steam-compat/limen-fossilize-replay-exact",
    "/opt/limen/steam-compat/prewarm/build.lock",
    "/opt/limen/steam-compat/prewarm/layers/liblimen_msc_device_capture.so",
    "/opt/limen/steam-compat/prewarm/layers/libVkLayer_fossilize.so",
    "/opt/limen/steam-compat/prewarm/layers/VkLayer_LIMEN_msc_device_capture.json",
    "/opt/limen/steam-compat/prewarm/layers/VkLayer_LIMEN_device_fossilize.json",
    "/home/limen",
    "/usr/bin/amixer",
    "/usr/bin/aplay",
    "/usr/bin/pipewire",
    "/usr/bin/pw-cli",
    "/usr/bin/pipewire-pulse",
    "/usr/bin/wireplumber",
    "/usr/bin/wpctl",
    "/usr/bin/pw-play",
    "/usr/bin/pactl",
    "/usr/lib/aarch64-linux-gnu/alsa-lib/libasound_module_pcm_pipewire.so",
    "/usr/lib/aarch64-linux-gnu/spa-0.2/alsa/libspa-alsa.so",
    "/usr/lib/aarch64-linux-gnu/pipewire-0.3/libpipewire-module-protocol-pulse.so",
    "/usr/share/alsa/alsa.conf.d/99-pipewire-default.conf",
    "/usr/share/pipewire/pipewire.conf",
    "/usr/share/wireplumber/wireplumber.conf",
    "/usr/bin/lsof",
    "/usr/bin/lspci",
    "/usr/bin/plank",
    "/usr/bin/pcmanfm-qt",
    "/usr/lib/aarch64-linux-gnu/libavcodec.so.61",
    "/usr/lib/gvfs/gvfsd-metadata",
    "/usr/lib/aarch64-linux-gnu/qt6/plugins/platforms/libqwayland-egl.so",
    "/usr/lib/aarch64-linux-gnu/libplank.so.1.0.0",
    "/usr/share/doc/libplank1/limen-build/source.sha256",
    "/usr/share/icons/Papirus/24x24/apps/preferences-system.svg",
    "/usr/share/icons/Papirus/48x48/apps/steam.svg",
    "/usr/share/themes/Limen-Retina/openbox-3/themerc",
    "/usr/share/themes/Limen-Retina/openbox-3/close.xbm",
    "/usr/share/themes/Limen-Retina/openbox-3/max.xbm",
    "/usr/share/themes/Limen-Retina/openbox-3/iconify.xbm",
    "/usr/share/themes/Limen/openbox-3/close.xbm",
    "/usr/share/themes/Limen/openbox-3/max.xbm",
    "/usr/share/themes/Limen/openbox-3/iconify.xbm",
    "/usr/lib/python3/dist-packages/gi/__init__.py",
    "/usr/lib/aarch64-linux-gnu/girepository-1.0/Gtk-3.0.typelib",
    "/usr/lib/aarch64-linux-gnu/girepository-1.0/GtkLayerShell-0.1.typelib",
    "/usr/lib/aarch64-linux-gnu/libgtk-x11-2.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libibus-1.0.so.5",
    "/usr/lib/aarch64-linux-gnu/libnm.so.0",
    "/usr/lib/aarch64-linux-gnu/libnss3.so",
    "/usr/lib/aarch64-linux-gnu/libopenal.so.1",
    "/usr/lib/aarch64-linux-gnu/libpipewire-0.3.so.0",
    "/usr/lib/aarch64-linux-gnu/libSDL2-2.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libva.so.2",
)


def verify(image: Path, source: Path, debugfs: Path) -> list[str]:
    if not image.is_file() or not debugfs.is_file():
        raise ValueError("the immutable guest seed and debugfs must exist")
    mismatches = []
    package = subprocess.run(
        [str(debugfs), "-R", "cat /usr/share/limen-openssh-package.lock", str(image)],
        capture_output=True, check=False, timeout=15,
    )
    if package.returncode or package.stdout != b"openssh-server=1:10.0p1-7+deb13u2\n":
        mismatches.append("openssh-server=1:10.0p1-7+deb13u2")
    status = subprocess.run(
        [str(debugfs), "-R", "cat /var/lib/dpkg/status", str(image)],
        capture_output=True, check=False, timeout=15,
    )
    installed = any(
        paragraph.startswith(b"Package: openssh-server\n")
        and b"\nStatus: install ok installed\n" in paragraph
        and b"\nVersion: 1:10.0p1-7+deb13u2\n" in paragraph + b"\n"
        for paragraph in status.stdout.split(b"\n\n")
    )
    if status.returncode or not installed:
        mismatches.append("dpkg openssh-server installed version 1:10.0p1-7+deb13u2")
    for filename, guest_path in ASSETS.items():
        expected = (source / filename).read_bytes()
        result = subprocess.run(
            [str(debugfs), "-R", f"cat {guest_path}", str(image)],
            capture_output=True, check=False, timeout=15,
        )
        # debugfs can return success after reporting a missing guest file.
        # Comparing bytes also rejects that case, rather than trusting status.
        if result.returncode or hashlib.sha256(result.stdout).digest() != hashlib.sha256(expected).digest():
            mismatches.append(guest_path)
    for guest_path in REQUIRED_PATHS:
        result = subprocess.run(
            [str(debugfs), "-R", f"stat {guest_path}", str(image)],
            capture_output=True, check=False, timeout=15,
        )
        # debugfs often exits zero even when lookup failed, so require the
        # canonical stat payload rather than trusting only the process status.
        if result.returncode or b"Inode:" not in result.stdout:
            mismatches.append(guest_path)
    return mismatches


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", type=Path)
    parser.add_argument("--source", type=Path, default=Path(__file__).resolve().parents[1] / "guest/runtime")
    parser.add_argument("--debugfs", type=Path, default=Path(
        "/usr/sbin/debugfs" if sys.platform == "linux" else "/opt/homebrew/opt/e2fsprogs/sbin/debugfs"))
    args = parser.parse_args()
    try:
        mismatches = verify(args.image, args.source, args.debugfs)
    except (OSError, ValueError, subprocess.TimeoutExpired) as exc:
        raise SystemExit(f"Cannot verify desktop seed: {exc}") from exc
    if mismatches:
        raise SystemExit("Guest desktop seed is stale or incomplete. Rebuild it before packaging:\n  " + "\n  ".join(mismatches))
    print(
        "Verified current guest desktop assets and runtime closure: "
        f"{len(ASSETS)} files + {len(REQUIRED_PATHS)} required paths in {args.image}"
    )


if __name__ == "__main__":
    main()
