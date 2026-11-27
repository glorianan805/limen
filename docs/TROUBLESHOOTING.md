# Troubleshooting

Limen is a pre-release, so some problems below have no fix yet. Find your
problem in the list, try the steps, and if it isn't listed or keeps
happening, [report it](#reporting-a-problem). Words such as *graphics
setting* are explained in [Using Limen](USER_GUIDE.md).

## First try this

1. Quit the game, then try again. If a game crashed, Limen shows
   "*game* quit unexpectedly." with **Play Again**, **Show Details** and
   **OK**. **Show Details** shows the end of its log, with a **Copy** button.
2. Check [Games and compatibility](COMPATIBILITY.md) for known results.
3. In Limen's Library, select the game, choose **App Settings…** and then
   **Reset to Defaults**. In Steam, remove old custom **Launch Options**.
4. If the game still fails, change one thing at a time using
   [Fixing a game with its own settings](#fixing-a-game-with-its-own-settings).

## Contents

- [Setup and updates](#setup-and-updates)
- [Games](#games)
- [Steam](#steam)
- [Desktop, sound and input](#desktop-sound-and-input)
- [Storage](#storage)
- [Graphics settings](#graphics-settings)
- [Reporting a problem](#reporting-a-problem)

## Setup and updates

### Setup or a download stops

Check your internet connection and free storage, then choose **Try Again**
(or **Resume**, if you paused setup). Limen keeps the part you've already
downloaded and continues from there; if it can't, it starts a new download by
itself. You don't need
to remove your games or start over. Keep Limen open while it checks the
download, and open **Details…** if the same problem returns.

An update may spend a few minutes preparing files after downloading. Leave
Limen open. If it can't reuse an earlier download, it downloads a full copy;
your games stay in place.

### macOS says Limen can't be checked or is damaged

Open **System Settings → Privacy & Security** and choose **Open Anyway** next
to the message about Limen, but only for a copy downloaded from Limen's
official release page. Never turn off macOS security protections to run a
copy from somewhere else.

### Limen can't check for updates

Check your internet connection, then choose **Check for Updates…** in
**Settings → General → Updates**. Try again in a few minutes. An early build
may not have any updates available yet.

### An update takes a long time

On a large game disk an update can take several minutes. Don't quit Limen
during an update; your files and games stay in place. See
[Updating Limen](USER_GUIDE.md#updating-limen).

### A Linux Games download is interrupted

Open Limen again: it continues a partly downloaded **Linux Games** package by
itself. A damaged download is rejected before anything is installed, and a
version that is already installed keeps working.

### Nothing inside Limen can reach the internet

If Steam won't sign in and pages won't load in the browser, check your Mac's
firewall app, such as LuLu or Little Snitch. It may be waiting for you to
allow **limen-vmm**. Allow it, then try again.

## Games

### A game doesn't start or draws incorrectly

Follow [First try this](#first-try-this). Then, in the game's **App Settings…**,
choose another option under **Graphics** for the kind of graphics the game
uses, and restart it. A different option can help a game start without
making all its effects work. Games that need graphics features your Mac
doesn't have, or kernel-level anti-cheat, may not work at all.

### Fixing a game with its own settings

Most graphics problems can be tried one game at a time. In the Library,
select the game and choose **App Settings…**. Changes apply the next time it
starts, and **Reset to Defaults** undoes them. Change one thing, restart the
game, and check before changing the next.

| What you see | Try |
| --- | --- |
| An effect, light or object appears a moment late in a new area | This is normal with **Cold-scene effects** set to **Skip until ready** (the default). Choose **Wait briefly, then skip**, or **Off** to wait for every effect |
| Explosions or other short effects never show | Turn on **Protect one-off effects** (Advanced), or set **Cold-scene effects** to **Off** |
| Objects blink out while you look around | Turn off **Skip visibility-tested effects** (Advanced) |
| The game freezes for a moment in every new area | Keep **Cold-scene effects** on **Skip until ready** and **Faster shader preparation** on |
| Pauses continue long after the first visit | Turn off **Extra shader preparation** (Advanced) |
| Wrong colours, corruption, a black screen or a crash at start | Under **Graphics**, choose another option for the kind of graphics the game uses |
| The game says your graphics card isn't supported | **Report a different GPU** (Advanced) |
| A Direct3D 12 game asks for feature level 12_1 | Turn on the Direct3D 12 compatibility claims (Advanced); see [below](#gpu-not-supported-or-direct3d-12-feature-level-12_1-required) |

**Cold-scene effects** only suits games, which redraw the whole picture every
frame, so a skipped effect comes back a frame later. The desktop, browser,
Files and Steam's own window always draw everything. If part of one of those
stays blank until the pointer moves over it, that's a fault to report, not a
setting to change.

### The first launch is very slow, or the game stutters at first

The first time a game uses a piece of graphics (a *shader*), Limen has to
prepare it. A first launch can take minutes before the menu appears: one
Direct3D 12 game took about 20 minutes and ignored input meanwhile. New areas
stutter while their graphics are prepared. Later launches reuse that work
and are much faster. Let the first launch finish rather than force-quitting
it.

If a matching package exists, leave **Download Prepared Shaders** on and look
for **Shaders ready** in the Library before starting the game. **Shaders partly
ready** means preparation didn't finish; the game can still prepare what it
needs normally. A game update or changed graphics setting can need new work.
An empty shader label means there isn't a matching package yet. See
[Prepared shaders](USER_GUIDE.md#prepared-shaders). Shared recordings are private
inputs for the curator, not an instant public package.

Log-only driver rebuilds keep prepared work. A change to shader generation,
the converter or the guest runtime can require preparation again. Limen also
saves pending Metal work during compilation, so a game crash can retain useful
progress; this doesn't guarantee that the next launch needs no new shaders.

### Graphics preparation counts in History

History counts the graphics preparation seen during a launch, including work
reused from earlier. A low count doesn't mean the game looked right, and a
high count doesn't mean every item caused a pause. Missing counts stay
"unavailable". New areas can still pause while their graphics are prepared.

### A game is much slower than it should be

- **Cold-scene effects** reduces freezes in new scenes by skipping effects
  while they're prepared. If effects stay missing, set it to **Off** and
  restart the game. **Protect one-off effects** keeps some effects at the cost
  of waiting. See [the choices](USER_GUIDE.md#cold-scene-effects).
- **Skip visibility-tested effects** can reduce more pauses but may briefly
  hide objects. It's off by default except for Warframe. Turn it off and
  restart if objects stay missing.
- Keep **Extra shader preparation** off. In testing, both **On** and **Auto**
  added stutter.
- Check the game's Steam **Launch Options** (Properties → **General**) for
  leftover logging options such as `PROTON_LOG=1`, `VKD3D_DEBUG=…`,
  `DXVK_LOG_LEVEL=…`, `WINEDEBUG=…` or `+fex`. They can make a game several
  times slower. Remove them, and use
  [diagnostics mode](USER_GUIDE.md#diagnostics-mode-for-one-game) when you need
  logs.
- Check that Settings → Advanced → **Detailed app logs** is off.
- Lower the game's resolution and graphics quality, close other demanding Mac
  apps, and make sure your Mac has free storage.

### A game crashes with "device lost" after the graphics card stalls

Some games send graphics work that runs so long that macOS stops it. The game
then reports that its graphics device was lost, and crashes or exits.
Examples:

- Outskirts on its Vulkan renderer: one of its lighting shaders stalls. Its
  Direct3D 12 and OpenGL renderers get further.
- The RE4 Chainsaw Demo on Direct3D 12 can stop about a minute in.

There is no general workaround. If the game offers another renderer (for
example Vulkan, Direct3D 12 or OpenGL in its launcher or settings), try it.
Lower graphics settings sometimes help. Please report these crashes with a
diagnostics log.

### "GPU not supported" or "Direct3D 12 feature level 12_1 required"

Limen tells Direct3D 12 games the truth about what your Mac supports:
**feature level 12_0** with the default **Direct3D 12 compatibility** setting,
or 11_1 with it off. Games that require 12_1 or 12_2 refuse to start, often
saying your graphics card isn't supported. The FINAL FANTASY XVI demo, for example, asks for 12_2, then
12_1, and then shows "GPU not supported".

You can make the game believe a higher level is available. This is a
**pretence**: effects your Mac can't do are silently dropped or make the game
fail later, so it may draw wrongly or crash. Try it for one game in Steam:

1. In Steam, right-click the game → **Properties** → **General**.
2. In **Launch Options**, enter:

   ```text
   VKD3D_FEATURE_LEVEL=12_1 %command%
   ```

   If the game only needs 12_0, turn **Direct3D 12 compatibility** back on
   (Advanced) instead.
3. Start the game. Remove the line again if it doesn't help.

Some Direct3D 12 games also need shader model 6.6:

```text
VKD3D_FEATURE_LEVEL=12_1 VKD3D_SHADER_MODEL=6_6 %command%
```

Settings → Advanced also has **Direct3D 12 feature level** and
**Direct3D 12 shader model 6.6**, but those apply to **every** game; the
game's **App Settings** has the same choices under **Advanced** for that
game only. Launch options win over Settings. A shader that really uses
64-bit atomic operations still fails, because Metal doesn't support them.
Feature level 12_2 (ray tracing, mesh shaders) isn't offered.

### A game refuses to start on an "unknown" or Apple graphics card

Some games check who made the graphics card. Settings → Advanced →
**Report a different GPU** can show them a common PC card (AMD Radeon RX 6800,
NVIDIA GeForce RTX 3070 or Intel Arc A770). This applies to every game, so set
it back to **This Mac** when you're done. The game's **App Settings** also
has this choice under **Advanced**, for that game only.

If you set `DXVK_CONFIG` in a game's launch options yourself, its keys take
priority over Limen's choice, and an empty `DXVK_CONFIG` turns Limen's choice
off.

### Game intro videos don't play

Video support differs between games, desktop browsers and Steam. A video
working in one doesn't guarantee it will work in another. Skip the video if
the game allows it; include the game name and whether picture or sound is
missing when reporting the problem. DRM-protected streaming isn't supported.

### Games with anti-cheat

Online games protected by anti-cheat are not expected to work, and some
reviewed games start in an offline-practice mode. See
[Games that are unlikely to work](COMPATIBILITY.md#games-that-are-unlikely-to-work).
If community anti-cheat data marks a game as blocked, its **App Settings** says
“This game's anti-cheat may stop it from running in Limen.” This warning isn't
a claim that an unmarked game works or that protected online play is safe.

### Windows installers and components

.NET, Visual C++ and DirectX installers mostly work, but some installers
still fail. PhysX can't be installed; Limen shows "Component Not Available"
for it. When a game needs a component, the desktop asks
**Install Missing Components?**; choose **Not Now** to skip it. In the
Library, **…** → **Windows Components…** can install a component at the next
launch, or **Reset Windows Setup…** gives the game a fresh Windows setup and
keeps a backup of the old one, including saves. Please report installers
that fail, with their logs.

### Java games

Java games are currently too slow to play
([Games and compatibility](COMPATIBILITY.md#games-that-are-unlikely-to-work)).
For Drag Racing 3D: Streets 2, Limen applies a startup fix automatically; your
own Java launch options take priority.

### Full-screen games pause for about a second at a time

Some older full-screen games (GTA IV was the test case) freeze for about a
second at intervals. Windowed mode (often Alt+Enter, which is Option+Enter on
your Mac keyboard) is smoother but not fully fixed.

### Known problems with specific games

- **Path of Exile** can fail in Vulkan mode and switch to DirectX11 while its
  Renderer label still says Vulkan. In the game's **Options → Graphics**,
  select **DirectX11** under **Renderer**, then **Save** and restart the game.
  Changing Limen's Direct3D 11 graphics setting doesn't choose the game's API.
- **Warframe** shows evenly spaced horizontal bands over large, steeply angled
  surfaces that move as the camera turns, with both Direct3D 11 and 12. There
  is no workaround yet.
- **Warframe on Direct3D 12** can lose keyboard input; Direct3D 11 works.
  Separately, the first couple of key presses after a program starts can go
  missing. Click into the game window and try again.
- **GTA IV**'s Rockstar launcher doesn't start with the DXMT graphics setting.
  Use the default.
- **Dota 2** stays around 90 frames per second in a match. The cause isn't
  known yet.

## Steam

### Steam doesn't open

The first Steam launch downloads its client (about 1 GB) and needs an
internet connection. Open Steam again once the connection is back; the
download continues. If Steam stays open without a window, right-click it in
the dock, choose **Quit Steam**, then open it again.

### Steam keeps running after I close its window

Closing the window leaves Steam running in the background. Save and close your
game, let Steam finish syncing, then right-click Steam in the dock and choose
**Quit Steam**. See [Playing games with Steam](USER_GUIDE.md#playing-games-with-steam).

### Steam lists Proton versions that don't work

Valve's own Proton versions need software that Limen doesn't include. If an
unsupported tool is used, Limen shows "Choose Another Proton Version". In the
game's **Properties** → **Compatibility**, choose **Limen Proton 11** or an
entry marked `(ARM64)`; see
[Playing games with Steam](USER_GUIDE.md#playing-games-with-steam).

### Steam's "Processing Vulkan shaders" is extremely slow or stuck at 0%

Let processing finish when you can. **Skip** starts the game sooner but moves
the work into play, which can cause long pauses in new areas. Steam decides
what it downloads; some games have no prepared graphics to download at all.
Large downloads containing millions of items can take hours.

You can also have Limen finish its known preparation before a game starts;
see [Wait for graphics preparation](USER_GUIDE.md#wait-for-graphics-preparation-before-a-game-starts).
Preparation errors stop the launch so you can report them.

Warframe's Steam settings turn off these downloads, so Steam never offers
them for it. Limen can still reuse preparation you already have.

### Steam's own window is slow

Steam draws its window without the graphics card, because using it showed a
black window. Steam can feel slow; games aren't affected.

### Steam downloads use a lot of processor time

Downloading games costs noticeable processor time. Let large downloads finish
before playing.

## Desktop, sound and input

### The whole desktop stops updating

This can happen while Steam downloads a game, even with no game open.
Downloads may continue behind the frozen picture. Choose **Shut Down** in the
toolbar to shut down normally, then open Limen again. Please report the
freeze; there isn't a reliable fix yet.

### "Limen Couldn't Start" inside the desktop

The desktop didn't finish starting. Quit Limen and open it again. If it keeps
happening, [report it](#reporting-a-problem) with Limen's logs.

### "Running Low on Memory"

When the desktop runs short of memory, Limen asks a program to quit, or
closes it, and says which one. Close other apps before trying again, or give
Limen more **Memory** in Settings → General (applies the next time Limen
starts).

### Games stutter and the Mac slows down on an 8 GB Mac

Limen's memory and games' graphics memory share your Mac's memory. If both
are set high, macOS swaps and games stutter. Keep **Graphics memory** on
**Automatic** in Settings → General, or lower **Memory** or **Graphics
memory** one step. Quit other large apps while playing.

### A game window is cut off at the bottom

Limen opens a game window full screen when it is too big to fit below the
desktop bar with its title bar. If a game still shows a window with its
bottom cut off, set the game to full screen or a smaller window size in its
own settings. After you leave full screen in a game, Limen keeps the window
the way you chose. With **Window resizing** set to **Match Window Size**, a
larger Limen window gives the desktop room for a bigger game window.

### The pointer is stuck inside Limen

Press **Command–Escape**, then use the Limen toolbar. If a game stops
responding, use **Close Window** first. Use **Force Quit** only when closing
normally fails; unsaved progress may be lost.

### The window switcher stays open after Option–Tab

Press **Space** (or any other key) to close it. If you see this with a real
key press, please report it.

### The dock's Quit leaves a window open

Quitting an app from the dock closes the windows the dock knows about, but
some windows (seen with a second Terminal) stay open. Close them from inside
the window.

### The browser is slow

The desktop's browser draws about five times slower than a browser on macOS,
can't use the graphics card for web graphics, and plays video without
hardware help. It's fine for reading and downloads, not for heavy web apps.

### No sound

Check that Settings → General → **Sound** is on (it applies the next time
Limen starts), Limen's volume in **Sound & Brightness** in the toolbar, and
the game's own sound settings. If sound stops in the middle of a session,
restarting Limen has fixed it. Please report sound problems with the game
and its graphics setting.

### My game controller doesn't work

Connect the controller to your Mac first, then bring Limen's window to the
front. If it still doesn't appear, disconnect it and connect it again. See
[What to expect](USER_GUIDE.md#what-to-expect) for which controllers work.

### Copy and paste doesn't work

The clipboard is **Off** by default. In Settings → General → **Clipboard**,
choose a direction, then copy the text again. Only plain text is shared. See
[Shared folders and clipboard](USER_GUIDE.md#shared-folders-and-clipboard).

## Storage

### "Your Mac is almost out of space"

When your Mac gets down to about 1 GB free, Limen pauses before your Mac's
storage fills up, without losing data. Free some space, then choose **Resume**
(Limen also resumes by itself once about 1.5 GB is free). See
[Disk space](USER_GUIDE.md#disk-space).

### The game disk is full

Make it bigger in Settings → General → **Disk size**; the new size applies the
next time Limen starts. It can be as large as your Mac's drive, and it can't
be made smaller later. See [Disk space](USER_GUIDE.md#disk-space).

### Limen asks to check or recover the disk

After a forced stop (a power cut, a crash or **Force Stop**) the game disk
needs checking before you can play: Limen says its disk needs a repair because
it didn't shut down cleanly, and offers **Check Disk** (look for problems) and
**Recover** (repair it in place). The same tools are in the Limen menu →
**Disk Recovery…**. To avoid this, quit Limen normally: **Command–Q** asks the
desktop to shut down cleanly first.

## Graphics settings

### Some graphics options are missing or greyed out

Settings only lists options that work with your Mac and your current
**Desktop graphics** choice, and it checks this the first time the desktop
starts, so the lists can shrink after that. An option that can't run a kind of
graphics isn't offered for it. For example, MoltenVK can't run Direct3D 8, 9
or 10. Changing **Desktop graphics** refreshes the lists, and Limen tells you
if a saved choice was reset.

An availability check by itself keeps your explicit saved choice. If that
choice is unavailable, choose another option before starting the game.

Older software-only (CPU) graphics options are no longer offered. If you
saved one, choose another option before starting your game.

Two options for Direct3D 11 are labelled **Not recommended**: DXMT may draw
some scenes incorrectly, and WineD3D on Zink is slow. Limen never picks them
by default; choose the default DXVK option unless you want to try one. DXMT
is offered only with the default **Vulkan · KosmicKrisp** desktop graphics.
With **OpenGL 2.1 (Most compatible)**, the WineD3D / VirGL option can't run
Direct3D 10 and supports only older graphics features. See
[All routes](HOW_IT_WORKS.md#all-routes).

### Route selection and Library limitations

What Settings shows and what a game actually used can differ:

- The Library's graphics summary for a game can show its Direct3D 11 choice
  even when the game uses another kind of graphics. **History…** shows what
  each program actually used.
- A launcher and its game can use different settings. Warframe's launcher,
  for example, uses your Direct3D 11 choice while the game itself uses
  Direct3D 12. History explains the change.
- Changing the Direct3D 11 option can clear other Advanced options. Check
  Direct3D 12 options after changing it. Changing **Desktop graphics** can
  reset more choices than the message suggests.
- A saved choice that's no longer available may be missing from its menu, and
  one broken game setting can stop the whole Library from loading. Keep the
  error message and report it; deleting game files doesn't fix it.
- Programs that choose their own graphics at run time can differ from your
  setting.

When you report a mismatch, include the game, the Limen version, the graphics
setting you chose and a diagnostics log.

### Limen asks before changing a graphics setting

When your setting is known not to work for a game, Limen asks before the game
starts; see [App settings](USER_GUIDE.md#app-settings) for
the choices. To undo a game's choices, open its **App Settings…** in the Library
and choose **Reset to Defaults**. If a setting keeps failing,
[report it](#reporting-a-problem).

If a game has a recommendation, **Use Recommended** returns it to Limen's
choice for its next launch. A recommendation can disappear after that route
fails on your Mac or becomes unavailable. Your explicit per-game choices
still take priority. A failed daily recommendations download keeps the last
copy; it doesn't stop games from starting.

## Reporting a problem

### 1. Look at the session in History

Choose **View → History…**, or select a game in the Library and choose
**…** → **History…**. A session that didn't end normally offers
**Try Again…** → **Play with Diagnostics**, which collects extra information
for one launch. See [History](USER_GUIDE.md#history).

### 2. Collect logs

Run just that game in [diagnostics mode](USER_GUIDE.md#diagnostics-mode-for-one-game)
while you make the problem happen. Detailed logs slow games down, so switch
back afterwards. The logs are saved on your Mac in:

```text
~/Library/Application Support/Limen/machines/default/game-logs/
```

In Finder, choose **Go → Go to Folder…** and paste that path.
[Where Limen keeps its data](USER_GUIDE.md#where-limen-keeps-its-data) says
what each folder holds, including Limen's own logs.

> **Warning.** Check logs before you share them. They can contain your Mac
> user name, folder names and Steam account or player names. Remove anything
> you don't want to share.

### 3. Make a report

An early exit without a game frame is recorded as a launch failure. A nonzero
game exit is a game failure even when Windows supplies no exception code.
Stopping Limen deliberately remains an interruption. These outcomes help the
anonymous compatibility totals distinguish a refusal to start from normal play.

Choose **Help → Report a Problem…**, or select a game in the Library and
choose **…** → **Report a Problem…**. Add a description and, if useful, an
image with **Include a Screenshot** (Limen doesn't take one for you), then
choose **Preview Report**. Limen removes common personal details from the
text and shows **Review Your Report**. Recent logs may include activity from
other games, and a screenshot's contents aren't scrubbed, so check the whole
report and image. **Details…** shows exactly what's sent.

Choose **Send Report** to send it to the Limen developers. Limen shows a
report ID, such as `7KQ3M-X9TWD`; quote it if you open an issue about the
problem. Sent reports, logs included, are read only by the developers and
deleted after 30 days. Sending a report doesn't need summary sharing turned
on.

To keep a copy instead, or with no internet connection, choose
**Save Report…**. A saved report stays on your Mac until you share it
yourself.

### 4. Send it

When the project's public issue tracker is available, open one issue per
problem and include:

1. Your Limen version (in Finder, select Limen and choose **File → Get Info**).
2. Your Mac model, chip, memory and macOS version.
3. The game (its Steam name or app number) and how you started it.
4. The game's graphics setting, and any Settings or launch options you
   changed.
5. What you expected, what happened, and how far the game got.
6. The diagnostics logs (zipped), your saved report, and a screenshot if
   something looked wrong.

For security problems, follow [Security](../SECURITY.md) instead.
