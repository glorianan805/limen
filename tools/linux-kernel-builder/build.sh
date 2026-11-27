#!/bin/sh
set -eu

version=${1:?Linux version is required}
case "$version" in
    ''|*[!0-9.]*)
        printf '%s\n' "unsupported Linux version: $version" >&2
        exit 1
        ;;
esac
page_size=${2:-16k}
case "$page_size" in
    4k|16k) ;;
    *)
        printf '%s\n' "unsupported ARM64 page size: $page_size" >&2
        exit 1
        ;;
esac
archive="/workspace/build/upstream/linux-$version.tar.xz"
source_dir="/build/linux-$version"
build_dir="/build/linux-$version-build-$page_size"
output_dir=${LIMEN_KERNEL_OUTPUT_DIR:-"/workspace/build/boot/linux-$version-$page_size"}
if test -n "${LIMEN_KERNEL_OUTPUT_DIR:-}"; then
    case "$output_dir" in /workspace/build/results/*) ;; *) echo 'diagnostic kernel output must be under build/results' >&2; exit 2 ;; esac
fi
trace=${LIMEN_KERNEL_TRACE:-0}
case "$trace" in 0|1) ;; *) echo 'LIMEN_KERNEL_TRACE must be 0 or 1' >&2; exit 2 ;; esac
compressed_root=${LIMEN_KERNEL_COMPRESSED_ROOT:-0}
case "$compressed_root" in
    0) ;;
    1) test -n "${LIMEN_KERNEL_OUTPUT_DIR:-}" || {
        echo 'Compressed-root experiments require an isolated output directory' >&2; exit 2;
    } ;;
    *) echo 'LIMEN_KERNEL_COMPRESSED_ROOT must be 0 or 1' >&2; exit 2 ;;
esac
virtgpu_patch="/workspace/tools/linux-kernel-builder/virtio-gpu-host-visible-16k.patch"
tso_patch="/workspace/tools/linux-kernel-builder/limen-fixed-tso-prctl.patch"
scanout_patch="/workspace/tools/linux-kernel-builder/limen-scanout-release.patch"
refresh_patch="/workspace/tools/linux-kernel-builder/virtio-gpu-vblank-timer.patch"
refresh_status_patch="/workspace/tools/linux-kernel-builder/virtio-gpu-vblank-status.patch"
idle_poll_patch="/workspace/tools/linux-kernel-builder/limen-arm64-idle-poll.patch"
source_patch_stamp="$source_dir/.limen-virtgpu-patch.sha256"

test -f "$archive"
patch_hash=$(sha256sum "$virtgpu_patch" "$tso_patch" "$scanout_patch" "$refresh_patch" "$refresh_status_patch" "$idle_poll_patch" | sha256sum | awk '{print $1}')
if test -f "$source_dir/Makefile" \
    && { test ! -f "$source_patch_stamp" \
        || test "$(cat "$source_patch_stamp")" != "$patch_hash"; }; then
    rm -rf "$source_dir"
fi
if test ! -f "$source_dir/Makefile"; then
    tar -xJf "$archive" -C /build
fi
virtgpu_source="$source_dir/drivers/gpu/drm/virtio/virtgpu_vram.c"
if ! grep -q LIMEN_HOST_VISIBLE_ALIGNMENT "$virtgpu_source"; then
    patch --directory "$source_dir" --strip 1 \
        < "$virtgpu_patch"
fi
printf '%s\n' "$patch_hash" > "$source_patch_stamp"
if ! grep -q 'limen,always-on-tso-v1' "$source_dir/kernel/sys.c"; then
    patch --directory "$source_dir" --strip 1 < "$tso_patch"
fi
if ! grep -q limen_scanout_release "$source_dir/drivers/gpu/drm/virtio/virtgpu_plane.c"; then
    patch --directory "$source_dir" --strip 1 < "$scanout_patch"
fi
if ! grep -q DRM_CRTC_VBLANK_TIMER_FUNCS "$source_dir/drivers/gpu/drm/virtio/virtgpu_display.c"; then
    patch --directory "$source_dir" --strip 1 --fuzz 0 < "$refresh_patch"
fi
if ! grep -q limen_refresh_status_ops "$source_dir/drivers/gpu/drm/virtio/virtgpu_display.c"; then
    patch --directory "$source_dir" --strip 1 --fuzz 0 < "$refresh_status_patch"
fi
if ! grep -q TIF_POLLING_NRFLAG "$source_dir/arch/arm64/include/asm/thread_info.h"; then
    patch --directory "$source_dir" --strip 1 --fuzz 0 < "$idle_poll_patch"
fi
mkdir -p "$build_dir"

export ARCH=arm64
export KBUILD_BUILD_USER=limen
export KBUILD_BUILD_HOST=linux-arm64-builder
export KBUILD_BUILD_TIMESTAMP='Thu Jan  1 00:00:00 UTC 1970'
export KCFLAGS="-ffile-prefix-map=$source_dir=/usr/src/linux -ffile-prefix-map=$build_dir=/usr/src/linux-build"
export KCONFIG_NOTIMESTAMP=1
export SOURCE_DATE_EPOCH=0

make -C "$source_dir" O="$build_dir" mrproper
make -C "$source_dir" O="$build_dir" defconfig

config="$source_dir/scripts/config --file $build_dir/.config"
if test "$page_size" = 4k; then
    $config --enable ARM64_4K_PAGES
    $config --disable ARM64_16K_PAGES
else
    $config --disable ARM64_4K_PAGES
    $config --enable ARM64_16K_PAGES
fi
$config --disable ARM64_64K_PAGES
$config --enable BLK_DEV_INITRD
$config --enable BINFMT_MISC
$config --enable RD_GZIP
$config --enable DEVTMPFS
$config --enable DEVTMPFS_MOUNT
$config --enable VIRTIO
$config --enable VIRTIO_MMIO
$config --enable VIRTIO_BLK
# All memory-pressure features must be built in: runtime init never loads
# modules. Names verified against the pinned Linux 6.18.52 Kconfig.
memory_features='SWAP ZRAM ZRAM_BACKEND_LZ4 ZRAM_BACKEND_ZSTD ZRAM_DEF_COMP_ZSTD ZRAM_MULTI_COMP ZRAM_WRITEBACK PSI LRU_GEN LRU_GEN_ENABLED'
for feature in $memory_features; do
    $config --enable "$feature"
done
$config --disable PSI_DEFAULT_DISABLED
# Zram is already compressed; zswap would add another compression layer.
$config --disable ZSWAP
$config --enable NTSYNC
$config --enable NET
$config --enable INET
$config --enable NETDEVICES
$config --enable VIRTIO_NET
$config --enable INPUT
$config --enable INPUT_EVDEV
$config --enable INPUT_JOYDEV
$config --enable INPUT_MISC
$config --enable INPUT_UINPUT
$config --enable VIRTIO_INPUT
$config --enable SOUND
$config --enable SND
$config --enable SND_PCM
$config --enable SND_VIRTIO
$config --enable EXT4_FS
if test "$compressed_root" = 1; then
    for feature in EROFS_FS EROFS_FS_ZIP EROFS_FS_ZIP_LZMA EROFS_FS_ZIP_DEFLATE \
        EROFS_FS_ZIP_ZSTD SQUASHFS SQUASHFS_LZ4 SQUASHFS_ZSTD OVERLAY_FS BLK_DEV_LOOP; do
        $config --enable "$feature"
    done
fi
# Shared Mac folders: FUSE over virtio-fs, built in because the guest loads
# no modules.
$config --enable FUSE_FS
$config --enable VIRTIO_FS
$config --enable DRM
$config --enable DRM_VIRTIO_GPU
$config --enable DRM_FBDEV_EMULATION
$config --enable SERIAL_AMBA_PL011
$config --enable SERIAL_AMBA_PL011_CONSOLE
# Precise timer wakes for idle vCPUs, optional poll before halt
# (limen-arm64-idle-poll.patch).
$config --enable CPU_IDLE
$config --enable CPU_IDLE_GOV_HALTPOLL
$config --enable HALTPOLL_CPUIDLE
$config --disable DEBUG_INFO_BTF
if test "$trace" = 1; then
    for feature in FTRACE FUNCTION_TRACER FUNCTION_GRAPH_TRACER DYNAMIC_FTRACE; do
        $config --enable "$feature"
    done
fi

make -C "$source_dir" O="$build_dir" olddefconfig
for feature in $memory_features; do
    grep -qx "CONFIG_${feature}=y" "$build_dir/.config" || {
        printf '%s\n' "required built-in memory feature missing: CONFIG_$feature=y" >&2
        exit 1
    }
done
for feature in ZSWAP PSI_DEFAULT_DISABLED; do
    grep -qx "# CONFIG_${feature} is not set" "$build_dir/.config" || {
        printf '%s\n' "memory feature must be disabled: CONFIG_$feature" >&2
        exit 1
    }
done
for feature in CPU_IDLE_GOV_HALTPOLL HALTPOLL_CPUIDLE ARCH_HAS_CPU_RELAX; do
    grep -qx "CONFIG_${feature}=y" "$build_dir/.config" || {
        printf '%s\n' "required idle-poll feature missing: CONFIG_$feature=y" >&2
        exit 1
    }
done
for feature in INPUT_EVDEV INPUT_JOYDEV INPUT_MISC INPUT_UINPUT; do
    grep -qx "CONFIG_${feature}=y" "$build_dir/.config" || {
        printf '%s\n' "required built-in controller feature missing: CONFIG_$feature=y" >&2
        exit 1
    }
done
make -C "$source_dir" O="$build_dir" -j"${LIMEN_BUILD_JOBS:-8}" Image

mkdir -p "$output_dir"
cp "$build_dir/arch/arm64/boot/Image" "$output_dir/Image"
cp "$build_dir/.config" "$output_dir/config"
chown "${LIMEN_HOST_UID:?}:${LIMEN_HOST_GID:?}" \
    "$output_dir/Image" "$output_dir/config"
