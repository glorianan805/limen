# How it works

You don't need any of this to play. It's here if you're curious, or if
someone helping you asks which graphics setting a game used.

## The short version

Windows games can't run on macOS directly. Limen solves this in three steps:

1. **A small Linux computer inside your Mac.** Limen starts a lightweight
   virtual machine: a Linux system that runs in its own protected space, using
   macOS's built-in Hypervisor support. Its desktop appears in the Limen
   window.
2. **Steam and Proton inside Linux.** The Linux version of Steam runs there.
   Proton, Valve's tool for running Windows games on Linux, starts each game.
   Limen ships its own build of Proton for Apple silicon, and FEX translates
   the game's Intel-style processor code as it runs.
3. **Graphics drawn by your Mac.** A game's graphics commands are passed out of
   the Linux system and drawn with Metal, the Mac's own graphics system, then
   shown in the Limen window.

Your games and saves live on a single *game disk* file on your Mac, separate
from Limen's own software, so updates don't touch them.

## The parts

### The app and the virtual machine

The Mac app manages setup, storage, settings and the window. A separate
virtual machine program, written in Rust on Apple's Hypervisor framework,
runs the ARM64 Linux system and provides its virtual devices: storage,
network, graphics, input, sound and shared folders. Only that program has
the permission to run a virtual machine.

Decisions about games and graphics are made by the app and by Limen's
launchers inside Linux, not by the virtual machine itself.

### Linux and Windows games

The Linux desktop uses the labwc window manager with Xwayland for older X11
programs. The native ARM64 Steam client runs Windows games through Limen's
ARM64 build of Proton and Wine. FEX translates x86 and x64 game code inside
Linux. Everything Limen ships for macOS is ARM64-only: Limen doesn't use
Rosetta, and it doesn't depend on QEMU or UTM.

### Storage and trust

Limen's Linux system is downloaded as a fixed, signed package and checked
before it's installed. Your writable game disk is created separately, so
games and saves survive updates to that package. Signed manifests tie each
Linux component to its exact source revision and file hash. App signing,
manifest checks and package checksums each protect a different part of the
download.

Developer access is off by default. Shared folders and the clipboard follow
your settings. Games are treated as untrusted: the virtual machine and the
Mac-side graphics code are the security-sensitive parts. See
[Security](../SECURITY.md).

## Graphics routes

A Windows game draws with a graphics *API*: Direct3D 8–12, OpenGL or Vulkan.
To reach your Mac's graphics hardware, its commands pass through four
layers:

1. **Translator** (in Linux) turns the game's API into one that can be passed
   out of Linux. DXVK turns Direct3D 8–11 into Vulkan; VKD3D-Proton and Wine
   vkd3d turn Direct3D 12 into Vulkan; WineD3D turns Direct3D into OpenGL;
   Zink turns OpenGL into Vulkan. DXMT instead passes Direct3D 10 and 11 on
   directly.
2. **Transport** carries the commands out of the virtual machine. Venus
   carries Vulkan; VirGL carries OpenGL (older, kept for comparison); Neptune
   carries Direct3D for DXMT.
3. **Mac driver** runs the commands with Metal. **KosmicKrisp** is Mesa's
   Vulkan driver for Metal; **MoltenVK** is another Vulkan-on-Metal driver;
   **DXMT** runs Direct3D on Metal; **ANGLE** and Apple's OpenGL handle the
   VirGL paths.
4. **Presentation** shows the finished picture in the Limen window.

A **route** is one combination of these, written like
`DXVK / Venus / KosmicKrisp`. Settings shows a shorter name, such as
**DXVK · KosmicKrisp**. Each Direct3D version, OpenGL and Vulkan has its own
route, so different games can use different routes at the same time. A game
that uses several Direct3D versions must use routes that work together, so
Limen may ask before changing one (see
[App settings](USER_GUIDE.md#app-settings)). History records
what each program actually used.

A shorter route isn't automatically faster or more compatible. Which route is
best depends on the game, its version and your Mac.

### Defaults

**All routes are experimental.** A new Limen installation starts with:

| Graphics | Default route |
| --- | --- |
| Direct3D 8, 9, 10, 11 | DXVK / Venus / KosmicKrisp |
| Direct3D 12 | VKD3D-Proton / Venus / KosmicKrisp |
| OpenGL | WineD3D / Zink / KosmicKrisp |
| Vulkan | Venus / KosmicKrisp |
| The Linux desktop itself | Zink / Venus / KosmicKrisp |

MoltenVK is available as an alternative Mac driver. Settings you saved
earlier stay as they are.

### All routes

| Route | Graphics | Status | In plain words |
| --- | --- | --- | --- |
| DXVK / Venus / KosmicKrisp | Direct3D 8–11 | Experimental | The default for older Direct3D, and the most-tested path |
| DXVK / Venus / MoltenVK | Direct3D 11 | Experimental | The same translator on MoltenVK, which can't run Direct3D 8, 9 or 10 |
| VKD3D-Proton / Venus / KosmicKrisp | Direct3D 12 | Experimental | The default for Direct3D 12; reports feature level 11_1 |
| VKD3D-Proton / Venus / MoltenVK | Direct3D 12 | Experimental | The same Direct3D 12 translator on MoltenVK |
| Wine vkd3d / Venus / KosmicKrisp or MoltenVK | Direct3D 12 | Experimental | Wine's own, simpler Direct3D 12 translator |
| WineD3D / Zink / KosmicKrisp | OpenGL, Direct3D 8–10 | Experimental | The default for OpenGL games |
| Neptune / DXMT | Direct3D 11 | Experimental · Not recommended | Some scenes may draw incorrectly. Needs the default desktop graphics |
| WineD3D / Zink | Direct3D 11 | Experimental · Not recommended | Slow in recent tests |
| Venus / KosmicKrisp, Venus / MoltenVK | Vulkan | Experimental | For Vulkan games; KosmicKrisp is the default, and Settings marks MoltenVK as the fallback |
| WineD3D / VirGL / Apple OpenGL | OpenGL, Direct3D 8–11 | Experimental | Needs **OpenGL 4.1 · Apple OpenGL** desktop graphics |
| WineD3D / VirGL / ANGLE | OpenGL, Direct3D 8, 9 and 11 | Troubleshooting | Older OpenGL games; needs **OpenGL 2.1 (Most compatible)** desktop graphics. Choose DXVK for newer Direct3D games |

What the status words mean:

- **Experimental**: available for testing, not yet proven. It doesn't mean a
  particular game has run on it, and some routes can fail before the game
  shows anything.
- **Not recommended**: works for some games but has known problems. Limen
  never picks these by default.
- **Troubleshooting**: there to help find where a problem is, not for playing.
- No route is marked stable yet.

Settings only offers routes that work with your Mac and your current
**Desktop graphics** choice. See
[Some graphics options are missing or greyed out](TROUBLESHOOTING.md#some-graphics-options-are-missing-or-greyed-out).

## Third-party components

Each component Limen includes keeps its own licence. The optional Apple Metal
Shader Converter library is proprietary and is shipped unchanged, with its
original signature and notices. It contains slices for more than one
processor type; Limen loads only the ARM64 slice. All other bundled macOS
programs and libraries are ARM64-only. See
[Licences and third-party notices](USER_GUIDE.md#licences-and-third-party-notices)
for where to read them.
