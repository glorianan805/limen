//! Resumable in-place runtime updates (storage update policy).
//!
//! Only runtime-owned paths are copied from the verified seed. Home directories,
//! /var (including Steam and Proton state), accounts, machine identity and host
//! preferences are outside this policy. A durable host intent and replacement
//! payload survive interruption; the disk is never bootable mid-update.

#[cfg(test)]
#[path = "runtime_migration_large_tests.rs"]
mod large_tests;

use crate::{
    disk_store::{DiskStore, PreparedDisk},
    setup_control::{SetupControl, SetupProgress},
};
use anyhow::{Context, Result, bail};
use limen_disk_lease::{
    DiskAccess, DiskRecoverySession, DiskReuseState, DiskSession, disk_reuse_state,
};
use limen_host_tools::{
    debugfs::{self, InodeKind, quote},
    env::parser_command,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

const ROOTS: &[&str] = &[
    "/opt/limen",
    "/usr/local/bin",
    "/usr/local/sbin",
    "/usr/local/lib/limen",
    "/usr/local/share/limen",
    "/usr/sbin/limen-runtime-init",
    // Developer SSH's package closure, without replacing account files or
    // per-disk host keys. The boot helper adds the sshd account if needed.
    "/usr/sbin/sshd",
    "/usr/lib/openssh",
    "/usr/bin/ssh-keygen",
    "/etc/pam.d/sshd",
    "/usr/share/limen-openssh-package.lock",
    "/usr/lib/aarch64-linux-gnu/libwrap.so.0",
    "/usr/lib/aarch64-linux-gnu/libwrap.so.0.7.6",
    "/usr/lib/aarch64-linux-gnu/libwtmpdb.so.0",
    "/usr/lib/aarch64-linux-gnu/libwtmpdb.so.0.73.0",
    // `/usr/lib/openssh` above carries ssh-sk-helper, whose FIDO libraries
    // are new since older disks were sealed; without them refresh installs a
    // helper that cannot load. Limen authenticates with its own ed25519 key,
    // so only hardware-key authentication depends on these.
    "/usr/lib/aarch64-linux-gnu/libfido2.so.1",
    "/usr/lib/aarch64-linux-gnu/libfido2.so.1.15.0",
    "/usr/lib/aarch64-linux-gnu/libcbor.so.0.10",
    "/usr/lib/aarch64-linux-gnu/libcbor.so.0.10.2",
    "/usr/share/fex-emu",
    "/usr/lib/aarch64-linux-gnu/fex-emu",
    "/usr/share/wine",
    "/usr/bin/FEX",
    "/usr/bin/FEXBash",
    "/usr/bin/FEXGetConfig",
    "/usr/bin/FEXOfflineCompiler",
    "/usr/bin/FEXServer",
    "/usr/bin/FEXServerManager",
    "/usr/bin/FEXpidof",
    "/usr/lib/aarch64-linux-gnu/libvulkan_virtio.so",
    "/usr/lib/aarch64-linux-gnu/libplank.so.1.0.0",
    "/usr/share/doc/libplank1/limen-build",
    "/usr/share/vulkan/icd.d/virtio_icd.json",
    "/etc/limen",
    "/etc/xdg/labwc",
    "/etc/xdg/waybar",
    "/etc/xdg/pcmanfm-qt/limen",
    "/etc/xdg/tint2/limen.tint2rc",
    "/etc/xdg/openbox/limen-menu.xml",
    // Open With > diagnostics for .exe files; Debian's other entries stay.
    "/usr/share/applications/limen-exe-diagnostics.desktop",
    "/etc/asound.conf",
    // The desktop audio server must reach existing machines on seed refresh,
    // too. Debian's package database is user-owned; copy only this audio
    // payload, never all of /usr or the host's package-management state.
    "/etc/pipewire",
    "/etc/wireplumber",
    "/etc/security/limits.d/90-limen-audio.conf",
    "/etc/alsa/conf.d/50-pipewire.conf",
    "/etc/alsa/conf.d/99-pipewire-default.conf",
    "/usr/share/alsa/alsa.conf.d/50-pipewire.conf",
    "/usr/share/alsa/alsa.conf.d/99-pipewire-default.conf",
    "/usr/share/pipewire",
    "/usr/share/wireplumber",
    "/usr/lib/aarch64-linux-gnu/pipewire-0.3",
    "/usr/lib/aarch64-linux-gnu/spa-0.2",
    "/usr/lib/aarch64-linux-gnu/wireplumber-0.5",
    "/usr/lib/aarch64-linux-gnu/libwireplumber-0.5.so.0",
    "/usr/lib/aarch64-linux-gnu/libwireplumber-0.5.so.0.508.0",
    "/usr/lib/aarch64-linux-gnu/alsa-lib/libasound_module_pcm_pipewire.so",
    "/usr/lib/aarch64-linux-gnu/alsa-lib/libasound_module_ctl_pipewire.so",
    "/usr/bin/pipewire",
    "/usr/bin/pipewire-pulse",
    "/usr/bin/wireplumber",
    "/usr/bin/wpctl",
    "/usr/bin/pw-cli",
    "/usr/bin/pw-dump",
    "/usr/bin/pw-cat",
    "/usr/bin/pw-play",
    "/usr/bin/pw-top",
    "/usr/bin/pactl",
    "/usr/bin/pacat",
    "/usr/bin/parec",
    "/usr/bin/paplay",
    "/usr/lib/aarch64-linux-gnu/libconfig++.so.11",
    "/usr/lib/aarch64-linux-gnu/libconfig++.so.11.1.0",
    "/usr/lib/aarch64-linux-gnu/libffado.so.2",
    "/usr/lib/aarch64-linux-gnu/libffado.so.2.4.9",
    "/usr/lib/aarch64-linux-gnu/libiec61883.so.0",
    "/usr/lib/aarch64-linux-gnu/libiec61883.so.0.1.1",
    "/usr/lib/aarch64-linux-gnu/libopenfec.so.1",
    "/usr/lib/aarch64-linux-gnu/libopenfec.so.1.4.2",
    "/usr/lib/aarch64-linux-gnu/libraw1394.so.11",
    "/usr/lib/aarch64-linux-gnu/libraw1394.so.11.1.0",
    "/usr/lib/aarch64-linux-gnu/libroc.so.0.4",
    "/usr/lib/aarch64-linux-gnu/libspeexdsp.so.1",
    "/usr/lib/aarch64-linux-gnu/libspeexdsp.so.1.5.2",
    "/usr/lib/aarch64-linux-gnu/libuv.so.1",
    "/usr/lib/aarch64-linux-gnu/libuv.so.1.0.0",
    "/usr/lib/aarch64-linux-gnu/libxml++-2.6.so.2",
    "/usr/lib/aarch64-linux-gnu/libxml++-2.6.so.2.0.7",
    "/usr/lib/aarch64-linux-gnu/pulseaudio/libpulsedsp.so",
    // Matching LGPL ABI-58 media source/configuration accompanies Proton.
    "/usr/share/doc/limen-proton-media",
    "/usr/share/doc/limen-proton-media-plugins",
    "/usr/share/doc/limen-proton-media-wine",
    "/usr/share/doc/limen-system-media-asf",
    // Refresh codec plugin paths and their ELF dependencies.
    // Includes libgst, scanner and newly introduced ELF dependencies; baseline
    // system libraries and Debian package state remain outside this policy.
    "/etc/alternatives/libblas.so.3-aarch64-linux-gnu",
    "/etc/alternatives/liblapack.so.3-aarch64-linux-gnu",
    "/usr/lib/aarch64-linux-gnu/blas/libblas.so.3",
    "/usr/lib/aarch64-linux-gnu/blas/libblas.so.3.12.1",
    "/usr/lib/aarch64-linux-gnu/gstreamer-1.0",
    "/usr/lib/aarch64-linux-gnu/gstreamer1.0",
    "/usr/lib/aarch64-linux-gnu/liba52-0.7.4.so",
    "/usr/lib/aarch64-linux-gnu/libcdio.so.19",
    "/usr/lib/aarch64-linux-gnu/libcdio.so.19.0.0",
    "/usr/lib/aarch64-linux-gnu/libsidplay.so.1",
    "/usr/lib/aarch64-linux-gnu/libsidplay.so.1.0.3",
    "/usr/lib/aarch64-linux-gnu/libmpeg2.so.0",
    "/usr/lib/aarch64-linux-gnu/libmpeg2.so.0.1.0",
    "/usr/lib/aarch64-linux-gnu/libmpeg2convert.so.0",
    "/usr/lib/aarch64-linux-gnu/libmpeg2convert.so.0.0.0",
    "/usr/lib/aarch64-linux-gnu/libdav1d.so.7",
    "/usr/lib/aarch64-linux-gnu/libdav1d.so.7.0.0",
    "/usr/lib/aarch64-linux-gnu/libevent-2.1.so.7",
    "/usr/lib/aarch64-linux-gnu/libevent-2.1.so.7.0.2",
    "/usr/lib/aarch64-linux-gnu/libx264.so.164",
    "/usr/lib/aarch64-linux-gnu/lapack/liblapack.so.3",
    "/usr/lib/aarch64-linux-gnu/lapack/liblapack.so.3.12.1",
    "/usr/lib/aarch64-linux-gnu/libIex-3_1.so.30",
    "/usr/lib/aarch64-linux-gnu/libIex-3_1.so.30.13.1",
    "/usr/lib/aarch64-linux-gnu/libIlmThread-3_1.so.30",
    "/usr/lib/aarch64-linux-gnu/libIlmThread-3_1.so.30.13.1",
    "/usr/lib/aarch64-linux-gnu/libImath-3_1.so.29",
    "/usr/lib/aarch64-linux-gnu/libImath-3_1.so.29.11.0",
    "/usr/lib/aarch64-linux-gnu/libOpenEXR-3_1.so.30",
    "/usr/lib/aarch64-linux-gnu/libOpenEXR-3_1.so.30.13.1",
    "/usr/lib/aarch64-linux-gnu/libOpenNI2.so.0",
    "/usr/lib/aarch64-linux-gnu/libSoundTouch.so.1",
    "/usr/lib/aarch64-linux-gnu/libSoundTouch.so.1.0.0",
    "/usr/lib/aarch64-linux-gnu/libWildMidi.so.2",
    "/usr/lib/aarch64-linux-gnu/libWildMidi.so.2.1.0",
    "/usr/lib/aarch64-linux-gnu/libXNNPACK.so.0.20241108",
    "/usr/lib/aarch64-linux-gnu/libZXing.so.2.3.0",
    "/usr/lib/aarch64-linux-gnu/libZXing.so.3",
    "/usr/lib/aarch64-linux-gnu/libaa.so.1",
    "/usr/lib/aarch64-linux-gnu/libaa.so.1.0.4",
    "/usr/lib/aarch64-linux-gnu/libass.so.9",
    "/usr/lib/aarch64-linux-gnu/libass.so.9.3.1",
    "/usr/lib/aarch64-linux-gnu/libavc1394.so.0",
    "/usr/lib/aarch64-linux-gnu/libavc1394.so.0.3.0",
    "/usr/lib/aarch64-linux-gnu/libavcodec.so.61",
    "/usr/lib/aarch64-linux-gnu/libavcodec.so.61.19.101",
    "/usr/lib/aarch64-linux-gnu/libavfilter.so.10",
    "/usr/lib/aarch64-linux-gnu/libavfilter.so.10.5.100",
    "/usr/lib/aarch64-linux-gnu/libavformat.so.61",
    "/usr/lib/aarch64-linux-gnu/libavformat.so.61.7.103",
    "/usr/lib/aarch64-linux-gnu/libavtp.so.0",
    "/usr/lib/aarch64-linux-gnu/libavtp.so.0.2.0",
    "/usr/lib/aarch64-linux-gnu/libavutil.so.59",
    "/usr/lib/aarch64-linux-gnu/libavutil.so.59.39.100",
    "/usr/lib/aarch64-linux-gnu/libblas.so.3",
    "/usr/lib/aarch64-linux-gnu/libbs2b.so.0",
    "/usr/lib/aarch64-linux-gnu/libbs2b.so.0.0.0",
    "/usr/lib/aarch64-linux-gnu/libcaca.so.0",
    "/usr/lib/aarch64-linux-gnu/libcaca.so.0.99.20",
    "/usr/lib/aarch64-linux-gnu/libcdda_interface.so.0",
    "/usr/lib/aarch64-linux-gnu/libcdda_interface.so.0.10.2",
    "/usr/lib/aarch64-linux-gnu/libcdda_paranoia.so.0",
    "/usr/lib/aarch64-linux-gnu/libcdda_paranoia.so.0.10.2",
    "/usr/lib/aarch64-linux-gnu/libchromaprint.so.1",
    "/usr/lib/aarch64-linux-gnu/libchromaprint.so.1.5.1",
    "/usr/lib/aarch64-linux-gnu/libcjson.so.1",
    "/usr/lib/aarch64-linux-gnu/libcjson.so.1.7.18",
    "/usr/lib/aarch64-linux-gnu/libcpuinfo.so.0",
    "/usr/lib/aarch64-linux-gnu/libdc1394.so.25",
    "/usr/lib/aarch64-linux-gnu/libdc1394.so.25.0.0",
    "/usr/lib/aarch64-linux-gnu/libdca.so.0",
    "/usr/lib/aarch64-linux-gnu/libdca.so.0.0.0",
    "/usr/lib/aarch64-linux-gnu/libdv.so.4",
    "/usr/lib/aarch64-linux-gnu/libdv.so.4.0.3",
    "/usr/lib/aarch64-linux-gnu/libdvdnav.so.4",
    "/usr/lib/aarch64-linux-gnu/libdvdnav.so.4.3.0",
    "/usr/lib/aarch64-linux-gnu/libdvdread.so.8",
    "/usr/lib/aarch64-linux-gnu/libdvdread.so.8.0.0",
    "/usr/lib/aarch64-linux-gnu/libfaad.so.2",
    "/usr/lib/aarch64-linux-gnu/libfaad.so.2.11.2",
    "/usr/lib/aarch64-linux-gnu/libfftw3.so.3",
    "/usr/lib/aarch64-linux-gnu/libfftw3.so.3.6.10",
    "/usr/lib/aarch64-linux-gnu/libflite.so.1",
    "/usr/lib/aarch64-linux-gnu/libflite.so.2.2",
    "/usr/lib/aarch64-linux-gnu/libflite_cmu_us_awb.so.1",
    "/usr/lib/aarch64-linux-gnu/libflite_cmu_us_awb.so.2.2",
    "/usr/lib/aarch64-linux-gnu/libflite_cmu_us_kal.so.1",
    "/usr/lib/aarch64-linux-gnu/libflite_cmu_us_kal.so.2.2",
    "/usr/lib/aarch64-linux-gnu/libflite_cmu_us_kal16.so.1",
    "/usr/lib/aarch64-linux-gnu/libflite_cmu_us_kal16.so.2.2",
    "/usr/lib/aarch64-linux-gnu/libflite_cmu_us_rms.so.1",
    "/usr/lib/aarch64-linux-gnu/libflite_cmu_us_rms.so.2.2",
    "/usr/lib/aarch64-linux-gnu/libflite_cmu_us_slt.so.1",
    "/usr/lib/aarch64-linux-gnu/libflite_cmu_us_slt.so.2.2",
    "/usr/lib/aarch64-linux-gnu/libflite_cmulex.so.1",
    "/usr/lib/aarch64-linux-gnu/libflite_cmulex.so.2.2",
    "/usr/lib/aarch64-linux-gnu/libflite_usenglish.so.1",
    "/usr/lib/aarch64-linux-gnu/libflite_usenglish.so.2.2",
    "/usr/lib/aarch64-linux-gnu/libfluidsynth.so.3",
    "/usr/lib/aarch64-linux-gnu/libfluidsynth.so.3.3.4",
    "/usr/lib/aarch64-linux-gnu/libfreeaptx.so.0",
    "/usr/lib/aarch64-linux-gnu/libfreeaptx.so.0.2.2",
    "/usr/lib/aarch64-linux-gnu/libgfortran.so.5",
    "/usr/lib/aarch64-linux-gnu/libgfortran.so.5.0.0",
    "/usr/lib/aarch64-linux-gnu/libgme.so.0",
    "/usr/lib/aarch64-linux-gnu/libgme.so.0.6.3",
    "/usr/lib/aarch64-linux-gnu/libgpm.so.2",
    "/usr/lib/aarch64-linux-gnu/libgssdp-1.6.so.0",
    "/usr/lib/aarch64-linux-gnu/libgssdp-1.6.so.0.106.4",
    "/usr/lib/aarch64-linux-gnu/libgstadaptivedemux-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstadaptivedemux-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstallocators-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstallocators-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstanalytics-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstanalytics-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstapp-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstapp-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstaudio-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstaudio-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstbadaudio-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstbadaudio-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstbase-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstbase-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstbasecamerabinsrc-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstbasecamerabinsrc-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstcheck-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstcheck-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstcodecparsers-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstcodecparsers-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstcodecs-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstcodecs-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstcontroller-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstcontroller-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstcuda-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstcuda-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstdxva-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstdxva-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstfft-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstfft-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstgl-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstgl-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstinsertbin-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstinsertbin-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstisoff-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstisoff-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstmpegts-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstmpegts-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstmse-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstmse-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstnet-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstnet-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstpbutils-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstpbutils-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstphotography-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstphotography-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstplay-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstplay-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstplayer-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstplayer-1.0.so.0.2602.0",
    // The openh264 plugin in the gstreamer-1.0 directory above links this,
    // and it is newer than disks sealed before the codec work.
    "/usr/lib/aarch64-linux-gnu/libopenh264.so.8",
    "/usr/lib/aarch64-linux-gnu/libopenh264.so.2.6.0",
    "/usr/lib/aarch64-linux-gnu/libgstreamer-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstreamer-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstriff-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstriff-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstrtp-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstrtp-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstrtsp-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstrtsp-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstsctp-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstsctp-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstsdp-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstsdp-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgsttag-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgsttag-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgsttranscoder-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgsturidownloader-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgsturidownloader-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstva-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstva-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstvideo-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstvideo-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstvulkan-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstvulkan-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstwayland-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstwayland-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstwebrtc-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstwebrtc-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgstwebrtcnice-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libgstwebrtcnice-1.0.so.0.2602.0",
    "/usr/lib/aarch64-linux-gnu/libgupnp-1.6.so.0",
    "/usr/lib/aarch64-linux-gnu/libgupnp-1.6.so.0.106.8",
    "/usr/lib/aarch64-linux-gnu/libgupnp-igd-1.6.so.0",
    "/usr/lib/aarch64-linux-gnu/libgupnp-igd-1.6.so.0.0.0",
    "/usr/lib/aarch64-linux-gnu/libinstpatch-1.0.so.2",
    "/usr/lib/aarch64-linux-gnu/libinstpatch-1.0.so.2.2.0",
    "/usr/lib/aarch64-linux-gnu/libjson-glib-1.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libjson-glib-1.0.so.0.1000.6",
    "/usr/lib/aarch64-linux-gnu/liblapack.so.3",
    "/usr/lib/aarch64-linux-gnu/liblc3.so.1",
    "/usr/lib/aarch64-linux-gnu/libldacBT_enc.so.2",
    "/usr/lib/aarch64-linux-gnu/libldacBT_enc.so.2.0.2",
    "/usr/lib/aarch64-linux-gnu/liblrdf.so.0",
    "/usr/lib/aarch64-linux-gnu/liblrdf.so.0.0.0",
    "/usr/lib/aarch64-linux-gnu/libltc.so.11",
    "/usr/lib/aarch64-linux-gnu/libltc.so.11.2.0",
    "/usr/lib/aarch64-linux-gnu/libmbedcrypto.so.16",
    "/usr/lib/aarch64-linux-gnu/libmbedcrypto.so.3.6.6",
    "/usr/lib/aarch64-linux-gnu/libmjpegutils-2.1.so.0",
    "/usr/lib/aarch64-linux-gnu/libmjpegutils-2.1.so.0.0.0",
    "/usr/lib/aarch64-linux-gnu/libmodplug.so.1",
    "/usr/lib/aarch64-linux-gnu/libmodplug.so.1.0.0",
    "/usr/lib/aarch64-linux-gnu/libmpcdec.so.6",
    "/usr/lib/aarch64-linux-gnu/libmpcdec.so.6.1.0",
    "/usr/lib/aarch64-linux-gnu/libmpeg2encpp-2.1.so.0",
    "/usr/lib/aarch64-linux-gnu/libmpeg2encpp-2.1.so.0.0.0",
    "/usr/lib/aarch64-linux-gnu/libmplex2-2.1.so.0",
    "/usr/lib/aarch64-linux-gnu/libmplex2-2.1.so.0.0.0",
    "/usr/lib/aarch64-linux-gnu/libncurses.so.6",
    "/usr/lib/aarch64-linux-gnu/libncurses.so.6.5",
    "/usr/lib/aarch64-linux-gnu/libneon.so.27",
    "/usr/lib/aarch64-linux-gnu/libneon.so.27.7.2",
    "/usr/lib/aarch64-linux-gnu/libnice.so.10",
    "/usr/lib/aarch64-linux-gnu/libnice.so.10.14.0",
    "/usr/lib/aarch64-linux-gnu/libnorm.so.1",
    "/usr/lib/aarch64-linux-gnu/libonnx.so.1",
    "/usr/lib/aarch64-linux-gnu/libonnx_proto.so.1",
    "/usr/lib/aarch64-linux-gnu/libonnxruntime.so.1.21",
    "/usr/lib/aarch64-linux-gnu/libonnxruntime.so.1.21.0",
    "/usr/lib/aarch64-linux-gnu/libopencore-amrnb.so.0",
    "/usr/lib/aarch64-linux-gnu/libopencore-amrnb.so.0.0.5",
    "/usr/lib/aarch64-linux-gnu/libopencore-amrwb.so.0",
    "/usr/lib/aarch64-linux-gnu/libopencore-amrwb.so.0.0.5",
    "/usr/lib/aarch64-linux-gnu/libopenmpt.so.0",
    "/usr/lib/aarch64-linux-gnu/libopenmpt.so.0.4.4",
    "/usr/lib/aarch64-linux-gnu/liborc-0.4.so.0",
    "/usr/lib/aarch64-linux-gnu/liborc-0.4.so.0.41.0",
    "/usr/lib/aarch64-linux-gnu/libpgm-5.3.so.0",
    "/usr/lib/aarch64-linux-gnu/libpgm-5.3.so.0.0.128",
    "/usr/lib/aarch64-linux-gnu/libplacebo.so.349",
    "/usr/lib/aarch64-linux-gnu/libpocketsphinx.so.3",
    "/usr/lib/aarch64-linux-gnu/libpocketsphinx.so.3.0.0",
    "/usr/lib/aarch64-linux-gnu/libpostproc.so.58",
    "/usr/lib/aarch64-linux-gnu/libpostproc.so.58.3.100",
    "/usr/lib/aarch64-linux-gnu/libprotobuf.so.32",
    "/usr/lib/aarch64-linux-gnu/libprotobuf.so.32.0.12",
    "/usr/lib/aarch64-linux-gnu/libpthreadpool.so.0",
    "/usr/lib/aarch64-linux-gnu/libqrencode.so.4",
    "/usr/lib/aarch64-linux-gnu/libqrencode.so.4.1.1",
    "/usr/lib/aarch64-linux-gnu/librabbitmq.so.0.15.0",
    "/usr/lib/aarch64-linux-gnu/librabbitmq.so.4",
    "/usr/lib/aarch64-linux-gnu/libraptor2.so.0",
    "/usr/lib/aarch64-linux-gnu/libraptor2.so.0.0.0",
    "/usr/lib/aarch64-linux-gnu/libre2.so.11",
    "/usr/lib/aarch64-linux-gnu/libre2.so.11.0.0",
    "/usr/lib/aarch64-linux-gnu/librist.so.4",
    "/usr/lib/aarch64-linux-gnu/librist.so.4.4.0",
    "/usr/lib/aarch64-linux-gnu/librom1394.so.0",
    "/usr/lib/aarch64-linux-gnu/librom1394.so.0.3.0",
    "/usr/lib/aarch64-linux-gnu/librubberband.so.2",
    "/usr/lib/aarch64-linux-gnu/librubberband.so.2.3.0",
    "/usr/lib/aarch64-linux-gnu/libsbc.so.1",
    "/usr/lib/aarch64-linux-gnu/libsbc.so.1.3.1",
    "/usr/lib/aarch64-linux-gnu/libshout.so.3",
    "/usr/lib/aarch64-linux-gnu/libshout.so.3.2.0",
    "/usr/lib/aarch64-linux-gnu/libslang.so.2",
    "/usr/lib/aarch64-linux-gnu/libslang.so.2.3.3",
    "/usr/lib/aarch64-linux-gnu/libsodium.so.23",
    "/usr/lib/aarch64-linux-gnu/libsodium.so.23.3.0",
    "/usr/lib/aarch64-linux-gnu/libsoup-3.0.so.0",
    "/usr/lib/aarch64-linux-gnu/libsoup-3.0.so.0.7.4",
    "/usr/lib/aarch64-linux-gnu/libspandsp.so.2",
    "/usr/lib/aarch64-linux-gnu/libspandsp.so.2.0.0",
    "/usr/lib/aarch64-linux-gnu/libsphinxbase.so.3",
    "/usr/lib/aarch64-linux-gnu/libsphinxbase.so.3.0.0",
    "/usr/lib/aarch64-linux-gnu/libsrt-gnutls.so.1.5",
    "/usr/lib/aarch64-linux-gnu/libsrt-gnutls.so.1.5.4",
    "/usr/lib/aarch64-linux-gnu/libsrtp2.so.1",
    "/usr/lib/aarch64-linux-gnu/libssh.so.4",
    "/usr/lib/aarch64-linux-gnu/libssh.so.4.10.5",
    "/usr/lib/aarch64-linux-gnu/libswresample.so.5",
    "/usr/lib/aarch64-linux-gnu/libswresample.so.5.3.100",
    "/usr/lib/aarch64-linux-gnu/libswscale.so.8",
    "/usr/lib/aarch64-linux-gnu/libswscale.so.8.3.100",
    "/usr/lib/aarch64-linux-gnu/libtag.so.2",
    "/usr/lib/aarch64-linux-gnu/libtag.so.2.0.2",
    "/usr/lib/aarch64-linux-gnu/libtheora.so.0",
    "/usr/lib/aarch64-linux-gnu/libtheora.so.0.4.0",
    "/usr/lib/aarch64-linux-gnu/libunibreak.so.6",
    "/usr/lib/aarch64-linux-gnu/libunibreak.so.6.0.1",
    "/usr/lib/aarch64-linux-gnu/libv4l2.so.0",
    "/usr/lib/aarch64-linux-gnu/libv4l2.so.0.0.0",
    "/usr/lib/aarch64-linux-gnu/libv4lconvert.so.0",
    "/usr/lib/aarch64-linux-gnu/libv4lconvert.so.0.0.0",
    "/usr/lib/aarch64-linux-gnu/libvidstab.so.1.1",
    "/usr/lib/aarch64-linux-gnu/libvisual-0.4.so.0",
    "/usr/lib/aarch64-linux-gnu/libvisual-0.4.so.0.0.0",
    "/usr/lib/aarch64-linux-gnu/libvo-aacenc.so.0",
    "/usr/lib/aarch64-linux-gnu/libvo-aacenc.so.0.0.4",
    "/usr/lib/aarch64-linux-gnu/libvo-amrwbenc.so.0",
    "/usr/lib/aarch64-linux-gnu/libvo-amrwbenc.so.0.0.4",
    "/usr/lib/aarch64-linux-gnu/libvorbisfile.so.3",
    "/usr/lib/aarch64-linux-gnu/libvorbisfile.so.3.3.8",
    "/usr/lib/aarch64-linux-gnu/libwavpack.so.1",
    "/usr/lib/aarch64-linux-gnu/libwavpack.so.1.2.7",
    "/usr/lib/aarch64-linux-gnu/libxslt.so.1",
    "/usr/lib/aarch64-linux-gnu/libxslt.so.1.1.35",
    "/usr/lib/aarch64-linux-gnu/libyajl.so.2",
    "/usr/lib/aarch64-linux-gnu/libyajl.so.2.1.0",
    "/usr/lib/aarch64-linux-gnu/libzbar.so.0",
    "/usr/lib/aarch64-linux-gnu/libzbar.so.0.3.0",
    "/usr/lib/aarch64-linux-gnu/libzimg.so.2",
    "/usr/lib/aarch64-linux-gnu/libzimg.so.2.0.0",
    "/usr/lib/aarch64-linux-gnu/libzmq.so.5",
    "/usr/lib/aarch64-linux-gnu/libzmq.so.5.2.5",
    "/etc/skel/.config/picom",
    "/etc/skel/.config/pcmanfm/limen",
    "/etc/skel/.config/mimeapps.list",
    "/usr/share/backgrounds/limen",
    "/usr/share/themes/Limen",
    "/usr/share/themes/Limen-Retina",
    "/usr/share/applications/limen-settings.desktop",
    "/usr/share/applications/limen-steam.desktop",
    "/usr/share/applications/limen-browser.desktop",
    "/usr/share/applications/limen-files.desktop",
    "/usr/share/applications/limen-downloads.desktop",
    "/usr/share/applications/limen-terminal.desktop",
    "/usr/share/applications/limen-exe.desktop",
    "/usr/share/applications/mimeapps.list",
    "/usr/share/applications/limen-apps.desktop",
    // The desktop compositor is built by Limen (static wlroots, Debian's
    // libsfdo). Without these, existing disks kept an older labwc.
    "/usr/bin/labwc",
    "/usr/share/doc/labwc/limen-build",
    // Icons for running app_ids, outside any icon index (refresh keeps
    // directory times, so GTK would trust a stale /usr/share index).
    "/usr/local/share/icons",
    // Their 2026-10-30 location; refresh removes these from older disks.
    "/usr/share/icons/hicolor/scalable/apps/steamwebhelper.svg",
    "/usr/share/icons/hicolor/scalable/apps/LimenTerminal.svg",
    "/usr/share/icons/hicolor/scalable/apps/limen-apps.svg",
    "/usr/share/icons/hicolor/scalable/apps/limen-quick-settings.svg",
    // Chromium is bundled under /opt/limen/chromium. These entry points and
    // its managed policy make it the default browser on disks created before
    // it replaced Firefox.
    "/etc/chromium",
    "/usr/bin/chromium",
    "/etc/alternatives/x-www-browser",
    "/etc/alternatives/gnome-www-browser",
    // Firefox ESR was the default browser before Runtime 5 switched to
    // Chromium. The current image has none of these paths, so refresh removes
    // them from older disks. Debian's package database still lists it.
    "/usr/lib/firefox-esr",
    "/usr/bin/firefox",
    "/usr/bin/firefox-esr",
    "/usr/share/applications/firefox-esr.desktop",
    "/etc/firefox-esr",
    // Runtimes 4 and 5 used the project's earlier name for the same paths.
    "/opt/asterion",
    "/usr/local/lib/asterion",
    "/usr/local/share/asterion",
    "/usr/sbin/asterion-runtime-init",
    "/usr/share/doc/libplank1/asterion-build",
    "/etc/asterion",
    "/etc/xdg/pcmanfm-qt/asterion",
    "/etc/xdg/tint2/asterion.tint2rc",
    "/etc/xdg/openbox/asterion-menu.xml",
    "/etc/skel/.config/pcmanfm/asterion",
    "/usr/share/backgrounds/asterion",
    "/usr/share/themes/Asterion",
    "/usr/share/themes/Asterion-Retina",
    "/usr/share/applications/asterion-settings.desktop",
    "/usr/share/applications/asterion-steam.desktop",
    "/usr/share/applications/asterion-browser.desktop",
    "/usr/share/applications/asterion-files.desktop",
    "/usr/share/applications/asterion-downloads.desktop",
    "/usr/share/applications/asterion-terminal.desktop",
    "/usr/share/applications/asterion-exe.desktop",
];

#[derive(Debug, Clone)]
pub struct MigrationTools {
    pub debugfs: PathBuf,
    pub e2fsck: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum Entry {
    Directory,
    File { sha256: String, mode: u32 },
    Symlink(PathBuf),
}

/// An inode's numeric owner, which `Entry` deliberately leaves out: a file
/// whose bytes and mode are unchanged must not be rewritten just to correct
/// its ownership.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Owner {
    uid: u32,
    gid: u32,
}

/// The seed's owner for one path. A seed inspected before owners were
/// recorded has none, and root is then what a packaged runtime file is.
fn new_owner(owners: &BTreeMap<String, Owner>, name: &str) -> Owner {
    owners
        .get(name)
        .copied()
        .unwrap_or(Owner { uid: 0, gid: 0 })
}

/// One image's runtime contents: what each path is, and who owns it.
#[derive(Debug, Default, Clone)]
struct Inspection {
    entries: BTreeMap<String, Entry>,
    owners: BTreeMap<String, Owner>,
}

fn owner_of(stat: &debugfs::Stat) -> Owner {
    Owner {
        uid: stat.uid,
        gid: stat.gid,
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateIntent {
    format_version: u32,
    disk: PathBuf,
    device: u64,
    inode: u64,
    seed_archive_sha256: String,
    metadata_sha256: String,
    #[serde(default)]
    writes_sha256: Option<String>,
    zero_metadata: Vec<crate::metadata_undo::ZeroRange>,
    original: BTreeMap<String, Entry>,
    replacement: BTreeMap<String, Entry>,
    // Absent in an intent saved before ownership was repaired; an empty map
    // then disables the ownership pass instead of claiming root for everything.
    #[serde(default)]
    original_owners: BTreeMap<String, Owner>,
    #[serde(default)]
    replacement_owners: BTreeMap<String, Owner>,
}

pub(crate) fn digest(path: &Path, control: &SetupControl) -> Result<String> {
    hash_file(path, control, false)
}

fn hash_file(path: &Path, control: &SetupControl, progress: bool) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    // Inspection hashes many tiny files. Don't zero a MiB for each inode;
    // retain the large streaming buffer for archives and complete disk images.
    let capacity = usize::try_from(file.metadata()?.len().min(1024 * 1024))?.max(1);
    let mut bytes = vec![0; capacity];
    let mut completed = 0;
    loop {
        control.check_cancelled()?;
        let size = file.read(&mut bytes)?;
        if size == 0 {
            break;
        }
        hash.update(&bytes[..size]);
        completed += size as u64;
        if progress {
            control.advance(completed);
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn hash_phase(path: &Path, control: &SetupControl, phase: &'static str) -> Result<String> {
    control.phase(phase, fs::metadata(path)?.len(), true);
    hash_file(path, control, true)
}

fn check(tools: &MigrationTools, disk: &Path, control: &SetupControl) -> Result<()> {
    let output = control.run(
        parser_command(&tools.e2fsck)
            .args(["-f", "-n", "-E", "no_optimize_extents"])
            .arg(disk),
        None,
    )?;
    if !crate::disk_recovery_service::filesystem_clean(disk, &output) {
        control.log(&format!(
            "Filesystem check failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        bail!(
            "runtime update requires a clean, fully checked filesystem: {}; use Disk Recovery",
            disk.display()
        );
    }
    Ok(())
}
fn payload(tree: &Path, name: &str) -> PathBuf {
    tree.join(format!("{:x}", Sha256::digest(name.as_bytes())))
}

fn inspect_batch(
    tools: &MigrationTools,
    disk: &Path,
    requests: &[String],
    work: &Path,
    control: &SetupControl,
) -> Result<Vec<String>> {
    let mut results = Vec::new();
    // stat/dump replies are small, but each debugfs process opens the image
    // and reloads its metadata. Amortize that work over more inodes. Directory
    // listings can be large, so keep their existing capture bound unchanged.
    let batch_size = if requests.iter().any(|request| request.starts_with("ls ")) {
        32
    } else {
        256
    };
    for chunk in requests.chunks(batch_size) {
        let mut batch = NamedTempFile::new_in(work)?;
        for request in chunk {
            writeln!(batch, "{request}")?;
        }
        batch.flush()?;
        let output = control.run(
            parser_command(&tools.debugfs)
                .arg("-f")
                .arg(batch.path())
                .arg(disk),
            None,
        )?;
        if !output.status.success() {
            bail!("runtime image inspection failed");
        }
        // The guest wrote these names and inodes: parse them with the bounded
        // parsers, which reject a reply that doesn't match its requests.
        results.extend(debugfs::split_responses(
            &String::from_utf8(output.stdout)?,
            chunk,
        )?);
        if let Some(line) = debugfs::unexpected_stderr(&String::from_utf8_lossy(&output.stderr)) {
            bail!("runtime inspection: {line}");
        }
    }
    Ok(results)
}

fn inspect_ancestors(
    tools: &MigrationTools,
    disk: &Path,
    tree: &Path,
    control: &SetupControl,
) -> Result<Inspection> {
    let mut output = Inspection::default();
    // Inspect all scaffolding ancestors before resolving owned roots. Never
    // traverse an image symlink, including one outside the ownership policy.
    let ancestors: std::collections::BTreeSet<_> = ROOTS
        .iter()
        .flat_map(|root| Path::new(root).ancestors().skip(1))
        .filter(|path| *path != Path::new("/"))
        .collect();
    let requests = ancestors
        .iter()
        .map(|p| Ok(format!("stat {}", quote(p)?)))
        .collect::<Result<Vec<_>>>()?;
    for (path, stat) in ancestors
        .iter()
        .zip(inspect_batch(tools, disk, &requests, tree, control)?)
    {
        if let Some(stat) = debugfs::parse_stat(&stat)? {
            if stat.kind != InodeKind::Directory {
                bail!("migration ancestor isn't a directory: {}", path.display());
            }
            let name = path.to_string_lossy().into_owned();
            output.owners.insert(name.clone(), owner_of(&stat));
            output.entries.insert(name, Entry::Directory);
        }
    }
    Ok(output)
}

#[allow(clippy::too_many_lines)] // One breadth-first walk keeps path validation beside inode decoding.
/// Which extracted files an inspection keeps. Updates write only files that
/// differ from the installed runtime, so only those need to stay on the Mac.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Keep<'a> {
    /// Tests inspect complete trees.
    #[cfg(test)]
    Payload,
    HashesOnly,
    /// Keep a file only if it differs from this installed-runtime entry.
    ChangedFrom(&'a BTreeMap<String, Entry>),
}

/// Free space every staging step leaves on the Mac: the level where Linux
/// disk writes pause, so an update never takes the Mac below it.
const STAGING_FLOOR_BYTES: u64 = limen_core::DISK_SPACE_RESERVE_BYTES;

/// Files extracted per debugfs run, so free space is checked against what
/// one run writes rather than a whole directory level.
const DUMP_GROUP: usize = 256;

/// Extract regular files in groups, checking free space against each group's
/// real size, and record their hashes. `Keep::HashesOnly` deletes each file
/// once it is hashed.
fn dump_and_hash(
    tools: &MigrationTools,
    disk: &Path,
    tree: &Path,
    control: &SetupControl,
    keep: Keep<'_>,
    files: &[(String, u32, u64)],
    entries: &mut BTreeMap<String, Entry>,
) -> Result<()> {
    for group in files.chunks(DUMP_GROUP) {
        let bytes = group.iter().map(|(_, _, size)| *size).sum::<u64>();
        crate::storage_capacity::require_available_bytes(
            tree,
            bytes.saturating_add(STAGING_FLOOR_BYTES),
            "update Limen",
        )?;
        let requests = group
            .iter()
            .map(|(name, _, _)| {
                Ok(format!(
                    "dump {} {}",
                    quote(Path::new(name))?,
                    quote(&payload(tree, name))?
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        inspect_batch(tools, disk, &requests, tree, control)?;
        for (name, mode, _) in group {
            let path = payload(tree, name);
            let entry = Entry::File {
                sha256: digest(&path, control)?,
                mode: *mode,
            };
            let discard = match keep {
                #[cfg(test)]
                Keep::Payload => false,
                Keep::HashesOnly => true,
                Keep::ChangedFrom(installed) => installed.get(name) == Some(&entry),
            };
            if discard {
                fs::remove_file(&path)?;
            }
            entries.insert(name.clone(), entry);
        }
    }
    Ok(())
}

fn inspect(
    tools: &MigrationTools,
    disk: &Path,
    tree: &Path,
    control: &SetupControl,
    keep: Keep<'_>,
) -> Result<Inspection> {
    fs::create_dir_all(tree)?;
    let mut output = inspect_ancestors(tools, disk, tree, control)?;
    let mut payload_bytes = 0_u64;
    let mut pending: Vec<String> = ROOTS.iter().map(|s| (*s).into()).collect();
    let mut queued = pending.len();
    while !pending.is_empty() {
        control.advance(output.entries.len() as u64);
        let requests = pending
            .iter()
            .map(|p| Ok(format!("stat {}", quote(Path::new(p))?)))
            .collect::<Result<Vec<_>>>()?;
        let stats = inspect_batch(tools, disk, &requests, tree, control)?;
        let mut directories = Vec::new();
        let mut files = Vec::new();
        for (name, stat) in pending.iter().zip(stats) {
            let Some(stat) = debugfs::parse_stat(&stat)? else {
                if ROOTS.contains(&name.as_str()) {
                    continue;
                }
                bail!("missing runtime inode {name}");
            };
            // Include host allocation rounding, inode/directory entries and
            // manifest overhead in the staging bound, even for empty files.
            payload_bytes = payload_bytes
                .checked_add(ENTRY_OVERHEAD_BYTES)
                .context("runtime metadata overflow")?;
            if payload_bytes > MAX_PAYLOAD_BYTES {
                bail!("runtime staging exceeds its 8 GiB limit");
            }
            let entry = match stat.kind {
                InodeKind::Directory => {
                    directories.push(name.clone());
                    Entry::Directory
                }
                InodeKind::Symlink => Entry::Symlink(PathBuf::from(
                    if let Some(target) = stat.fast_link.clone() {
                        target
                    } else {
                        slow_link(tools, disk, tree, name, stat.size, control)?
                    },
                )),
                InodeKind::Regular => {
                    payload_bytes = payload_bytes
                        .checked_add(stat.size)
                        .context("runtime size overflow")?;
                    if payload_bytes > MAX_PAYLOAD_BYTES {
                        bail!("runtime files exceed the 8 GiB staging limit; no update can start");
                    }
                    files.push((name.clone(), stat.mode, stat.size));
                    output.owners.insert(name.clone(), owner_of(&stat));
                    continue;
                }
                InodeKind::Other(kind) => bail!("unsupported runtime inode {name} ({kind})"),
            };
            output.owners.insert(name.clone(), owner_of(&stat));
            output.entries.insert(name.clone(), entry);
        }
        dump_and_hash(
            tools,
            disk,
            tree,
            control,
            keep,
            &files,
            &mut output.entries,
        )?;
        let requests = directories
            .iter()
            .map(|name| Ok(format!("ls -p {}", quote(Path::new(name))?)))
            .collect::<Result<Vec<_>>>()?;
        pending.clear();
        for (directory, listing) in directories
            .iter()
            .zip(inspect_batch(tools, disk, &requests, tree, control)?)
        {
            for entry in debugfs::parse_listing(&listing)? {
                // Stop before stat-ing a listing that can only exceed the
                // staging bound; depth and path length are bounded per path.
                queued += 1;
                if queued > MAX_ENTRIES {
                    bail!("runtime tree has more than {MAX_ENTRIES} entries");
                }
                pending.push(debugfs::child_path(directory, &entry.name)?);
            }
        }
    }
    Ok(output)
}

/// Read a symlink target stored in a data block, bounded before and after the
/// dump: the inode's size is guest-written and the dump trusts it.
fn slow_link(
    tools: &MigrationTools,
    disk: &Path,
    tree: &Path,
    name: &str,
    size: u64,
    control: &SetupControl,
) -> Result<String> {
    if size == 0 || size > debugfs::MAX_LINK_BYTES {
        bail!("runtime symlink target length is unsupported at {name}");
    }
    let request = format!(
        "dump {} {}",
        quote(Path::new(name))?,
        quote(&payload(tree, name))?
    );
    inspect_batch(tools, disk, &[request], tree, control)?;
    let mut bytes = Vec::new();
    fs::File::open(payload(tree, name))?
        .take(debugfs::MAX_LINK_BYTES + 1)
        .read_to_end(&mut bytes)?;
    debugfs::link_target(&bytes).with_context(|| format!("runtime symlink {name}"))
}

fn owned(name: &str) -> bool {
    !Path::new(name)
        .components()
        .any(|part| matches!(part, std::path::Component::ParentDir))
        && ROOTS.iter().any(|root| {
            name == *root
                || name
                    .strip_prefix(root)
                    .is_some_and(|tail| tail.starts_with('/'))
        })
}

/// Ownership sits outside the content comparison, so a disk sealed by an
/// earlier builder keeps the Mac user's UID on every path whose bytes and mode
/// still match. Correct those in place: rewriting their contents to change an
/// owner would turn a small update into a whole-disk write. Paths this update
/// created are included, because debugfs's `mkdir` and `symlink` make their
/// inodes root-owned whatever the seed says, so comparing them against the
/// replaced inode's owner would be meaningless. `set_inode_field` does not
/// follow a symlink, so a link's own inode is repaired without touching its
/// target. Scaffolding outside the ownership policy is left alone, as
/// everywhere else here. A seed inspected before owners were recorded has
/// none, which disables the pass rather than claiming root for everything.
///
/// Returns the paths repaired without being rewritten.
fn repair_owners(
    commands: &mut String,
    old: &BTreeMap<String, Entry>,
    new: &BTreeMap<String, Entry>,
    old_owners: &BTreeMap<String, Owner>,
    new_owners: &BTreeMap<String, Owner>,
    changed: &[String],
) -> Result<Vec<String>> {
    let mut repaired = Vec::new();
    if new_owners.is_empty() {
        return Ok(repaired);
    }
    let written: std::collections::HashSet<&String> = changed.iter().collect();
    for name in new.keys() {
        if !owned(name) {
            continue;
        }
        let created = written.contains(name) || !old.contains_key(name);
        let want = new_owner(new_owners, name);
        if !created && old_owners.get(name) == Some(&want) {
            continue;
        }
        let guest = quote(Path::new(name))?;
        writeln!(
            commands,
            "set_inode_field {guest} uid {}\nset_inode_field {guest} gid {}",
            want.uid, want.gid
        )?;
        if !created {
            repaired.push(name.clone());
        }
    }
    Ok(repaired)
}

#[allow(clippy::too_many_lines)] // One ordered command stream: removals, directories, contents, owners.
fn apply(
    tools: &MigrationTools,
    disk: &Path,
    source: &Path,
    old: &Inspection,
    new: &Inspection,
    control: &SetupControl,
) -> Result<Vec<String>> {
    let mut commands = String::new();
    let mut changed = Vec::new();
    let (old_owners, new_owners) = (&old.owners, &new.owners);
    let (old, new) = (&old.entries, &new.entries);
    // A runtime file can become a symlink or the reverse between releases;
    // the write below removes the old inode first. Directory changes would
    // need a recursive removal, so they still stop for inspection.
    for (name, entry) in new {
        if old.get(name).is_some_and(|previous| {
            matches!(previous, Entry::Directory) != matches!(entry, Entry::Directory)
        }) {
            bail!("runtime inode type changed at {name}; migration requires inspection");
        }
    }
    let mut removed: Vec<_> = old
        .iter()
        .filter(|(name, _)| owned(name) && !new.contains_key(*name))
        .collect();
    removed.sort_by_key(|(name, _)| std::cmp::Reverse(name.matches('/').count()));
    for (name, entry) in removed {
        writeln!(
            commands,
            "{} {}",
            if *entry == Entry::Directory {
                "rmdir"
            } else {
                "rm"
            },
            quote(Path::new(name))?
        )?;
        changed.push(name.clone());
    }
    let directories: Vec<_> = new
        .iter()
        .filter(|(name, entry)| {
            **entry == Entry::Directory && (!owned(name) || old.get(*name) != Some(*entry))
        })
        .map(|(name, _)| name)
        .collect();
    let requests = directories
        .iter()
        .map(|name| Ok(format!("stat {}", quote(Path::new(name))?)))
        .collect::<Result<Vec<_>>>()?;
    let stats = inspect_batch(tools, disk, &requests, source, control)?;
    let directory_stats: BTreeMap<_, _> = directories.into_iter().zip(stats).collect();
    for (name, entry) in new {
        // Extraction creates scaffolding parents; only directory creation is
        // allowed there. It must never replace a pre-existing symlink/file.
        if !owned(name) && *entry != Entry::Directory {
            bail!("unowned runtime path {name}");
        }
        let guest = quote(Path::new(name))?;
        if matches!(entry, Entry::Directory) {
            if owned(name) && old.get(name) == Some(entry) {
                continue;
            }
            // Verify every scaffolding ancestor inside the image, rather than
            // trusting host directories produced by rdump.
            match debugfs::parse_stat(&directory_stats[name])? {
                Some(stat) if stat.kind != InodeKind::Directory => {
                    bail!("migration ancestor isn't a directory: {name}");
                }
                Some(_) => {}
                None => writeln!(commands, "mkdir {guest}")?,
            }
            continue;
        }
        if old.get(name) == Some(entry) {
            continue;
        }
        if old
            .get(name)
            .is_some_and(|value| matches!(value, Entry::Directory))
        {
            bail!("runtime inode type changed at {name}; migration requires inspection");
        }
        changed.push(name.clone());
        if old.contains_key(name) {
            writeln!(commands, "rm {guest}")?;
        }
        match entry {
            Entry::File { mode, .. } => {
                // `write` creates the inode as the extracting user would,
                // so mode and owner are both set from the seed explicitly.
                let owner = new_owner(new_owners, name);
                writeln!(
                    commands,
                    "write {} {guest}\nset_inode_field {guest} mode 0{:o}\nset_inode_field {guest} uid {}\nset_inode_field {guest} gid {}",
                    quote(&payload(source, name))?,
                    0o100_000 | mode,
                    owner.uid,
                    owner.gid
                )?;
            }
            Entry::Symlink(target) => {
                writeln!(commands, "symlink {guest} {}", quote(target)?)?;
            }
            Entry::Directory => unreachable!(),
        }
    }
    changed.extend(repair_owners(
        &mut commands,
        old,
        new,
        old_owners,
        new_owners,
        &changed,
    )?);
    apply_commands(tools, disk, source, &commands, control)?;
    // debugfs can report individual failures with exit zero. In-image
    // comparison below checks every file, link and deletion, not exit alone.
    Ok(changed)
}

fn apply_commands(
    tools: &MigrationTools,
    disk: &Path,
    source: &Path,
    commands: &str,
    control: &SetupControl,
) -> Result<()> {
    #[cfg(test)]
    if control.injects_interruptions() && !disk.to_string_lossy().starts_with("limen-overlay-v1:") {
        // Exercise interruption after each debugfs mutation, including the gap
        // between unlink/write and every inode-field write.
        for command in commands.split_inclusive('\n') {
            write_batch(tools, disk, source, command, control)?;
        }
        return Ok(());
    }
    control.phase(
        if disk.to_string_lossy().starts_with("limen-overlay-v1:") {
            "Preparing changes"
        } else {
            "Installing the update"
        },
        commands.lines().count() as u64,
        false,
    );
    let mut completed = 0;
    let mut pending = String::new();
    for command in commands.split_inclusive('\n') {
        if pending.len() + command.len() > 16 * 1024 {
            write_batch(tools, disk, source, &pending, control)?;
            completed += pending.lines().count() as u64;
            control.advance(completed);
            pending.clear();
        }
        pending.push_str(command);
    }
    if !pending.is_empty() {
        write_batch(tools, disk, source, &pending, control)?;
        completed += pending.lines().count() as u64;
        control.advance(completed);
    }
    Ok(())
}

fn write_batch(
    tools: &MigrationTools,
    disk: &Path,
    work: &Path,
    text: &str,
    control: &SetupControl,
) -> Result<()> {
    let mut batch = NamedTempFile::new_in(work)?;
    batch.write_all(text.as_bytes())?;
    batch.flush()?;
    let output = control.run(
        parser_command(&tools.debugfs)
            .args(["-w", "-f"])
            .arg(batch.path())
            .arg(disk),
        None,
    )?;
    if !output.status.success() {
        bail!("runtime update failed");
    }
    control.checkpoint("runtime write batch completed")?;
    Ok(())
}

/// Refresh the selected Runtime-4 disk in place using validated native tools.
///
/// # Errors
/// Before intent publication, failure leaves disk contents unchanged. After
/// publication, failure leaves quarantine and a durable re-apply journal.
/// The runtime selection changes only after filesystem/file verification.
pub fn migrate_4_to_5(
    disks: &DiskStore,
    archive: &Path,
    tools: &MigrationTools,
    control: &SetupControl,
) -> Result<PreparedDisk> {
    update_runtime5(disks, archive, tools, control, None, None)
}

/// Refresh Runtime 5 from a verified seed on the same selected disk.
/// The expected hash comes from the installed package's verified manifest.
///
/// # Errors
/// Rejects changed seeds, live disks and unrelated quarantine. An interrupted
/// update resumes from its saved payload before checking the requested seed.
pub fn refresh_5(
    disks: &DiskStore,
    archive: &Path,
    expected_seed_sha256: &str,
    tools: &MigrationTools,
    control: &SetupControl,
) -> Result<PreparedDisk> {
    refresh_5_indexed(disks, archive, expected_seed_sha256, None, tools, control)
}

/// [`refresh_5`] with the seed's file index, when the app ships one.
///
/// With an index for exactly this seed the update never unpacks the image:
/// it compares the installed runtime with the index and copies only the
/// changed files out of the compressed seed. Without one, or if anything
/// about it fails to verify before the disk is written, the seed is unpacked
/// as before.
///
/// # Errors
/// As [`refresh_5`].
pub fn refresh_5_indexed(
    disks: &DiskStore,
    archive: &Path,
    expected_seed_sha256: &str,
    seed_index: Option<&Path>,
    tools: &MigrationTools,
    control: &SetupControl,
) -> Result<PreparedDisk> {
    resume_pending_update(disks, tools, control)?;
    if disks.recorded_runtime_version()?.as_deref() != Some("5") {
        bail!("runtime refresh requires a recorded Runtime-5 machine");
    }
    control.check_cancelled()?;
    if disks.recorded_seed_sha256()?.as_deref() == Some(expected_seed_sha256) {
        let disk = disks.default_disk_path();
        let lease = DiskSession::acquire(&disk, DiskAccess::ReadOnly)?;
        if lease.reuse_state()? != DiskReuseState::Reusable {
            bail!("Limen’s disk needs a repair. Choose Check Disk, then try again.");
        }
        let stage = journal_dir(disks);
        if stage.try_exists()? {
            if has_pending_update(disks) {
                bail!("runtime update intent changed during preparation");
            }
            let metadata = fs::symlink_metadata(&stage)?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                bail!("unsafe runtime staging directory");
            }
            crate::storage_retention::abandoned_update(&stage)?;
            fs::File::open(stage.parent().context("staging has no parent")?)?.sync_all()?;
        }
        return Ok(PreparedDisk::Existing(disks.default_disk_path()));
    }
    if hash_phase(archive, control, "Verifying the update")? != expected_seed_sha256 {
        bail!("runtime refresh seed doesn't match the verified package");
    }
    update_runtime5(
        disks,
        archive,
        tools,
        control,
        Some(expected_seed_sha256),
        seed_index,
    )
}

/// True while a durable update must finish before the machine may boot.
#[must_use]
pub fn has_pending_update(disks: &DiskStore) -> bool {
    // A broken symlink, unreadable entry or symlinked stage is ambiguous,
    // never evidence that an interrupted update has finished.
    let stage = journal_dir(disks);
    if crate::storage_retention::real_path(&stage).is_err() {
        return true;
    }
    !matches!(fs::symlink_metadata(stage.join("intent.json")), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

fn journal_dir(disks: &DiskStore) -> PathBuf {
    disks
        .default_machine_record_path()
        .with_file_name("runtime-update")
}

// Fixed limits make the storage estimate a maximum rather than a guess based
// on APFS clone sharing. Inspection rejects oversized runtime payloads.
const MAX_PAYLOAD_BYTES: u64 = 8 * 1024 * 1024 * 1024;
/// Staging charge for every inode, whatever its size.
const ENTRY_OVERHEAD_BYTES: u64 = 16 * 1024;
/// The most inodes one walk can stage within [`MAX_PAYLOAD_BYTES`].
#[allow(clippy::cast_possible_truncation)] // 524 288 fits every usize Limen targets.
const MAX_ENTRIES: usize = (MAX_PAYLOAD_BYTES / ENTRY_OVERHEAD_BYTES) as usize;

enum UpdateLease {
    New(DiskSession),
    Resume(DiskRecoverySession),
}

impl UpdateLease {
    fn child_lease(&self) -> Result<limen_disk_lease::ChildLeaseInheritance> {
        match self {
            Self::New(lease) => lease.prepare_child_inheritance(),
            Self::Resume(lease) => lease.prepare_child_inheritance(),
        }
    }
    fn validate(&self) -> Result<()> {
        match self {
            Self::New(lease) => lease.validate_identity(),
            Self::Resume(lease) => lease.verify_identity_and_quarantine(),
        }
    }

    fn activate(&mut self) -> Result<()> {
        match self {
            Self::New(lease) => lease.activate_mutable(),
            Self::Resume(lease) => lease.verify_identity_and_quarantine(),
        }
    }

    fn finish(self, finalize: impl FnOnce() -> Result<()>) -> Result<()> {
        match self {
            Self::New(lease) => lease.finish_clean_with(finalize),
            Self::Resume(lease) => lease.complete_verified_recovery(finalize),
        }
    }
}

/// Resume the saved payload even when a newer package has since been installed.
/// No package or old runtime can be pruned until this returns successfully.
///
/// # Errors
/// A changed disk identity, damaged intent/payload or failed verification leaves
/// the disk unavailable. Filesystem repair is limited to a previously armed intent.
pub fn resume_pending_update(
    disks: &DiskStore,
    tools: &MigrationTools,
    control: &SetupControl,
) -> Result<()> {
    if !has_pending_update(disks) {
        return Ok(());
    }
    let stage = journal_dir(disks);
    control.checkpoint("begin runtime preparation")?;
    for (path, directory) in [
        (&stage, true),
        (&stage.join("new"), true),
        (&stage.join("intent.json"), false),
    ] {
        let metadata = fs::symlink_metadata(path)?;
        if metadata.file_type().is_symlink()
            || metadata.is_dir() != directory
            || (!directory && !metadata.is_file())
        {
            bail!("unsafe interrupted update path");
        }
    }
    if fs::metadata(stage.join("intent.json"))?.len() > 64 * 1024 * 1024 {
        bail!("update intent exceeds its size limit");
    }
    let intent: UpdateIntent = serde_json::from_slice(&fs::read(stage.join("intent.json"))?)?;
    let disk = disks.default_disk_path();
    let metadata = fs::symlink_metadata(&disk)?;
    if !matches!(intent.format_version, 1 | 2)
        || intent.disk != disk
        || metadata.ino() != intent.inode
        || metadata.file_type().is_symlink()
    {
        bail!("interrupted update belongs to a different disk; refusing to write");
    }
    // st_dev is mount-specific and may change across a host reboot. Keep it in
    // the record for diagnostics, but persist the APFS file identity by path
    // and inode. The newly acquired lease pins current device/inode for this
    // maintenance session.
    let lease = if disk_reuse_state(&disk)? == DiskReuseState::Quarantined {
        UpdateLease::Resume(DiskRecoverySession::acquire(&disk)?)
    } else {
        UpdateLease::New(DiskSession::acquire(&disk, DiskAccess::Writable)?)
    };
    let _child_lease = control.bind_disk_lease(lease.child_lease()?)?;
    complete_update(disks, tools, control, &intent, lease, true)
}

// One transaction owns the exclusive disk lease from inspection to publication.
#[allow(clippy::too_many_lines)]
/// The runtime contents an index records, as an inspection of its seed would
/// report them.
///
/// # Errors
/// Rejects a path outside the update's owned roots and their ancestors, an
/// unsafe symlink target or an out-of-range mode, so an index can never make
/// an update touch more than an inspection of the seed could.
fn indexed_inspection(index: &crate::seed_index::SeedIndex) -> Result<Inspection> {
    let ancestors: std::collections::BTreeSet<_> = ROOTS
        .iter()
        .flat_map(|root| Path::new(root).ancestors().skip(1))
        .filter(|path| *path != Path::new("/"))
        .collect();
    let mut output = Inspection::default();
    for entry in &index.entries {
        let entry_path = Path::new(&entry.path);
        quote(entry_path)?;
        let entry_kind = match entry.kind.as_str() {
            "d" => Entry::Directory,
            "l" => Entry::Symlink(PathBuf::from(debugfs::link_target(
                entry
                    .target
                    .as_deref()
                    .context("runtime seed index symlink has no target")?
                    .as_bytes(),
            )?)),
            _ => Entry::File {
                sha256: entry
                    .sha256
                    .clone()
                    .context("runtime seed index file has no hash")?,
                mode: entry
                    .mode
                    .filter(|mode| *mode <= debugfs::MAX_MODE)
                    .context("runtime seed index file mode is invalid")?,
            },
        };
        let scaffolding = entry_kind == Entry::Directory && ancestors.contains(entry_path);
        if !(owned(&entry.path) || scaffolding) {
            bail!(
                "runtime seed index names a path outside the runtime: {}",
                entry.path
            );
        }
        output.owners.insert(
            entry.path.clone(),
            Owner {
                uid: entry.uid,
                gid: entry.gid,
            },
        );
        output.entries.insert(entry.path.clone(), entry_kind);
    }
    Ok(output)
}

/// The update's contents from the seed index, with the files that differ from
/// the installed runtime copied out of the compressed seed into `tree`.
#[allow(clippy::too_many_arguments)] // One call site; each argument is a distinct verified input.
fn replacement_from_index(
    archive: &Path,
    index: &Path,
    seed_archive_sha256: &str,
    old: &Inspection,
    tree: &Path,
    disk: &Path,
    backup_size: u64,
    control: &SetupControl,
) -> Result<Inspection> {
    control.phase("Reading the update", 0, false);
    let index = crate::seed_index::load(index, seed_archive_sha256)?;
    let replacement = indexed_inspection(&index)?;
    let changed: Vec<_> = index
        .entries
        .iter()
        .filter(|entry| {
            entry.kind == "f"
                && old.entries.get(&entry.path) != replacement.entries.get(&entry.path)
        })
        .collect();
    let mut bytes = 0_u64;
    for entry in &changed {
        bytes = bytes
            .checked_add(entry.size.unwrap_or(0))
            .and_then(|n| n.checked_add(ENTRY_OVERHEAD_BYTES))
            .context("runtime size overflow")?;
    }
    if bytes > MAX_PAYLOAD_BYTES {
        bail!("runtime files exceed the 8 GiB staging limit; no update can start");
    }
    crate::storage_capacity::require_available_bytes(
        disk,
        bytes
            .saturating_add(backup_size)
            .saturating_add(STAGING_FLOOR_BYTES),
        "update Limen",
    )?;
    fs::create_dir_all(tree)?;
    let wanted: Vec<_> = changed
        .iter()
        .map(|entry| (payload(tree, &entry.path), *entry))
        .collect();
    crate::seed_index::extract(archive, &index, &wanted, control)?;
    for (path, entry) in &wanted {
        if Some(digest(path, control)?) != entry.sha256 {
            bail!(
                "a file read from the seed doesn't match its index: {}",
                entry.path
            );
        }
    }
    control.log(&format!(
        "Update read from the compressed seed without unpacking it: {} changed files, {bytes} bytes staged",
        wanted.len()
    ));
    Ok(replacement)
}

/// A file's size and its `[file block, image block, blocks]` runs.
type FileMap = (u64, Vec<[u64; 3]>);

/// Each regular file's size and extent map, checked against the hash the
/// filesystem reader gave for it.
fn extent_maps<'a>(
    tools: &MigrationTools,
    image: &Path,
    handle: &fs::File,
    (block_bytes, image_bytes): (u64, u64),
    inspection: &'a Inspection,
    work: &Path,
    control: &SetupControl,
) -> Result<BTreeMap<&'a String, FileMap>> {
    let files: Vec<&String> = inspection
        .entries
        .iter()
        .filter(|(_, entry)| matches!(entry, Entry::File { .. }))
        .map(|(name, _)| name)
        .collect();
    let mut maps: BTreeMap<&String, FileMap> = BTreeMap::new();
    for group in files.chunks(DUMP_GROUP) {
        let requests = group
            .iter()
            .map(|name| Ok(format!("stat {}", quote(Path::new(name))?)))
            .collect::<Result<Vec<_>>>()?;
        for (name, reply) in group
            .iter()
            .zip(inspect_batch(tools, image, &requests, work, control)?)
        {
            let stat = debugfs::parse_stat(&reply)?
                .with_context(|| format!("missing runtime inode {name}"))?;
            if stat.kind != InodeKind::Regular {
                bail!("runtime inode changed type during indexing: {name}");
            }
            let extents: Vec<[u64; 3]> = debugfs::parse_extents(&reply)
                .with_context(|| format!("no extent map for {name}"))?
                .into_iter()
                .map(|extent| [extent.logical, extent.physical, extent.blocks])
                .collect();
            let through_map = crate::seed_index::hash_through_extents(
                handle,
                block_bytes,
                stat.size,
                &extents,
                image_bytes,
            )
            .with_context(|| format!("extent map of {name}"))?;
            let Some(Entry::File { sha256, .. }) = inspection.entries.get(*name) else {
                bail!("runtime inode changed type during indexing: {name}");
            };
            if &through_map != sha256 {
                bail!("extent map of {name} doesn't give the bytes the filesystem reader gives");
            }
            maps.insert(*name, (stat.size, extents));
        }
    }
    Ok(maps)
}

/// Write the file index for a sealed seed image; see [`crate::seed_index`].
///
/// The image is inspected exactly as an update inspects a seed, so the index
/// records what that inspection would report. Each file is then read a second
/// time through its extent map from the raw image, and the two hashes must
/// agree: the hash the index carries comes from the filesystem reader, never
/// from the map it is later used to check.
///
/// Returns the number of entries, and how many files were then copied out
/// of the compressed archive and verified.
///
/// # Errors
/// Fails if the image cannot be inspected, a file has no plain extent map, or
/// the two reads of any file differ.
pub fn write_seed_index(
    tools: &MigrationTools,
    image: &Path,
    seed_archive: &Path,
    output: &Path,
    control: &SetupControl,
) -> Result<(usize, usize)> {
    use std::os::unix::fs::FileExt;
    let directory = output.parent().context("seed index has no directory")?;
    let work = tempfile::tempdir_in(directory)?;
    let inspection = inspect(
        tools,
        image,
        &work.path().join("tree"),
        control,
        Keep::HashesOnly,
    )?;
    let handle = fs::File::open(image)?;
    let image_bytes = handle.metadata()?.len();
    let mut superblock = [0_u8; 64];
    handle.read_exact_at(&mut superblock, 1024)?;
    let log_block = u32::from_le_bytes([
        superblock[24],
        superblock[25],
        superblock[26],
        superblock[27],
    ]);
    if superblock[56..58] != [0x53, 0xef] || log_block > 6 {
        bail!("seed image is not an ext4 filesystem");
    }
    let block_bytes = 1024_u64 << log_block;
    let mut maps = extent_maps(
        tools,
        image,
        &handle,
        (block_bytes, image_bytes),
        &inspection,
        work.path(),
        control,
    )?;
    let mut entries = Vec::with_capacity(inspection.entries.len());
    for (name, entry) in &inspection.entries {
        let owner = inspection
            .owners
            .get(name)
            .with_context(|| format!("no owner recorded for {name}"))?;
        let mut record = crate::seed_index::IndexEntry {
            path: name.clone(),
            uid: owner.uid,
            gid: owner.gid,
            kind: "d".into(),
            target: None,
            mode: None,
            size: None,
            sha256: None,
            extents: Vec::new(),
        };
        match entry {
            Entry::Directory => {}
            Entry::Symlink(target) => {
                record.kind = "l".into();
                record.target = Some(target.to_string_lossy().into_owned());
            }
            Entry::File { sha256, mode } => {
                let (size, extents) = maps.remove(name).context("file has no extent map")?;
                record.kind = "f".into();
                record.mode = Some(*mode);
                record.size = Some(size);
                record.sha256 = Some(sha256.clone());
                record.extents = extents;
            }
        }
        entries.push(record);
    }
    let seed_archive_sha256 = digest(seed_archive, control)?;
    let index = crate::seed_index::SeedIndex {
        format_version: crate::seed_index::FORMAT_VERSION,
        seed_archive_sha256: seed_archive_sha256.clone(),
        image_bytes,
        block_bytes,
        entries,
    };
    index.validate(&seed_archive_sha256)?;
    // What an update will derive from this index must be what the inspection saw.
    let derived = indexed_inspection(&index)?;
    if derived.entries != inspection.entries || derived.owners != inspection.owners {
        bail!("seed index doesn't reproduce the seed's inspection");
    }
    let checked = verify_extraction(seed_archive, &index, work.path(), control)?;
    crate::seed_index::store(&index, output)?;
    Ok((index.entries.len(), checked))
}

/// Prove on this seed what an update will do with its index: copy a spread of
/// files (every 37th, and every file with a hole, up to 512 MiB) out of the
/// compressed archive and compare each with its recorded hash. This reads the
/// real archive framing, so a seed packed in a way the app cannot stream
/// fails the build instead of an update.
fn verify_extraction(
    seed_archive: &Path,
    index: &crate::seed_index::SeedIndex,
    work: &Path,
    control: &SetupControl,
) -> Result<usize> {
    let tree = work.join("extraction-check");
    fs::create_dir_all(&tree)?;
    let mut budget = 512_u64 * 1024 * 1024;
    let mut wanted = Vec::new();
    for (number, entry) in index
        .entries
        .iter()
        .filter(|entry| entry.kind == "f")
        .enumerate()
    {
        let size = entry.size.unwrap_or(0);
        let mut next = 0_u64;
        let holes = entry.extents.iter().any(|[logical, _, blocks]| {
            let gap = *logical != next;
            next = logical + blocks;
            gap
        });
        if (number % 37 == 0 || holes) && size <= budget {
            budget -= size;
            wanted.push((payload(&tree, &entry.path), entry));
        }
    }
    crate::seed_index::extract(seed_archive, index, &wanted, control)?;
    for (path, entry) in &wanted {
        if Some(digest(path, control)?) != entry.sha256 {
            bail!(
                "{} read from the compressed seed doesn't match its index",
                entry.path
            );
        }
    }
    Ok(wanted.len())
}

#[allow(clippy::too_many_lines)] // One ordered preparation: each step's checkpoint depends on the one before.
fn update_runtime5(
    disks: &DiskStore,
    archive: &Path,
    tools: &MigrationTools,
    control: &SetupControl,
    refresh_seed: Option<&str>,
    seed_index: Option<&Path>,
) -> Result<PreparedDisk> {
    resume_pending_update(disks, tools, control)?;
    let source_version = disks
        .recorded_runtime_version()?
        .context("missing machine record")?;
    if source_version != "4" && source_version != "5" {
        bail!("runtime update requires a Runtime-4 or Runtime-5 machine");
    }
    for tool in [&tools.debugfs, &tools.e2fsck] {
        let metadata = fs::symlink_metadata(tool)?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            bail!("invalid native migration tool");
        }
    }
    let original = disks.default_disk_path();
    let mut lease = DiskSession::acquire(&original, DiskAccess::Writable)?;
    let _child_lease = control.bind_disk_lease(lease.prepare_child_inheritance()?)?;
    let stage = journal_dir(disks);
    control.set_progress(SetupProgress::MigratingMachine {
        source: if source_version == "4" { 4 } else { 5 },
        target: 5,
    });
    control.phase("Checking your disk", 0, false);
    check(tools, &original, control)?;
    let seed_archive_sha256 = hash_phase(archive, control, "Verifying the download")?;
    if refresh_seed.is_some_and(|hash| hash != seed_archive_sha256) {
        bail!("refresh seed changed during preparation");
    }
    let seed_logical = crate::disk_store::guest_seed_logical_size(archive, control)?;
    // The seed unpacks with holes; stage what its filesystem holds.
    let seed_size =
        crate::disk_store::guest_seed_space_estimate(archive, seed_logical, &original, control)?;
    let backup_size = crate::machine_storage::new_backup_budget(disks, &original)?;
    // Each later extraction checks its own real size before writing, and
    // only the replacement payload is kept: the old runtime and the
    // verification passes keep hashes. A fixed 2 x 8 GiB payload bound here
    // asked an 8 GB Air for 22.6 GB (2026-11-15). Without a seed index the
    // unpacked seed must also fit; with one the seed is never unpacked, and
    // the changed files are sized once they are known. Requiring the seed's
    // 4.9 GB regardless stopped a 1 MB update at 5.7 GB free (2026-11-16).
    let seed_requirement = seed_size
        .checked_add(backup_size)
        .and_then(|n| n.checked_add(STAGING_FLOOR_BYTES))
        .context("runtime update storage estimate overflow")?;
    crate::storage_capacity::require_available_bytes(
        &original,
        if seed_index.is_some() {
            backup_size.saturating_add(STAGING_FLOOR_BYTES)
        } else {
            seed_requirement
        },
        "update Limen",
    )?;
    // An interrupted preparation has no intent and has never written the disk.
    // Its fixed staging directory is safe to replace under the disk lease.
    if stage.try_exists()? {
        let metadata = fs::symlink_metadata(&stage)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            bail!("unsafe runtime staging directory");
        }
        crate::storage_retention::abandoned_update(&stage)?;
        if stage.try_exists()? {
            bail!("unknown update staging was preserved; inspect it before retrying");
        }
    }
    crate::private_storage::private_dir(&stage)?;
    fs::write(stage.join(".limen-update-staging"), b"1\n")?;
    let preparation = (|| -> Result<UpdateIntent> {
        // Hash the installed runtime first, keeping no files; then keep only
        // the update's files that differ from it. Apply writes nothing else.
        control.phase("Reading installed files", 0, false);
        let old = inspect(
            tools,
            &original,
            &stage.join("old"),
            control,
            Keep::HashesOnly,
        )?;
        control.checkpoint("existing runtime inspected")?;
        crate::storage_retention::clear_inspection(&stage.join("old"))?;
        let indexed = match seed_index {
            Some(index) => match replacement_from_index(
                archive,
                index,
                &seed_archive_sha256,
                &old,
                &stage.join("new"),
                &original,
                backup_size,
                control,
            ) {
                Ok(replacement) => Some(replacement),
                Err(error) => {
                    control.check_cancelled()?;
                    // Nothing but staging was written. Unpack the seed instead.
                    control.log(&format!("Seed index not used: {error:#}"));
                    if stage.join("new").try_exists()? {
                        fs::remove_dir_all(stage.join("new"))?;
                    }
                    None
                }
            },
            None => None,
        };
        let replacement = if let Some(replacement) = indexed {
            replacement
        } else {
            crate::storage_capacity::require_available_bytes(
                &original,
                seed_requirement,
                "update Limen",
            )?;
            let seed_store = DiskStore::new(stage.join("seed"))?;
            let seed = match seed_store.prepare_default_disk_with_control(archive, "5", control)? {
                PreparedDisk::Created(path) | PreparedDisk::Existing(path) => path,
            };
            control.phase("Checking the update", 0, false);
            check(tools, &seed, control)?;
            control.phase("Reading the update", 0, false);
            let replacement = inspect(
                tools,
                &seed,
                &stage.join("new"),
                control,
                Keep::ChangedFrom(&old.entries),
            )?;
            crate::storage_retention::clear_seed(&stage.join("seed"))?;
            replacement
        };
        control.checkpoint("replacement payload extracted")?;
        if !replacement
            .entries
            .contains_key("/usr/sbin/limen-runtime-init")
            || !replacement.entries.contains_key("/opt/limen/zink")
        {
            bail!("Runtime-5 seed lacks required runtime update content");
        }
        // Fail unsafe paths/type transitions before publishing intent or writing.
        validate_types(&old.entries, &replacement.entries)?;
        for entry in fs::read_dir(stage.join("new"))? {
            fs::File::open(entry?.path())?.sync_all()?;
        }
        fs::File::open(stage.join("new"))?.sync_all()?;
        control.checkpoint("replacement payload synced")?;
        let metadata = fs::metadata(&original)?;
        control.phase("Preparing changes", 0, false);
        let writes = stage.join("writes.blocks");
        crate::metadata_undo::create_overlay(&writes, metadata.len())?;
        let overlay = crate::metadata_undo::overlay_device(&writes, &original)?;
        apply(
            tools,
            &overlay,
            &stage.join("new"),
            &old,
            &replacement,
            control,
        )?;
        control.checkpoint("runtime block writes staged")?;
        control.phase("Checking prepared changes", 0, false);
        let verified = inspect(
            tools,
            &overlay,
            &stage.join("verified"),
            control,
            Keep::HashesOnly,
        )?;
        verify_replacement(&replacement.entries, &verified.entries)?;
        verify_owners(&replacement.owners, &verified.owners)?;
        crate::storage_retention::clear_inspection(&stage.join("verified"))?;
        control.checkpoint("staged block payload verified")?;
        control.phase("Saving a recovery point", 0, false);
        let preimage = stage.join("before.blocks");
        let changed_bytes =
            crate::metadata_undo::seal_blocks(&writes, &preimage, &original, control)?;
        crate::storage_capacity::require_available_bytes(
            &original,
            changed_bytes + backup_size + STAGING_FLOOR_BYTES,
            "finish updating Limen",
        )?;
        control.log(&format!("Update write set: {changed_bytes} bytes; before-images: {} bytes; staged writes: {} bytes", fs::metadata(&preimage)?.len(), fs::metadata(&writes)?.len()));
        control.checkpoint("update block journals synced")?;
        let metadata_sha256 = digest(&preimage, control)?;
        let writes_sha256 = Some(digest(&writes, control)?);
        let intent = UpdateIntent {
            format_version: 2,
            disk: original.clone(),
            device: metadata.dev(),
            inode: metadata.ino(),
            seed_archive_sha256,
            metadata_sha256,
            writes_sha256,
            zero_metadata: Vec::new(),
            original: old.entries,
            replacement: replacement.entries,
            original_owners: old.owners,
            replacement_owners: replacement.owners,
        };
        crate::machine_storage::ensure_update_backup(
            disks,
            &original,
            lease.prepare_child_inheritance()?,
        )?;
        control.checkpoint("optional backup prepared")?;
        // Quarantine is durable before intent publication. No VMM can boot
        // between a crash and resume and make the metadata snapshot stale.
        lease.activate_mutable()?;
        control.checkpoint("quarantine armed before intent")?;
        write_json(&stage.join("intent.json"), &intent)?;
        control.checkpoint("update intent published")?;
        Ok(intent)
    })();
    let intent = match preparation {
        Ok(intent) => intent,
        Err(error) => {
            if !has_pending_update(disks) {
                // Only host staging/marker writes occurred; the disk itself
                // hasn't been opened by a writer and is still the checked old runtime.
                crate::storage_retention::abandoned_update(&stage)?;
                lease.finish_clean()?;
            }
            return Err(error);
        }
    };
    complete_update(
        disks,
        tools,
        control,
        &intent,
        UpdateLease::New(lease),
        false,
    )?;
    Ok(PreparedDisk::Existing(original))
}

fn validate_types(old: &BTreeMap<String, Entry>, new: &BTreeMap<String, Entry>) -> Result<()> {
    for (name, entry) in new {
        if !owned(name) && *entry != Entry::Directory {
            bail!("unowned runtime path {name}");
        }
        quote(Path::new(name))?;
        if old.get(name).is_some_and(|previous| {
            matches!(previous, Entry::Directory) != matches!(entry, Entry::Directory)
        }) {
            bail!("runtime inode type changed at {name}; migration requires inspection");
        }
    }
    Ok(())
}

fn verify_replacement(
    replacement: &BTreeMap<String, Entry>,
    verified: &BTreeMap<String, Entry>,
) -> Result<()> {
    if replacement
        .iter()
        .any(|(name, entry)| verified.get(name) != Some(entry))
        || verified
            .keys()
            .any(|name| owned(name) && !replacement.contains_key(name))
    {
        bail!("installed runtime files differ from the saved update payload");
    }
    Ok(())
}

/// Every owned path must end up with the seed's owner. Scaffolding outside
/// the ownership policy belongs to the player's disk and isn't compared.
fn verify_owners(
    replacement: &BTreeMap<String, Owner>,
    verified: &BTreeMap<String, Owner>,
) -> Result<()> {
    if replacement.is_empty() {
        return Ok(());
    }
    if let Some((name, owner)) = replacement
        .iter()
        .filter(|(name, _)| owned(name))
        .find(|(name, owner)| verified.get(*name) != Some(*owner))
    {
        bail!(
            "installed runtime ownership differs at {name}: expected {}:{}, found {}",
            owner.uid,
            owner.gid,
            verified.get(name).map_or_else(
                || "nothing".to_owned(),
                |have| format!("{}:{}", have.uid, have.gid)
            )
        );
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn complete_update(
    disks: &DiskStore,
    tools: &MigrationTools,
    control: &SetupControl,
    intent: &UpdateIntent,
    mut lease: UpdateLease,
    restore_metadata: bool,
) -> Result<()> {
    let stage = journal_dir(disks);
    let disk = &intent.disk;
    lease.validate()?;
    let blocks = intent.format_version == 2;
    let preimage = stage.join(if blocks {
        "before.blocks"
    } else {
        "metadata.qcow2"
    });
    let writes = stage.join("writes.blocks");
    for path in std::iter::once(&preimage).chain(blocks.then_some(&writes)) {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            bail!("unsafe interrupted update block journal");
        }
    }
    if digest(&preimage, control)? != intent.metadata_sha256 {
        bail!("saved filesystem metadata failed verification");
    }
    let changed_bytes = if blocks {
        if Some(digest(&writes, control)?) != intent.writes_sha256 {
            bail!("saved runtime block writes failed verification");
        }
        crate::metadata_undo::validate_block_pair(&preimage, &writes, fs::metadata(disk)?.len())?
    } else {
        crate::metadata_undo::validate(&preimage, fs::metadata(disk)?.len())?;
        crate::metadata_undo::LEGACY_LIMIT
    };
    // Check all saved files before any write, including on restart. This
    // compares only runtime bytes, never the complete machine disk.
    for (name, entry) in &intent.replacement {
        if !owned(name) && *entry != Entry::Directory {
            bail!("unowned journal path");
        }
        quote(Path::new(name))?;
        // Only changed files were saved; unchanged ones are never rewritten.
        if intent.original.get(name) == Some(entry) {
            continue;
        }
        if let Entry::File { sha256, .. } = entry
            && digest(&payload(&stage.join("new"), name), control)? != *sha256
        {
            bail!("saved update payload failed verification at {name}");
        }
    }
    crate::storage_capacity::require_available_bytes(
        disk,
        changed_bytes + STAGING_FLOOR_BYTES,
        "finish the interrupted update",
    )?;
    control.checkpoint("saved payload checked")?;
    lease.activate()?;
    control.checkpoint("disk mutation armed")?;
    if restore_metadata {
        control.phase("Undoing an interrupted update", 0, false);
        if blocks {
            crate::metadata_undo::replay_blocks(&preimage, disk, control)?;
        } else {
            crate::metadata_undo::restore(&preimage, disk, &intent.zero_metadata, control)?;
        }
    }
    if restore_metadata {
        check(tools, disk, control)?;
    }
    control.checkpoint("resume filesystem checked")?;
    for name in ["current", "verified"] {
        let path = stage.join(name);
        if path.try_exists()? {
            crate::storage_retention::clear_inspection(&path)?;
        }
    }
    // Old runtime contents may already have been overwritten. Their saved
    // manifest, together with restored directory/allocator metadata, decides
    // replacements. Unchanged files were never freed or overwritten.
    validate_types(&intent.original, &intent.replacement)?;
    control.checkpoint("current runtime inspected")?;
    if blocks {
        control.phase("Installing the update", changed_bytes, true);
        crate::metadata_undo::replay_blocks(&writes, disk, control)?;
        control.advance(changed_bytes);
    } else {
        apply(
            tools,
            disk,
            &stage.join("new"),
            &Inspection {
                entries: intent.original.clone(),
                owners: intent.original_owners.clone(),
            },
            &Inspection {
                entries: intent.replacement.clone(),
                owners: intent.replacement_owners.clone(),
            },
            control,
        )?;
    }
    fs::File::open(disk)?.sync_all()?;
    control.checkpoint("runtime writes synced")?;
    control.phase("Checking the updated disk", 0, false);
    check(tools, disk, control)?;
    control.checkpoint("updated filesystem checked")?;
    control.phase("Verifying installed files", 0, false);
    let verified = inspect(
        tools,
        disk,
        &stage.join("verified"),
        control,
        Keep::HashesOnly,
    )?;
    verify_replacement(&intent.replacement, &verified.entries)?;
    verify_owners(&intent.replacement_owners, &verified.owners)?;
    lease.validate()?;
    control.checkpoint("installed payload verified")?;
    control.phase("Finishing up", 1, false);
    disks.record_in_place_runtime5(disk, &intent.seed_archive_sha256)?;
    control.checkpoint("machine metadata published")?;
    // Remove intent before making the disk bootable. A crash during final
    // cleanup leaves a fully checked updated disk quarantined for Check Disk,
    // never a stale metadata preimage beside a disk that could have been booted.
    lease.finish(|| {
        fs::remove_file(stage.join("intent.json"))?;
        fs::File::open(&stage)?.sync_all()?;
        crate::storage_retention::abandoned_update(&stage)?;
        fs::File::open(disk.parent().context("disk has no parent")?)?.sync_all()?;
        Ok(())
    })?;
    control.checkpoint("update committed")?;
    control.advance(1);
    control.log("Runtime update completed in place");
    Ok(())
}

pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path.parent().context("record has no directory")?;
    let mut file = NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    // A disk without the codec packages lacks these paths.
    const CODEC_FILES: &[&str] = &[
        "usr/lib/aarch64-linux-gnu/gstreamer-1.0/libgstlibav.so",
        "usr/lib/aarch64-linux-gnu/gstreamer-1.0/libgstvideoparsersbad.so",
        "usr/lib/aarch64-linux-gnu/gstreamer1.0/gstreamer-1.0/gst-plugin-scanner",
        "usr/lib/aarch64-linux-gnu/libgstreamer-1.0.so.0.2602.0",
        "usr/lib/aarch64-linux-gnu/libgstbase-1.0.so.0.2602.0",
        "usr/lib/aarch64-linux-gnu/libgstvideo-1.0.so.0.2602.0",
        "usr/lib/aarch64-linux-gnu/libavcodec.so.61.19.101",
        "usr/lib/aarch64-linux-gnu/libavformat.so.61.7.103",
        "usr/lib/aarch64-linux-gnu/libavfilter.so.10.5.100",
        "usr/lib/aarch64-linux-gnu/libswresample.so.5.3.100",
        "usr/lib/aarch64-linux-gnu/liborc-0.4.so.0.41.0",
    ];
    // A seed can contain factory Steam state. It must never replace the
    // player's library, credentials, game files, prefixes or local saves.
    const PLAYER_FILES: &[&str] = &[
        "home/limen/.local/share/Steam/config/loginusers.vdf",
        "home/limen/.local/share/Steam/steamapps/libraryfolders.vdf",
        "home/limen/.local/share/Steam/steamapps/appmanifest_230410.acf",
        "home/limen/.local/share/Steam/steamapps/common/Warframe/game.dat",
        "home/limen/.local/share/Steam/steamapps/compatdata/230410/pfx/user.reg",
        "home/limen/.local/share/Steam/userdata/123/230410/remote/save.dat",
        "var/lib/limen/steam/steamapps/appmanifest_570.acf",
    ];
    #[test]
    #[allow(clippy::too_many_lines)] // Complete interruption scenario, with fresh filesystems per checkpoint.
    fn every_update_checkpoint_resumes_in_place_and_preserves_user_data() {
        let runtime = std::env::var_os("LIMEN_TEST_EXT4_RUNTIME").map_or_else(
            || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../build/runtime/ext4-tools"),
            PathBuf::from,
        );
        let bin = runtime.join("dev-bin");
        if !runtime.join("bin/e2image").exists() || !bin.join("mke2fs").exists() {
            eprintln!(
                "pinned real-ext4 interruption fixture unavailable; run scripts/build-ext4-tools-host"
            );
            return;
        }
        let tools = MigrationTools {
            debugfs: bin.join("debugfs"),
            e2fsck: runtime.join("bin/e2fsck"),
        };
        let mut completed = false;
        for fail_at in 0..100 {
            let work = tempfile::tempdir().unwrap();
            let disks = DiskStore::new(work.path().join("support")).unwrap();
            let disk = disks.default_disk_path();
            fs::create_dir_all(disk.parent().unwrap()).unwrap();
            let seed = work.path().join("runtime-root.ext4");
            for (path, version) in [(&disk, "old"), (&seed, "new")] {
                let tree = work.path().join(version);
                for name in ["opt/limen/zink", "usr/sbin", "home"] {
                    fs::create_dir_all(tree.join(name)).unwrap();
                }
                fs::write(tree.join("opt/limen/zink/driver"), version).unwrap();
                fs::write(tree.join("usr/sbin/limen-runtime-init"), version).unwrap();
                fs::write(tree.join("home/save"), b"user game save").unwrap();
                for name in PLAYER_FILES {
                    let file = tree.join(name);
                    fs::create_dir_all(file.parent().unwrap()).unwrap();
                    fs::write(file, version).unwrap();
                }
                // Refresh must add the missing codecs, not merely verify the
                // /opt payload it already knows about. Keep unrelated system
                // and package state different in the seed to catch overreach.
                for name in ["var/lib/dpkg/status", "usr/lib/player-library.so"] {
                    let file = tree.join(name);
                    fs::create_dir_all(file.parent().unwrap()).unwrap();
                    fs::write(file, version).unwrap();
                }
                if version == "new" {
                    for name in CODEC_FILES {
                        let file = tree.join(name);
                        fs::create_dir_all(file.parent().unwrap()).unwrap();
                        fs::write(file, b"codec payload").unwrap();
                    }
                    std::os::unix::fs::symlink(
                        "libavcodec.so.61.19.101",
                        tree.join("usr/lib/aarch64-linux-gnu/libavcodec.so.61"),
                    )
                    .unwrap();
                }
                if version == "old" {
                    fs::create_dir_all(tree.join("opt/limen/dropped")).unwrap();
                    fs::write(tree.join("opt/limen/dropped/file"), b"removed").unwrap();
                }
                fs::File::create(path)
                    .unwrap()
                    .set_len(16 * 1024 * 1024)
                    .unwrap();
                assert!(
                    Command::new(bin.join("mke2fs"))
                        .args(["-q", "-F", "-t", "ext4", "-b", "4096", "-d"])
                        .arg(&tree)
                        .arg(path)
                        .output()
                        .unwrap()
                        .status
                        .success()
                );
            }
            fs::write(
                disks.default_machine_record_path(),
                b"{\"format_version\":1,\"source_runtime_version\":\"5\"}",
            )
            .unwrap();
            let archive = work.path().join("seed.tar");
            assert!(
                Command::new("/usr/bin/tar")
                    .args(["-cf"])
                    .arg(&archive)
                    .arg("-C")
                    .arg(work.path())
                    .arg("runtime-root.ext4")
                    .status()
                    .unwrap()
                    .success()
            );
            let hash = digest(&archive, &SetupControl::default()).unwrap();
            let inode = fs::metadata(&disk).unwrap().ino();
            let before = digest(&disk, &SetupControl::default()).unwrap();
            let outcome = refresh_5(
                &disks,
                &archive,
                &hash,
                &tools,
                &SetupControl::fail_at_checkpoint(fail_at),
            );
            if let Err(error) = &outcome {
                assert!(
                    format!("{error:#}").contains("injected interruption"),
                    "checkpoint {fail_at}: {error:#}"
                );
                if !has_pending_update(&disks) && disks.recorded_seed_sha256().unwrap().is_none() {
                    assert_eq!(digest(&disk, &SetupControl::default()).unwrap(), before);
                }
                if has_pending_update(&disks) {
                    // Host remounts may change st_dev without replacing the file.
                    let path = journal_dir(&disks).join("intent.json");
                    let mut intent: UpdateIntent =
                        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                    intent.device = intent.device.wrapping_add(1);
                    write_json(&path, &intent).unwrap();
                }
                refresh_5(&disks, &archive, &hash, &tools, &SetupControl::default()).unwrap();
            }
            assert_eq!(disk, disks.default_disk_path());
            assert_eq!(inode, fs::metadata(&disk).unwrap().ino());
            assert_eq!(disk_reuse_state(&disk).unwrap(), DiskReuseState::Reusable);
            assert!(!has_pending_update(&disks));
            assert!(!journal_dir(&disks).exists());
            let tree = work.path().join("verified-user");
            fs::create_dir_all(&tree).unwrap();
            let out = inspect_batch(
                &tools,
                &disk,
                &[concat!("cat /", "home/save").into()],
                &tree,
                &SetupControl::default(),
            )
            .unwrap();
            assert_eq!(out[0].trim(), "user game save");
            let commands: Vec<_> = PLAYER_FILES
                .iter()
                .map(|name| format!("cat /{name}"))
                .collect();
            let out =
                inspect_batch(&tools, &disk, &commands, &tree, &SetupControl::default()).unwrap();
            assert_eq!(out.len(), PLAYER_FILES.len());
            for (name, bytes) in PLAYER_FILES.iter().zip(&out) {
                assert_eq!(bytes.trim(), "old", "player state replaced: {name}");
            }
            let out = inspect_batch(
                &tools,
                &disk,
                &["cat /opt/limen/zink/driver".into()],
                &tree,
                &SetupControl::default(),
            )
            .unwrap();
            assert_eq!(out[0].trim(), "new");
            let mut commands: Vec<_> = CODEC_FILES
                .iter()
                .map(|name| format!("cat /{name}"))
                .collect();
            commands.extend([
                "stat /usr/lib/aarch64-linux-gnu/libavcodec.so.61".into(),
                "cat /var/lib/dpkg/status".into(),
                "cat /usr/lib/player-library.so".into(),
            ]);
            let out =
                inspect_batch(&tools, &disk, &commands, &tree, &SetupControl::default()).unwrap();
            for bytes in &out[..CODEC_FILES.len()] {
                assert_eq!(bytes.trim(), "codec payload");
            }
            assert!(out[CODEC_FILES.len()].contains("libavcodec.so.61.19.101"));
            assert_eq!(out[CODEC_FILES.len() + 1].trim(), "old");
            assert_eq!(out[CODEC_FILES.len() + 2].trim(), "old");
            if outcome.is_ok() {
                assert!(fail_at > 20);
                completed = true;
                break;
            }
        }
        assert!(completed, "all interruption checkpoints must be exercised");
    }

    #[test]
    fn desktop_files_installed_by_the_runtime_builder_reach_existing_disks() {
        // Each of these regressed on refreshed disks while fresh disks had it.
        let builder = include_str!("../../../scripts/build-runtime-guest");
        for path in [
            "/usr/bin/labwc",
            "/usr/share/applications/limen-apps.desktop",
            "/usr/local/share/icons",
        ] {
            assert!(ROOTS.contains(&path), "{path}");
        }
        // The app_id icon aliases must land under an owned, unindexed root.
        assert!(
            builder.contains("\"$stage/usr/local/share/icons/hicolor/scalable/apps/$app_id.svg\"")
        );
    }

    #[test]
    fn streamed_hash_covers_empty_small_and_multiple_buffer_files() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join("payload");
        for size in [0, 1, 4096, 1024 * 1024 + 17] {
            let mut bytes = vec![0x41; size];
            if let Some(last) = bytes.last_mut() {
                *last = 0x7f;
            }
            fs::write(&path, &bytes).unwrap();
            assert_eq!(
                digest(&path, &SetupControl::default()).unwrap(),
                format!("{:x}", Sha256::digest(&bytes))
            );
        }
    }
    fn inode_of(tools: &MigrationTools, disk: &Path, path: &str) -> u64 {
        let output = Command::new(&tools.debugfs)
            .args(["-R", &format!("stat {path}")])
            .arg(disk)
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout)
            .split("Inode:")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .unwrap()
            .parse()
            .unwrap()
    }

    fn inspect_kept(
        tools: &MigrationTools,
        disk: &Path,
        tree: &Path,
        control: &SetupControl,
    ) -> Inspection {
        inspect(tools, disk, tree, control, Keep::Payload).unwrap()
    }

    #[test]
    fn refresh_repairs_ownership_without_rewriting_unchanged_files() {
        let bin = Path::new("/opt/homebrew/opt/e2fsprogs/sbin");
        if !bin.join("mke2fs").exists() {
            return;
        }
        let work = tempfile::tempdir().unwrap();
        let disk = work.path().join("fixture.ext4");
        fs::File::create(&disk)
            .unwrap()
            .set_len(16 * 1024 * 1024)
            .unwrap();
        assert!(
            Command::new(bin.join("mke2fs"))
                .args(["-q", "-t", "ext4", "-F"])
                .arg(&disk)
                .status()
                .unwrap()
                .success()
        );
        let tools = MigrationTools {
            debugfs: bin.join("debugfs"),
            e2fsck: bin.join("e2fsck"),
        };
        let control = SetupControl::default();
        let content = work.path().join("content");
        fs::write(&content, b"payload").unwrap();
        // A disk sealed by an older builder: the Mac user owns the runtime
        // payload, and a path outside the ownership policy shares that owner.
        let owned_file = "/opt/limen/zink";
        let kept = concat!("/", "home/keep");
        write_batch(
            &tools,
            &disk,
            work.path(),
            &format!(
                "mkdir /opt\nmkdir /opt/limen\nwrite {content} {owned_file}\nmkdir /home\nwrite {content} {kept}\n\
                 set_inode_field {owned_file} uid 501\nset_inode_field {owned_file} gid 20\n\
                 set_inode_field /opt/limen uid 501\nset_inode_field {kept} uid 501\n",
                content = content.display()
            ),
            &control,
        )
        .unwrap();

        let stale = inspect_kept(&tools, &disk, &work.path().join("old"), &control);
        assert_eq!(stale.owners[owned_file], Owner { uid: 501, gid: 20 });
        let inode_before = inode_of(&tools, &disk, owned_file);

        // The seed has the same bytes and mode, and the correct owner.
        let mut seed = stale.clone();
        for name in [owned_file, "/opt/limen", kept] {
            seed.owners
                .insert(name.to_owned(), Owner { uid: 0, gid: 0 });
        }
        let changed = apply(
            &tools,
            &disk,
            &work.path().join("old"),
            &stale,
            &seed,
            &control,
        )
        .unwrap();

        assert!(changed.contains(&owned_file.to_owned()));
        let repaired = inspect_kept(&tools, &disk, &work.path().join("new"), &control);
        assert_eq!(repaired.owners[owned_file], Owner { uid: 0, gid: 0 });
        assert_eq!(repaired.owners["/opt/limen"], Owner { uid: 0, gid: 0 });
        // Unchanged content keeps its inode: ownership alone must never cause
        // a remove-and-rewrite.
        assert_eq!(inode_of(&tools, &disk, owned_file), inode_before);
        assert_eq!(repaired.entries[owned_file], stale.entries[owned_file]);
        // A path the ownership policy doesn't own is never rechowned.
        assert!(!changed.contains(&kept.to_owned()));
        let output = Command::new(&tools.debugfs)
            .args(["-R", &format!("stat {kept}")])
            .arg(&disk)
            .output()
            .unwrap();
        assert_eq!(
            owner_of(
                &debugfs::parse_stat(&String::from_utf8_lossy(&output.stdout))
                    .unwrap()
                    .unwrap()
            ),
            Owner { uid: 501, gid: 0 }
        );
        // A seed inspected before owners were recorded disables the pass.
        let blind = Inspection {
            entries: seed.entries.clone(),
            owners: BTreeMap::new(),
        };
        assert!(
            apply(
                &tools,
                &disk,
                &work.path().join("old"),
                &repaired,
                &blind,
                &control
            )
            .unwrap()
            .is_empty()
        );
        assert!(verify_owners(&seed.owners, &repaired.owners).is_ok());
        assert!(verify_owners(&stale.owners, &repaired.owners).is_err());
        assert!(verify_owners(&BTreeMap::new(), &repaired.owners).is_ok());
    }

    #[test]
    #[allow(clippy::too_many_lines)] // One fixture covers drops, case renames and type swaps.
    fn refresh_removes_dropped_inodes_and_case_rename_without_host_collisions() {
        let bin = Path::new("/opt/homebrew/opt/e2fsprogs/sbin");
        if !bin.join("mke2fs").exists() {
            return;
        }
        let work = tempfile::tempdir().unwrap();
        let disk = work.path().join("fixture.ext4");
        fs::File::create(&disk)
            .unwrap()
            .set_len(16 * 1024 * 1024)
            .unwrap();
        assert!(
            Command::new(bin.join("mke2fs"))
                .args(["-q", "-t", "ext4", "-F"])
                .arg(&disk)
                .status()
                .unwrap()
                .success()
        );
        let tools = MigrationTools {
            debugfs: bin.join("debugfs"),
            e2fsck: bin.join("e2fsck"),
        };
        let control = SetupControl::default();
        let content = work.path().join("content");
        fs::write(&content, b"payload").unwrap();
        let commands = work.path().join("commands");
        fs::write(&commands, format!(concat!("mkdir /opt\nmkdir /opt/limen\nmkdir /opt/limen/DriverStore\nmkdir /opt/limen/driverstore\nwrite {} /opt/limen/DriverStore/old\nwrite {} /opt/limen/driverstore/current\nsymlink /opt/limen/dropped-link /", "home/user\nmkdir /home\nwrite {} /", "home/keep\nwrite {} /opt/limen/to-link\nsymlink /opt/limen/to-file /opt/limen/driverstore/current\n"), content.display(), content.display(), content.display(), content.display())).unwrap();
        assert!(
            Command::new(&tools.debugfs)
                .args(["-w", "-f"])
                .arg(&commands)
                .arg(&disk)
                .output()
                .unwrap()
                .status
                .success()
        );
        let old_tree = work.path().join("old");
        write_batch(
            &tools,
            &disk,
            work.path(),
            &format!("symlink /opt/limen/long-link /home/{}\n", "x".repeat(100)),
            &control,
        )
        .unwrap();
        let old = inspect_kept(&tools, &disk, &old_tree, &control);
        assert!(old.entries.contains_key("/opt/limen/DriverStore/old"));
        assert!(old.entries.contains_key("/opt/limen/driverstore/current"));
        let mut new = old.clone();
        new.entries
            .retain(|name, _| !name.contains("DriverStore") && !name.ends_with("dropped-link"));
        new.owners
            .retain(|name, _| !name.contains("DriverStore") && !name.ends_with("dropped-link"));
        // A true case-only rename also creates a destination that didn't
        // exist in the original image (and a new file payload).
        let renamed = "/opt/limen/driverstore/Renamed";
        let target = "/opt/limen/driverstore/renamed";
        write_batch(
            &tools,
            &disk,
            &old_tree,
            &format!(
                "write {} {}\n",
                quote(&content).unwrap(),
                quote(Path::new(renamed)).unwrap()
            ),
            &control,
        )
        .unwrap();
        let old = inspect_kept(&tools, &disk, &work.path().join("before"), &control);
        let renamed_entry = old.entries[renamed].clone();
        fs::copy(
            payload(&work.path().join("before"), renamed),
            payload(&old_tree, target),
        )
        .unwrap();
        new.entries.insert(target.into(), renamed_entry);
        // Releases swap runtime files and symlinks in both directions.
        new.entries.insert(
            "/opt/limen/to-link".into(),
            Entry::Symlink("/opt/limen/driverstore/current".into()),
        );
        new.entries.insert(
            "/opt/limen/to-file".into(),
            old.entries["/opt/limen/driverstore/current"].clone(),
        );
        fs::write(payload(&old_tree, "/opt/limen/to-file"), b"payload").unwrap();
        let changed = apply(&tools, &disk, &old_tree, &old, &new, &control).unwrap();
        assert!(changed.contains(&"/opt/limen/DriverStore".to_owned()));
        let verified = inspect_kept(&tools, &disk, &work.path().join("verified"), &control);
        // A hashes-only pass records the same hashes and keeps no file
        // payloads (long symlink targets are read through tiny dumps).
        let hashed = inspect(
            &tools,
            &disk,
            &work.path().join("hashed"),
            &control,
            Keep::HashesOnly,
        )
        .unwrap();
        assert_eq!(hashed.entries, verified.entries);
        let kept = fs::read_dir(work.path().join("hashed"))
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.metadata().unwrap().len())
            .sum::<u64>();
        assert!(kept <= debugfs::MAX_LINK_BYTES, "{kept} bytes kept");
        assert_eq!(new.entries, verified.entries);
        let output = Command::new(&tools.debugfs)
            .args(["-R", concat!("stat /home", "/keep")])
            .arg(&disk)
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&output.stdout).contains("Inode:"));
        check(&tools, &disk, &control).unwrap();
        write_batch(&tools, &disk, &old_tree, "symlink /usr /home\n", &control).unwrap();
        let error = inspect(
            &tools,
            &disk,
            &work.path().join("unsafe"),
            &control,
            Keep::Payload,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("ancestor isn't a directory: /usr")
        );
    }
    #[test]
    fn ownership_policy_excludes_persistent_state() {
        for name in [
            "/home/limen",
            "/var/lib/limen/proton-prefix",
            "/etc/passwd",
            "/etc/machine-id",
            "/opt/limen-extra/data",
        ] {
            assert!(!owned(name));
        }
        assert!(owned("/opt/limen/proton/proton"));
        assert!(owned("/usr/sbin/limen-runtime-init"));
    }
    #[test]
    fn command_paths_reject_debugfs_injection() {
        for text in ["/file\nrm /home", "/a\"b", "/a\\b"] {
            assert!(quote(Path::new(text)).is_err());
        }
        assert_eq!(quote(Path::new("/with space")).unwrap(), "\"/with space\"");
    }
    #[test]
    fn refresh_progress_hides_internal_versions() {
        let text = SetupProgress::MigratingMachine {
            source: 5,
            target: 5,
        }
        .message();
        assert_eq!(text, "Updating Limen…");
    }
}
