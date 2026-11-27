# Pinned upstream workloads

`upstream_workloads.json` pins four independent benchmark sources. `import_upstream.py` fetches their exact commits into `build/upstream/gfxsuite`, verifies the commits and tracked source state, and records tree IDs, commit dates, license-file hashes and dependency pins. It does not run measurements. Builds use at most four jobs and retain a receipt containing the command lines and executable hash. Existing differently pinned checkouts are rejected rather than reset. Tracked source changes are accepted only when their complete Git diff exactly matches the hash-pinned build patch declared in the manifest; staged changes are rejected.

Sources were checked on **2026-11-24**. The imports retain complete upstream license notices. The benchmark source is kept outside the repository's tracked source tree; no copied benchmark implementation is relicensed as gfxsuite.

| Project | Pin | Purpose | License |
|---|---|---|---|
| [vkoverhead](https://github.com/zmike/vkoverhead/tree/c61ea2a1a4e7012f7b7320be96a7859bc881a597) | `c61ea2a1a4e7012f7b7320be96a7859bc881a597` (2026-10-23) | Vulkan CPU draw, descriptor and submit overhead | MIT |
| [Piglit](https://gitlab.freedesktop.org/mesa/piglit/-/tree/fb2884b0835a25a1bd53f1163858c653d8b1c06d) | `fb2884b0835a25a1bd53f1163858c653d8b1c06d` (2026-11-23) | `drawoverhead`, through guest Zink | MIT for `tests/perf/drawoverhead.c`; retain other file notices |
| [vkmark](https://github.com/vkmark/vkmark/tree/83a128d65b1adddfacb4fa2e555a7e90817a7266) | `83a128d65b1adddfacb4fa2e555a7e90817a7266` (2025-09-09) | Vulkan vertex, shading, texture and desktop scenes | LGPL-2.1-or-later, plus asset notices |
| [glmark2](https://github.com/glmark2/glmark2/tree/22c527cb0556f3a1ac4445aaa52cc532760928d5) | `22c527cb0556f3a1ac4445aaa52cc532760928d5` (2025-09-29) | OpenGL scenes through guest Zink | GPL-3.0-or-later, plus asset notices |

vkoverhead's [Mesa wrap](https://github.com/zmike/vkoverhead/blob/c61ea2a1a4e7012f7b7320be96a7859bc881a597/subprojects/mesa.wrap) separately pins Mesa `9444b9c2c5aa90a8167fc88599c941d68d7ae86e`. The importer checks that the checked-out wrap URL and revision exactly match the manifest before importing that dependency. It does not substitute the locally modified driver Mesa tree.

The Darwin `moltenvk-dir` branch in this vkoverhead pin appends to `inc_vk` as an array even though it initializes that variable as a single Meson IncludeDirs object. Meson 1.12 rejects the addition during configuration. The declared build-only patch `upstream-patches/vkoverhead-darwin-build.patch` changes that initialization to a one-element array and defines the same MoltenVK platform macros consistently before Vulkan headers are included. The latter also prevents generated translation units from seeing incomplete platform types. Its SHA-256 is `81b23c9fe7a388d688ecd19e1ffdfa8cfd9c660fd83ac1b98c5a134574955a03`. It changes no workload or shader logic. Fetch applies the patch explicitly; verify and build require its exact full diff. The original configuration error is retained in session evidence.

## Import and verify

From the repository root:

```sh
python3 tools/tests/gfxsuite/import_upstream.py list
python3 tools/tests/gfxsuite/import_upstream.py fetch
python3 tools/tests/gfxsuite/import_upstream.py verify
```

A project name limits an action, for example `fetch vkoverhead`. Fetching is a separate step so a measured run cannot unexpectedly download or rebuild code. Per-project receipts are in `build/upstream/gfxsuite/receipts/`. `--cache-root` selects another cache; all generated checkouts, build outputs and installed scene assets remain under it.

## Build vkoverhead on the host

The pinned source already has a `moltenvk-dir` Meson option. Its Darwin build requires the MoltenVK compatibility headers even when running against another Vulkan implementation. Point it at an SDK directory containing `include/MoltenVK/vk_mvk_moltenvk.h`:

```sh
PATH="$PWD/build/toolchains/kosmickrisp-test/python/bin:$PATH" \
  python3 tools/tests/gfxsuite/import_upstream.py build vkoverhead \
  --meson "$PWD/build/toolchains/kosmickrisp-test/python/bin/meson" \
  --moltenvk-dir build/upstream/moltenvk-utm/MoltenVK --jobs 4
```

The prepared host also has a complete Python/Meson toolchain in `build/toolchains/kosmickrisp-test/python/bin`. Prepend that directory to PATH and pass its `meson` with `--meson` when the default Python lacks Mako or other Mesa generator dependencies. The importer uses `meson` from PATH, or this repository's `build/tools/meson/bin/meson` if available. `--meson /absolute/path/to/meson` overrides it. Meson fallback downloads are disabled. Missing compiler/Python/pkg-config dependencies fail visibly; the importer does not install system packages. The SDK header hashes are retained in the build receipt.

The expected executable is `build/upstream/gfxsuite/build/vkoverhead-c61ea2a1a4e7-darwin/vkoverhead`. The native CLI supports `-list`, `-test ID`, `-duration SECONDS`, `-csv` and `-nocolor`. Listing exits before Vulkan initialization. At this pin, representative IDs are:

| ID | Native case | Metric |
|---:|---|---|
| 0 | `draw` | 1000 operations/s |
| 8 | `draw_rp_begin_end_dynrender` | 1000 operations/s |
| 17 | `draw_vbo_change` | 1000 operations/s |
| 26 | `draw_1ubo_change` | 1000 operations/s |
| 48 | `descriptor_1ubo` | 1000 operations/s |

On Darwin the program opens `libvulkan.1.dylib`; put the intended loader directory in `DYLD_LIBRARY_PATH`, use an explicit absolute `VK_DRIVER_FILES`/`VK_ICD_FILENAMES` manifest, and capture `DYLD_PRINT_LIBRARIES=1` during provenance runs. Preserve both stdout and stderr, the selected driver's library hash, the benchmark binary hash, the environment and the complete CLI. A source pin by itself does not prove which driver was loaded.

Run IDs should be checked against `-list` after a future pin update. Native output contains category-specific units: draw and descriptor rates use thousands of operations per second, while submit cases use operations per second. A percentage is relative to the upstream category's base case. Do not insert these values into gfxsuite's millisecond columns or invert them into GPU frame time. A single smoke run proves that the workload executes; a speed comparison requires repeated alternating runs with warm-up and isolated profiling.

## Linux guest recipes

The other three imports are intended for the established Linux guest route. Print the exact commands without starting a VM or build:

```sh
python3 tools/tests/gfxsuite/import_upstream.py plan piglit vkmark glmark2 --platform linux
```

Inside an existing guest checkout, after importing sources and provisioning normal development dependencies, use `build PROJECT --jobs 4`. Piglit uses CMake/Ninja and builds only the `drawoverhead` target. Its recipe requires Waffle, OpenGL, X11 and Wayland development files. vkmark requires the Vulkan loader/headers, GLM, Assimp, XCB and Wayland development files. glmark2 requires OpenGL/EGL, libpng, libjpeg, X11 and Wayland development files. The scene builds install assets and window-system modules into the selected cache prefix, without a system-wide install.

The supplied vkmark recipe enables XCB and Wayland and disables direct KMS. glmark2 builds `wayland-gl` and `x11-gl`. These are explicit guest display routes; headless or direct-display substitutions change what is measured and need separate result identities. `--platform` can print another OS's plan, but the importer refuses cross-OS execution of a build.

For a short workload, use the native `drawoverhead -test 0 -duration 1 -nocolor`, `vkmark -b vertex:duration=3.0`, or `glmark2-wayland -b build:duration=3.0` arguments shown in the manifest. Preserve the guest image/route, GL/Vulkan renderer, loaded libraries, window-system backend, resolution, presentation mode and scene arguments. For GL cases, explicitly select the existing Zink/Venus route and verify its loaded implementation rather than accepting a fallback renderer. Root orchestration owns VM lifecycle and route selection; this importer does not create or stop a VM.

These programs complement the in-tree suite. CPU overhead rates are not pixel correctness checks, and scene scores do not establish correct rendering. Run the in-tree deterministic validation and inspect scene output when judging a driver change. Record unsupported features and startup/build failures as such, not as zero-throughput benchmark results.

## Validation status

All four source imports, the nested Mesa pin and the importer plan paths were verified on 2026-11-24. An extra tracked source edit was deliberately rejected by verify, then restored; final verification passed. Host vkoverhead compiled successfully with the explicit Meson patch. Its executable SHA-256 is `d29bd5d5d9d8dfbb504e6a154af1942c8944213005002ad1dd3e2d4ff76a49c9`.

KK smoke executions passed for IDs 0 (`draw`), 17 (`draw_vbo_change`) and 26 (`draw_1ubo_change`), using the original baseline driver with its loaded library verified. The pinned MoltenVK library also loaded correctly, but test 0 aborted during eager fragment-pipeline creation: the generated Metal source reported invalid operands between a constant uint pointer and an unsigned integer, followed by `VK_ERROR_INITIALIZATION_FAILED`. No selected test executed and no MVK throughput result is claimed. The logs retain this failure; no benchmark or shader rewrite was used to hide it. These runs establish execution coverage only, because other build/correctness work could run concurrently.

Guest recipes require an actual guest build and run before claiming coverage. The only external source changes are the explicitly pinned Meson include-list and platform-macro corrections above.
