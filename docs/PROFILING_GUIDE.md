# Profiling Limen

`scripts/limen-profile` measures a game that is already running in Limen and
shows where its frame time goes. Use it to find a bottleneck, to check whether
a change helps, and to collect evidence for a performance issue.

The commands only read. They read the app's session log, shader caches,
`ps`, `lsof`, `vm_stat` and `ioreg` on the Mac and, for `guest`, `memory` and
`frame`, the Linux guest's `/proc` and desktop over SSH. None of them starts,
stops or signals Limen, the Linux desktop or a game, none changes a game's
settings, and none writes anything inside Linux.

You need:

- A Mac with Limen running a game.
- Python 3 (the macOS one is fine). If `python3` offers to install the
  Command Line Tools, accept.
- Xcode, for `gpu-trace` only (it runs `xcrun xctrace`). The other commands
  work without it.
- **SSH access** turned on under [Developer tools](USER_GUIDE.md#developer-tools),
  for `guest`, `frame` and the Linux part of `memory`. Without it, `memory`
  reports the Mac side only.

Run the commands from a Limen source checkout, or from the
[profiler kit](#the-profiler-kit) on a Mac without one. They find the running
session themselves. Limen keeps its data in
`~/Library/Application Support/Limen`; for a copy kept elsewhere, add
`--application-support-root <folder>` after the command name. For a VM
started outside the app, `--session <folder>` and `--ssh-key <file>` name its
log folder and SSH key.

## Measurement rules

A number means little unless the next run can be compared with it. Before
measuring:

- **Let shader compiles settle.** A new area or effect compiles shaders, which
  uses CPU and stalls frames. `sample --wait-settled` waits until the compiler
  processes stay under 20% CPU for 20 seconds.
- **Keep Limen frontmost.** A covered or background window changes frame
  pacing and GPU load. Measure every run in the same state, and use a
  frontmost run as a baseline.
- **Run at normal priority.** `status` shows each process's nice value; it must
  be 0. zsh starts `command &` at nice 5, so start Limen normally (or run
  `setopt no_bg_nice` first).
- **Use the same scene.** Stand in the same spot, or repeat the same path. Two
  areas of one game often differ more than the change you are testing.
- **Take several windows.** Use `--repeat 3` or more and compare medians. A
  difference smaller than the spread between windows is not a result.
- **Measure the baseline again.** Measure A, then B, then A again. Heat and
  caches drift over a session.
- **Stop other GPU work.** A browser playing video, a game launcher or a screen
  recorder takes GPU time. `sample` names any other process using 2% or more of
  the GPU.
- **Use mains power** and keep Low Power Mode off.
- **Turn off debug logging** in the game's launch options (see
  [`guest`](#guest-the-linux-side)).

## Commands

### `status`: what is running

```sh
scripts/limen-profile status
```

It prints the app and Linux VM processes, the session log, the selected
graphics stack, the game's window size and refresh rate, the frontmost app,
nice values, power state and free disk space. It also lists the renderer
processes (`virgl_render_server`), one per graphics context. The game's renderer
is the one drawing the most. For each renderer, `status` shows which Vulkan
driver is actually loaded, as reported by `lsof`, not by the settings. Lines
starting with `!` are problems to fix before measuring.

### `sample`: frame rate and load

```sh
scripts/limen-profile sample --wait-settled --seconds 10 --repeat 3 \
  --label before --json before.json
```

Each window reports:

- **fps**: frames the game committed to the Linux desktop, from the
  compositor's counters. Gaps and restarts in those counters are reported, not
  hidden.
- **GPU**: the Mac's GPU utilization, sampled each second, and each process's
  share of GPU time.
- **Host CPU**: CPU use per Mac process over the window, where 100% is one
  core. The Linux VM figure includes the game's own code (x86 games run through
  FEX). The renderer figure is the time spent turning Vulkan commands into
  Metal.
- **Encoder rates**: draws, command buffers, render passes and compute
  dispatches per second in the game's renderer. They are reported every
  5 seconds, so a 10-second window holds one or two reports.
- **Compiling**: whether shader compilers used more than 20% CPU.
- **Frontmost**: the share of the window in which Limen was the frontmost app.

To decide what to look at next:

| What you see | Likely limit | Next step |
| --- | --- | --- |
| GPU utilization about 90% or more, mostly the game's renderer | The Mac GPU | `gpu-trace` |
| GPU utilization clearly lower, Linux VM CPU high | The game's CPU work, Wine or FEX | `guest` |
| Renderer CPU near one core, GPU often idle | Encoding Metal commands on the Mac | `gpu-trace`, then a Time Profiler recording of the renderer |

These are starting points, not conclusions.

### `compare`: before and after

```sh
scripts/limen-profile compare before.json after.json
```

`compare` takes two `sample` results or two `memory` results. For samples it
prints the two side by side, with per-second and per-frame figures and their
differences. It refuses (exit status 2) when the runs cannot
be compared: a process not at nice 0, Limen frontmost only part of the time,
or different frontmost state, game, refresh rate, window size, Mac or power
state. It also refuses when the loaded driver, the renderer's settings, the
graphics stack, the Linux runtime or the app differ. Drivers and the app are
compared by file contents, so two copies of the same app in different folders
compare as equal. Pass `--allow driver` (or `worker_env`, `stack`, `runtime`,
`app_bundle`) for the one difference you are testing. `--force` prints the
table anyway.

A single run on a Mac that is also in use can differ from the next one by
about 10% with the same build. To test a change, alternate the two builds
(A, B, A, B) with other apps closed.

For `memory` results, `compare` lists swap, compressor, Limen's processes and
the Linux components side by side. It refuses results without a running Limen
session and runs that differ in Mac, total memory, game, window size,
**Memory**, **Graphics memory** or CPU cores, and, as for samples, in driver,
graphics stack, Linux runtime or app. `--allow guest_memory`,
`--allow graphics_memory` or `--allow cpus` accepts the setting under test.

### `gpu-trace`: where GPU time goes

```sh
scripts/limen-profile gpu-trace --seconds 3
```

This records three seconds with Instruments (Metal Application and GPU)
attached to the game's renderer and writes a summary. It prints where the
results went. Tracing lowers the frame rate, so take `sample` figures without
a trace running.

The summary splits GPU time by stage:

- **Vertex**: vertex shading.
- **Fragment**: pixel shading, blending and render target loads and stores.
- **Compute**: compute dispatches, including work the driver adds to emulate
  tessellation, geometry shaders or indirect draws.

For each stage it shows the number of GPU intervals, total time, time per frame,
average length and how many intervals fall in each length range. It also shows
the **busy union**: the share of the window in which any stage was running.
Stages can overlap, so their totals can add up to more than the busy time.

- Busy union near 100%: the GPU is the limit. The stage with the most time per
  frame, and the longest intervals, show where to look.
- Busy union well below 100%: the GPU waits for work. The limit is on the CPU
  side; see the `sample` table above.
- Many very short intervals (under 20 µs): fixed per-pass or per-dispatch cost
  dominates rather than shader work.

Intervals that Instruments does not attribute to a process are counted with the
game's renderer and shown separately. Time used by other processes is listed at
the end. Add `--delete-trace` to remove the recording after summarizing.
`--from-xml FILE --worker PID --fps N` summarizes an export you made yourself.

### `guest`: the Linux side

```sh
scripts/limen-profile guest --json guest.json
```

This connects once over SSH and reads, without changing anything:

- the 15 busiest Linux processes over 2 seconds (100% is one core), and
  `wineserver`'s share;
- the game process, and its logging, layer and translator settings;
- non-empty Steam launch options for each game.

It warns when debug logging or an overlay is on, for example `PROTON_LOG=1`,
`VKD3D_DEBUG=trace`, `WINEDEBUG=+...` channels, `DXVK_HUD` or an extra
Vulkan layer. Debug logging can cost a large share of the frame rate. Limen's
own launch settings are not flagged. Remove launch options in Steam (the
game's **Properties**); `guest` never edits them.

### `memory`: where memory goes

```sh
scripts/limen-profile memory --seconds 60 --json memory.json
```

Run it while the game plays. Over the window (samples every 2 seconds,
`--interval` to change), it reports:

- **The Mac**: memory pressure (normal, warn or critical), free memory, swap
  used and how much it grew, swap reads and writes per second, the
  compressor's size and its compressions and decompressions per second, GPU
  memory in use, and free disk space.
- **Limen's processes**: the physical footprint (the figure Activity Monitor
  shows as Memory), resident size and peak of the app, the Linux VM, each
  renderer (named after the program it draws for) and the shader converter
  workers. The VM's footprint is the Linux memory macOS currently holds.
- **The settings**: **Memory**, **Graphics memory** and CPU cores of the
  running VM.
- **Memory returned to macOS**: how much freed Linux memory the VM has given
  back this boot, when the session log records it.
- **Linux**, over SSH: memory by component (game, Wine and Proton, Steam
  client, Steam web interface, desktop, Limen services, audio, other) from
  each process's proportional share, so shared memory isn't counted twice;
  page cache, free memory, kernel, compressed swap (zram) and Linux memory
  pressure.

Lines starting with `!` flag swap growth, sustained swap reads (which cause
stutter), warn or critical pressure and low free disk. macOS keeps swap files
on the startup disk, so a Mac that swaps heavily can run its disk nearly full:
on an 8 GB Mac, free space fell from 7.5 GB to 1.3 GB while a game ran. If the
Mac swaps, lower **Memory** or **Graphics memory**, or close other apps. Add
`--no-guest` to skip the Linux part.

### `frame`: what the game drew

```sh
scripts/limen-profile frame --count 3 --interval 2
```

This copies the game's window from the Linux desktop (the image the game
drew, before Limen shows it on the Mac) and saves it as a PNG. For each frame
it reports:

- **black**: pixels that are exactly black (0, 0, 0);
- **isolated black**: black pixels whose eight neighbours are all not black.
  Many of them on lit surfaces are the dots a shader leaves when it computes
  an invalid number (NaN), and they are flagged;
- whether the frame is entirely black or a single colour;
- average brightness and the most common colour.

`--reference other.png` compares each frame with a frame of the same size from
another build or Mac. It reports the share of pixels that differ and writes a
diff image: differing pixels in magenta over a dimmed copy of the frame.
`--tolerance N` ignores per-channel differences up to N. Compare frames of the
same scene: a moving game rarely gives two identical frames. The result also
records the Mac model, GPU, app and loaded driver, so frames from different
Macs can be told apart. `--from-png FILE...` analyzes saved PNGs without a
running session.

The game window is found by its Steam app id. For another program, pass
`--window-class` (the error lists the classes it saw) or `--window`.

### `pipelines`: shader preparation

```sh
scripts/limen-profile pipelines --seconds 60 --json pipelines.json
```

This summarizes how the game's shaders were prepared, from the session log:

- how many shaders each path compiled (`msc`, `msl`, `msl-cache`,
  `meta-msl`) and why a shader used `msl`;
- the shader converter workers: requests, failures, restarts and fallbacks;
- results of the saved shader cache, and how many compiles a renderer thread
  had to wait for;
- how long background pipeline compiles and the pipeline creation calls took
  (median, 95th percentile, maximum);
- the size of each shader cache folder.

The session log keeps only its last few megabytes, about a minute of a busy
game. Use `--seconds N` to collect while you play through a new area instead
of reading what is left of the log. `--log FILE` reads a saved log.
`--decode-msl FOLDER` reads cached shader entries in a folder, without
changing them, and counts the `math_mode` settings in their Metal source;
`--decode-out FOLDER` also writes that source.

### `report`: one file to share

```sh
scripts/limen-profile report <folder>
```

This collects every result JSON in the folder into `report.md`: the Mac and
macOS version, GPU, power, Limen build, graphics stack and loaded driver, a
table of samples, trace summaries, memory, frame and shader preparation
results, Linux findings and every problem the commands recorded.

## The profiler kit

A Mac used only for testing doesn't need a source checkout. In a checkout,
`python3 tools/build_profile_kit.py` writes `limen-profile-kit.zip` (the path
is printed). Copy it to the test Mac, unzip it and run, from the
unzipped folder:

```sh
./limen-profile memory --seconds 60 --json memory.json
```

(or `python3 limen_profile.py memory ...`). The kit holds the same commands
and needs only the macOS Python. Results go to `limen-profile-results` in the
folder you run it from.

## Pitfalls

- **Window occlusion.** Another window over Limen, or Limen in the background,
  changes the result. Compare only runs with the same frontmost state.
- **Debug launch options and environment.** Launch options and logging
  variables stay set between sessions. Run `guest` before measuring.
- **Compile settling.** Results taken while shaders compile are not steady.
  Use `--wait-settled`, and check again after moving to a new area.
- **xctrace spill files.** Instruments writes multi-GB `instruments*` and
  `.ktrace` files to your temporary folder. `gpu-trace` deletes the ones its
  run created. If a recording is interrupted, check with
  `ls -la "$TMPDIR" | grep -i -E 'instruments|ktrace'` and delete them.
  `gpu-trace` refuses to start with less than 30 GiB free.
- **nice 5.** A Limen started from zsh with `&` runs at lower priority. `status`
  shows it, and `compare` refuses it.

## Reporting a performance problem

Attach:

- `report.md` and the JSON files it was made from (`status`, at least two
  `sample` runs with `--repeat 3`, `guest`, and `gpu-trace` if you made one;
  `memory` for stutter or swapping, `frame` for wrong colours or dots,
  `pipelines` for stutter in new areas);
- the game, the scene or spot, and what you did during the measurement;
- what changed between runs, for a comparison;
- a screenshot of the scene, if it helps.

Don't attach `.trace` recordings unless asked; they are large. Review the files
for personal information before sharing them. They contain process names, the
Limen data folder path and Steam launch options.
