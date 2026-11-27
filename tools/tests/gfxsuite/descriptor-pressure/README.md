# Descriptor pressure with pending independent compute

This bounded diagnostic covers the runtime descriptor-scanning work seen in the Outskirts recording-thread profiles. It is separate from the canonical 50-case suite: it generates a derived C source from the pinned canonical source and leaves `gfxsuite.c`, its shaders, and `run.py` unchanged.

## Workload and controls

Each frame dispatches compute to one storage image, then records repeated indexed depth draws into a separate depth attachment. Both descriptor sets also bind a configurable array of initialized sampled images. Each array entry uses a distinct image, view, and allocation; compute and graphics share these read-only sampled images. The compute output and render attachment have separate allocations.

The extra sampled descriptors are intentionally unused by the unchanged shaders. Increasing their count exercises conservative descriptor classification while keeping shader arithmetic and the draw count fixed. This is a bounded reproducer of scan pressure, not a claim that the images or lifetime of every resource reproduce Outskirts.

The default matrix uses 1 and 16 sampled descriptors per set and 128 draws per frame. Counts are limited to 1–64 descriptors and 1–128 draws. Device sampler, sampled-image, and per-stage resource limits are checked before use; an unsupported count fails explicitly. Every descriptor is initialized, sampled image contents and layouts are established before timing, and both the storage image and depth result are read back after the timed interval.

The runner performs three timing rounds and one separate validation arm for each count and each of KK overlap OFF, KK overlap ON, and MoltenVK: 24 arms by default. Timing uses 750 ms warmup and 300 measured frames per arm. Driver order rotates each round; descriptor-count order reverses in round 2. Per-mode medians and observed ranges are retained. This remains a short diagnostic with no performance acceptance threshold. KK keeps all six Part A runtime modes ON in both OFF and ON arms, so the intended difference is the Part B mode. Timing keeps timestamps, overlap statistics output, and tracing OFF. The separate ON validation arm enables lifecycle statistics and trace output to require an exercised independent candidate path with zero guards. A fallback, missing driver proof, incomplete metadata, or checksum disagreement fails the diagnostic.

The default overall process budget is 55 seconds. Individual processes receive the smaller of 15 seconds and the remaining budget. A timeout is retained as a failed/incomplete diagnostic, with available evidence; it is not converted to a pass. Cold shader compilation may consume that budget. This short matrix does not establish a performance acceptance result.

## Generate and compile

Run from the repository root on the M5 macOS host. These dated paths point to the exact final A+B driver and unchanged suite shaders used by this investigation.

```sh
PRESSURE_ROOT="$PWD"
PRESSURE_OUT="$PRESSURE_ROOT/build/results/kk-descriptor-pressure-20261124"
PRESSURE_DRIVER="$PRESSURE_ROOT/build/results/kk-overlap-20261124-agent/combined/driver"

python3 tools/tests/gfxsuite/descriptor-pressure/generate.py --out "$PRESSURE_OUT"

python3 tools/tests/gfxsuite/descriptor-pressure/build.py \
  --out "$PRESSURE_OUT" --driver "$PRESSURE_DRIVER" \
  --headers "$PRESSURE_ROOT/build/results/kk-suite-20261124/driver/loader"
```

The generator rejects a different canonical source hash or an unexpected replacement count. `source-receipt.json` records the input, generator, output, and each anchored source transformation. The CPU-only build helper uses `cc -arch arm64 -O2 -Wall -Wextra -Werror -Wno-missing-field-initializers`, retains compiler stdout/stderr, and writes `build-receipt.json` binding the source, generation receipt, generator, loader, compiler command, and resulting binary hashes. It rejects inputs changed during compilation. The runner validates those bindings before any GPU process starts.

## Run in a reserved GPU slot

Do not run this while the VM/game performance or correctness harness owns the GPU.

```sh
python3 tools/tests/gfxsuite/descriptor-pressure/run.py \
  --binary "$PRESSURE_OUT/descriptor-pressure" \
  --spv "$PRESSURE_ROOT/build/results/gfxsuite-20261124-integration/spv" \
  --kk "$PRESSURE_DRIVER" \
  --mvk "$PRESSURE_ROOT/build/runtime/moltenvk/libMoltenVK.dylib" \
  --out "$PRESSURE_OUT/matrix" \
  --descriptors 1,16 --draws 128 --frames 300 --rounds 3 --warmup-ms 750 \
  --budget-seconds 55
```

Use a new output directory for each run. Add `--save-readbacks` to preserve validation pixels; hashes are always recorded. A successful run reports `passed: true` in `summary.json`; review the complete result and its driver proof, workload metadata, output checksums, and ON candidate/guard counters before interpreting timing.

## Evidence and interpretation

`manifest.json` hashes the executable, generated source, generation/build receipts, shaders, driver/dependencies, and runner source. Each arm retains stdout, stderr, parent-process loaded-driver proof, workload counts, timing, and post-timing checksums. `results.json` includes the independent-path counters from validation, and `summary.json` records the completed/requested arm counts and any failure.

The standalone C source has compiled successfully for arm64 with warnings treated as errors. GPU execution is a separate required gate; compilation alone does not establish correct rendering, driver-path eligibility, or an observed cost increase. The implementation does not change the driver or expand overlap eligibility.

Generated-by: LLM  
Assisted-by: LLM
