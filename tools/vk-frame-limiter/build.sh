#!/bin/sh
# Build just the guest layer, never a disk or runtime package. Same immutable
# AArch64 steamrt4 SDK as Proton; its Vulkan headers and libc are pinned too.
set -eu
project_dir=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
. "$project_dir/scripts/lib/ensure-pinned-container-image"
output=${1:-$project_dir/build/runtime/vk-frame-limiter}
mkdir -p "$output"
output=$(CDPATH= cd -- "$output" && pwd)
sdk=registry.gitlab.steamos.cloud/proton/steamrt4/sdk/arm64-llvm@sha256:99db33ac7a587feb12e91150787b5e7ca5380d5506ae019574b44d3c7b611f7a
ensure_pinned_container_image "$sdk"
docker run --rm --platform linux/arm64 --network none --cpus 2 --memory 1g --ulimit core=0 \
    --env SOURCE_DATE_EPOCH=1788504814 \
    --volume "$project_dir/tools/vk-frame-limiter:/source:ro" --volume "$output:/out" \
    --volume "$project_dir/tools/tests/msc_capture_cpu_icd.cpp:/cpu-icd.cpp:ro" \
    "$sdk" sh -eu -c '
        cc -std=c11 -O2 -Wall -Wextra -Werror /source/pacer-test.c -o /out/pacer-test
        /out/pacer-test
        cc -std=c11 -O2 -Wall -Wextra -Werror /source/layer-test.c -pthread -o /out/layer-test
        timeout 20 /out/layer-test
        cc -std=c11 -O2 -Wall -Wextra -Werror -shared -fPIC -fvisibility=hidden \
            -ffile-prefix-map=/source=/usr/src/limen-frame-limiter -Wl,-Bsymbolic \
            -Wl,--build-id=sha1 /source/layer.c -pthread -o /out/libVkLayer_LIMEN_frame_limiter.so
        readelf -h /out/libVkLayer_LIMEN_frame_limiter.so | grep "Machine:.*AArch64"
        readelf -d /out/libVkLayer_LIMEN_frame_limiter.so | grep NEEDED
        cp /usr/share/doc/libvulkan-dev/copyright /out/Vulkan-Headers.copyright
        dpkg-query -W libc6 libvulkan-dev gcc > /out/toolchain.lock
        cc -std=c11 -O2 -Wall -Wextra -Werror /source/live-gl.c -lGL -lX11 -o /out/live-gl
        cc -std=c11 -O2 -Wall -Wextra -Werror /source/loader-test.c -lvulkan -o /out/loader-test
        c++ -std=c++14 -O2 -shared -fPIC -Wl,-Bsymbolic /cpu-icd.cpp -o /out/cpu-icd.so
        printf "{\"file_format_version\":\"1.0.0\",\"ICD\":{\"library_path\":\"/out/cpu-icd.so\",\"api_version\":\"1.3.0\"}}\n" > /out/cpu-icd.json
        mkdir -p /out/loader-layers
        cp /source/VkLayer_LIMEN_frame_limiter.json /out/loader-layers/
        ln -sf ../libVkLayer_LIMEN_frame_limiter.so /out/loader-layers/
        export VK_DRIVER_FILES=/out/cpu-icd.json VK_ADD_IMPLICIT_LAYER_PATH=/out/loader-layers
        export LIMEN_VK_FRAME_RATE=60 VK_LOADER_DEBUG=layer,driver
        unset LIMEN_FRAME_LIMITER_ENABLE
        timeout 20 /out/loader-test > /out/loader-desktop.log 2>&1
        ! grep -q LIMEN_FRAME_LIMITER: /out/loader-desktop.log
        export LIMEN_FRAME_LIMITER_ENABLE=1
        timeout 20 /out/loader-test > /out/loader-native.log 2>&1
        grep "LIMEN_FRAME_LIMITER:engine=vulkan:hz=60" /out/loader-native.log
        for engine in DXVK vkd3d-proton; do
            LIMEN_TEST_ENGINE=$engine timeout 20 /out/loader-test > /out/loader-$engine.log 2>&1
            grep "LIMEN_FRAME_LIMITER:engine=translator:mode=bypass" /out/loader-$engine.log
        done
        LIMEN_FRAME_LIMITER_DXVK=1 LIMEN_TEST_ENGINE=DXVK \
            timeout 20 /out/loader-test > /out/loader-DXVK-opt-in.log 2>&1
        grep "LIMEN_FRAME_LIMITER:engine=dxvk:hz=60" /out/loader-DXVK-opt-in.log
    '
cp "$project_dir/tools/vk-frame-limiter/VkLayer_LIMEN_frame_limiter.json" "$output/"
cp "$project_dir/tools/vk-frame-limiter/frame-rate-env" "$output/"
cp "$project_dir/LICENSE-MIT" "$output/"
printf 'sdk=%s\n' "$sdk" > "$output/build.lock"
(cd "$project_dir" && shasum -a 256 tools/vk-frame-limiter/* LICENSE-MIT) >> "$output/build.lock"
(cd "$output" && shasum -a 256 libVkLayer_LIMEN_frame_limiter.so \
    VkLayer_LIMEN_frame_limiter.json frame-rate-env LICENSE-MIT \
    Vulkan-Headers.copyright toolchain.lock build.lock) > "$output/artifacts.sha256"
