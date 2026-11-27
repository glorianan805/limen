# Using Limen

This guide covers everyday use: the desktop, Steam, the Library, settings
for one game, sharing files, the display, the keyboard, updates and storage.
New to Limen? Start with [Getting started](GETTING_STARTED.md). If something
goes wrong, see [Troubleshooting](TROUBLESHOOTING.md).

A few words used throughout:

- **Desktop**: the Linux desktop shown inside the Limen window. Steam and your
  games run there.
- **Game disk**: the file on your Mac that holds the desktop, Steam, your
  games and their saves.
- **Graphics setting**: how a game's graphics are turned into something your
  Mac can draw. You rarely need to change it. [How it works](HOW_IT_WORKS.md#graphics-routes)
  explains the options.

## Contents

- [The Limen window](#the-limen-window)
- [The Linux desktop](#the-linux-desktop)
- [Playing games with Steam](#playing-games-with-steam)
- [Library](#library)
- [App settings](#app-settings)
- [Running a Windows program without Steam](#running-a-windows-program-without-steam)
- [History, reports and privacy](#history-reports-and-privacy)
- [Shared folders and clipboard](#shared-folders-and-clipboard)
- [Display, full screen and Retina](#display-full-screen-and-retina)
- [Keyboard and mouse](#keyboard-and-mouse)
- [Shutting down safely](#shutting-down-safely)
- [Updating Limen](#updating-limen)
- [Disk space](#disk-space)
- [Where Limen keeps its data](#where-limen-keeps-its-data)
- [Uninstalling](#uninstalling)
- [Settings explained](#settings-explained)

## The Limen window

The toolbar at the top of the Limen window has:

| Button | What it does |
| --- | --- |
| **Desktop** | Shows the Linux desktop |
| **Windows** | Switches to another open window |
| **Close Window** | Closes the front window. If it doesn't close, Limen offers **Force Quit**, which also closes that app's other windows |
| **Library** | Opens your list of games and apps |
| **Start** | Starts the desktop when it isn't running |
| **Mouse Capture** | Keeps the mouse and keyboard inside Limen. Press **Command–Escape** to get them back |
| **Sound & Brightness** | Opens Limen's volume and brightness controls (not your Mac's) |
| **Full Screen** | Fills the screen |
| **Settings** | Opens Limen's Settings |
| **Shut Down** | Shuts down Limen |

## The Linux desktop

The desktop is a small Linux system made for running Steam.

- **Top bar**: an **Apps** menu on the left, the open windows, a clock, and
  **Quick Settings** for sound, brightness, network and shutting down.
- **Dock** (bottom): **Steam**, **Browser**, **Files** and **Terminal**. Click
  an icon to open or switch to the app. Right-click it for more choices, such
  as **New Window**, **Hide**, **Close** or **Quit**. A small line under an
  icon means the app is running.
- **Desktop icons**: files and shortcuts in the desktop's `Desktop` folder.
  It starts empty.
- **Files**: a file manager. Your shared Mac folders are under
  `Mac/Shared` in your home folder.
- **Terminal**: a Linux command line. There is no administrator (`sudo`)
  access.
- **Browser**: Chromium. It's fine for reading and downloads, but slower than
  a browser on macOS.

## Playing games with Steam

1. Click **Steam** in the dock and sign in. The first time, Steam downloads
   its client from Valve (about 1 GB), so you need an internet connection.
   If the download is interrupted, open Steam again to continue.
2. Install a Windows game as usual.
3. Choose **Play**.

Limen runs Windows games through its own copy of Proton, called
**Limen Proton 11**. Steam uses it for every game automatically, including
games that also have a Linux version. Steam also lists Valve's own Proton
versions; those don't work in Limen. If you change a game's compatibility
tool (Steam → the game → **Properties** → **Compatibility**), choose
**Limen Proton 11** or an entry marked `(ARM64)`.

Steam's own window can feel a little slow, because it's drawn without the
graphics card. Games are not affected.

When you're done, save and close the game and let Steam finish syncing. Then
right-click Steam in the dock and choose **Quit Steam** (it's also in the menu
you get by right-clicking the desktop). Closing Steam's window leaves it
running in the background. If Steam gets stuck while closing, Limen stops it
after a short wait. Steam's own **Exit** menu can leave it open; use
**Quit Steam** instead. When a game quits, Limen also closes known publisher
launchers that the game started, after a short wait. Steam stays open.

If you change a game's compatibility tool and Steam picks one Limen can't use,
Limen shows "Choose Another Proton Version".

### What to expect

- **First launches are slow.** A game's graphics (its *shaders*) are prepared
  the first time they're used. A game can take minutes to reach its menu and
  can stutter in new areas. Later launches are usually faster, but a second
  launch isn't guaranteed to be fully prepared.
- **Let Steam's "Processing Vulkan shaders" finish when you can.** It prepares
  graphics before you play, so there are fewer pauses later. Large downloads
  can take a long time; **Skip** starts the game sooner but may stutter more.
  See [Troubleshooting](TROUBLESHOOTING.md#steams-processing-vulkan-shaders-is-extremely-slow-or-stuck-at-0).
- **Steam Launch Options work.** You can set options for one game in Steam's
  **Launch Options** box, for example `VKD3D_FEATURE_LEVEL=12_1 %command%`
  (see [Troubleshooting](TROUBLESHOOTING.md#gpu-not-supported-or-direct3d-12-feature-level-12_1-required)).
  Options that would switch a game's graphics setting are ignored; use the
  game's [App settings](#app-settings) in Limen.
- **Anti-cheat games are not expected to work.** See
  [Games that are unlikely to work](COMPATIBILITY.md#games-that-are-unlikely-to-work).
- **Controllers.** Connect an Xbox, DualSense or MFi controller to your Mac
  with Bluetooth or USB, then bring Limen's window to the front. Limen passes
  up to four controllers to Steam and games while its window is active; check
  Steam → **Settings** → **Controller**. If one doesn't appear, disconnect it
  and connect it again. Vibration isn't supported yet.
- **Linux versions of games (optional).** Settings → General → **Linux Games**
  → **Download** adds support for running a game's Linux version instead. In
  that game's settings, **Version** then offers **Linux**. **Windows
  (Recommended)** stays the default.

### Wait for graphics preparation before a game starts

With **Faster shader preparation** on (the default), Limen already prepares
graphics recorded from your own earlier sessions of a game before it starts.
To also use Steam's downloaded graphics, add this to the game's
**Launch Options** in Steam:

```text
LIMEN_SHADER_PRECOMPILE=available %command%
```

`available` uses both your own recordings and Steam's downloads. `recorded`
uses only your own recordings, and `off` prepares nothing before the game
starts. If there's nothing to prepare, the game starts as usual. New areas can
still pause during play. Remove the option to go back to normal.

### Diagnostics mode for one game

Limen keeps game logs short by default, because detailed logs can slow a game
down. To collect detailed logs, run just that game in diagnostics mode while
you make the problem happen:

- **Steam games:** right-click the game → **Properties** → **Compatibility**,
  tick "Force the use of a specific Steam Play compatibility tool" and choose
  **Limen Proton 11 (Diagnostics)** instead of **Limen Proton 11**. Play until
  the problem happens, then switch back.
- **`.exe` and `.msi` files:** right-click the program and choose
  **Open With** → **Run with Diagnostics**. A double-click still runs it
  normally.
- **Steam game icons on the desktop** start the game through Steam, so they
  use the tool chosen in the game's Compatibility properties.

Only that game is affected, and it uses the same graphics settings as normal.
If neither Diagnostics entry is there after an update, quit and reopen Steam
once. As a last resort, turn on Settings → Advanced → **Detailed app logs**
for every app, and turn it off afterwards. The logs are saved on your Mac (see
[Where Limen keeps its data](#where-limen-keeps-its-data)).
[Reporting a problem](TROUBLESHOOTING.md#reporting-a-problem) says what to
send.

## Library

Choose **View → Library…** (**Command–L**) or **Library** in the toolbar.
Every game and app is listed with its icon and a short status, such as when
you last played it, **Running**, **Downloading**, **Needs setup** or
**Missing**. Type in **Search** to filter the list. It updates by itself when
Steam installs or removes a game.

Select a game to see when you last played it, your total play time, its size
and its graphics setting. **Play** (or Return, or a double-click) starts it.
If Limen isn't running yet, **Play** starts it first; apps you added yourself
need Limen to be running. The **…** menu has **History…**,
**Report a Problem…** and **Windows Components…** for that game.

**Add App…** at the bottom of the list lets you choose a Windows app,
installer or shortcut. Adding an app doesn't start it. Windows programs you
open outside Steam also appear once Limen has seen them run.

- **Needs setup**: Limen found an install record but not the program. Select
  it and choose **Choose App…**.
- **Missing**: the program is no longer where it was. Moving a program creates
  a new entry; updating it in place keeps its settings.

## App settings

Select a game in the Library and choose **App Settings…** to open its
**App Settings**. Changes apply the next time the game starts. If it's
running, the window says so.

- **Graphics** lists the kinds of graphics the game was seen using. Each menu
  starts on **Default**, which names what the game uses now, for example
  **Default (DXVK · KosmicKrisp)**. Choose **All Graphics Types** to see the
  rest. A coloured dot marks anything you changed for this game.
- **Performance** has **Faster shader preparation** (on by default) and
  [Cold-scene effects](#cold-scene-effects). Steam games also have
  **Share Shaders**, which follows Limen Settings unless you change it; see
  [Prepared shaders](#prepared-shaders).
- **Advanced** has rarely needed choices: reporting a different graphics card,
  Direct3D 12 compatibility claims, **Extra shader preparation** (leave it
  off; it can add pauses) and finer control of cold-scene effects. It opens by
  itself if one of them is changed.

When a recommendation is available, the sheet says which settings it uses
and whether Limen tested them or players reported them working. **Use Limen
Settings** uses the recommendation; your explicit per-game choices take
priority. **Use Recommended** removes those choices and returns to Limen's
recommendation. Changes apply on the next launch.

Limen prefers players' working settings once they have at least 20 sessions,
then its tested list, then smaller public results. It ignores settings that
this version or your Mac can't use, and routes that failed for this game on
your Mac. Without a recommendation, the game uses your global settings.
Frame-rate bands describe reported sessions; reaching a menu doesn't prove
that a game plays well for a whole session.

**Reset to Defaults** removes this game's changes. Your saves and Windows
setup stay. These settings also apply to Windows programs started outside
Steam, and they survive Limen updates. The desktop, browser, Files and Steam
itself don't use them.

If a graphics setting is known not to work for a game, or failed for it
before, Limen asks before the game starts, for example
"*Game* May Not Run with DXMT": choose **Use …** to switch to the suggested
setting, or **Keep …** to keep yours. Tick **Remember for this app** to save the answer for this game;
otherwise it applies to this launch only. If a setting can't run the program
at all, Limen says "*Game* Needs Another Setting": choose **Open Settings…**
to change it, or **Keep Settings** to cancel this launch. Some games use more
than one version of Direct3D, so a setting such as DXMT can stop a game that
also needs Direct3D 12.

**History…** shows the graphics each program in a past session actually used.
The Settings sheet shows what the next launch will use.

If a game offers its own renderer setting, choose that inside the game too.
Limen's graphics settings control how that renderer runs. For Path of Exile,
follow the [DirectX11 instructions](TROUBLESHOOTING.md#known-problems-with-specific-games).

### Prepared shaders

**Download Prepared Shaders** is on by default in Limen Settings. It gets
shaders other players already prepared, so games stutter less the first time
you play. Downloads and preparation run in the background; **Play** stays
available. A game started before preparation finishes runs normally.

When a matching package exists, the game's Library detail shows **Preparing
shaders…** with a percentage, **Shaders ready**, or **Shaders partly ready**.
No label appears when there isn't a matching package. Ready means the package
finished preparing, not that it covers every scene. New areas can still need
shaders. Packages match the game's build and graphics settings; changing them
can require more preparation. Only signed packages prepared and checked by
Limen's curator are used. Final preparation happens on your Mac.

The first packages cover captured startup shaders for Warframe, Resident Evil
Revelations Demo, Shadow of the Tomb Raider Trial, Detroit Demo, Black Myth's
benchmark and Dota 2 on the default graphics paths. Availability depends on
your installed game build; a menu capture doesn't cover unseen gameplay.

**Share Shaders** sends the shaders your games prepare on your Mac so other
players can get them. Nothing personal is included. It's on by default in
Limen Settings, and a game's **App Settings** can set it to **Off** or **On**
for that game; **Default** follows Limen Settings. Shared recordings
include the game's program name and the graphics features it requested. They
are checked before upload and kept privately for the curator to rebuild and
verify; they are never served directly to other players. Unused uploads are
deleted after 30 days. Turning it off stops pending shader uploads for those
games.

### Cold-scene effects

When a game reaches a new area, some effects need preparing before they can
be drawn. **Cold-scene effects** decides what happens meanwhile:

| Choice | What happens |
| --- | --- |
| **Skip until ready** (default) | The game keeps going; a new effect may appear a moment late |
| **Wait briefly, then skip** | Waits up to the **Wait limit** (10 ms at first) before skipping the effect |
| **Off** | Waits for every effect, so you may see short freezes instead |

**Protect one-off effects** (Advanced) waits for effects that appear only
briefly, such as explosions; it can keep some stutter. **Skip visibility-tested
effects** (Advanced, off by default except for Warframe) can reduce more
pauses, but objects may briefly disappear. Restart the game after changing these. History shows which
choice a session used. Only games use these settings; the desktop, browser,
Files and Steam's own window always draw everything. For symptoms and what to
change, see [Fixing a game with its own settings](TROUBLESHOOTING.md#fixing-a-game-with-its-own-settings).

## Running a Windows program without Steam

Double-click a Windows `.exe` or `.msi` file in Files or on the desktop. It
opens with **Run with Limen**. Download installers with the browser (they go
to `Downloads`) or copy them in through a [shared folder](#shared-folders-and-clipboard).
Only run programs from sources you trust.

- Each folder of programs gets its own simulated Windows setup, so an
  installer and the game it installs share one. A program inside a Steam
  game's folder uses that game's setup.
- Limen detects which kind of graphics the program uses and applies your
  settings for it.
- If the program quits unexpectedly, Limen shows "*program* quit
  unexpectedly." with **Play Again**, **Show Details** and **OK**.

To collect detailed logs for one program, use
[diagnostics mode](#diagnostics-mode-for-one-game).

## History, reports and privacy

### Sharing anonymous summaries

The first time Limen starts, before it prepares anything, it asks "Help
improve Limen?": "Share anonymous summaries of how games run, so we know which
ones need work. You can change this anytime in Settings." Choose **Share** or
**Don't Share**; pressing Return or Escape picks neither. Change the answer
later in Settings → General → **Share anonymous summaries**.
**What Limen shares** → **Show Details…** lists exactly what is and isn't sent.

If you choose Share, each game session's summary is sent after the game
ends. Summaries carry no account details, serial numbers, file names or logs,
and the service keeps no addresses. They include your chip family, a rounded
memory class, macOS major version, coarse performance conditions and Limen's
health and shader-wait counts. Missing measurements stay empty. To limit
misuse, it turns your internet address into an anonymous code that changes
every day. Totals for each game, such as which settings work and how often it
crashes, are public once at least five sessions from at least three senders
used the same settings. Individual summaries are deleted after 30 days; daily
totals after two years. Builds without an upload destination never send
anything. Problem reports are separate from these summaries, and nothing in a
report is sent automatically.

Builds with the service address also download one document of recommended
settings for all games, at most once a day, even when **Don't Share** is
selected. The request sends no game choice or player details. The service
sees your internet address to limit requests but doesn't keep it. Downloads
happen in the background; if one fails, Limen keeps its last copy and its
shipped tested list.

They also fetch community compatibility totals and, when **Download Prepared
Shaders** is on, a signed package index and matching shader packages. These
background downloads don't depend on sharing summaries. Per-game **Share
Shaders** controls recording uploads separately.

### History

Choose **View → History…** to see past sessions, even with the desktop
closed. In **Library**, select an app and choose **…** → **History…** to see
just its sessions. Each entry shows when it ran, how long it lasted, what
happened and the graphics each program actually used. Frame rate appears when
available. Desktop redraws never count as game
frames. A game can be recorded as crashed even if it closed before showing a
window.

History shows a small local trend of frame rate and outcomes with the Limen
version and settings used. Choose **Rate…** on a session for **Perfect**,
**Playable**, **Issues** or **Broken**. Ratings stay on your Mac when sharing
is off; with sharing on, eligible ratings join that session's anonymous summary.
You can change a shared rating for seven days.

After a game runs for at least two minutes, a small **How did <game> run?**
panel can appear at the bottom of Limen. It appears at most once per game per
day, only with summary sharing on, and never over a running game. Choose one
of the same four ratings, close it, or ignore it; it closes after a minute or
when you click elsewhere in Limen.

When a session didn't end normally, for example after a crash, a stall or a
failed start, open it and choose **Try Again…**. **Play with Diagnostics**
collects extra information for one launch of that game; the request expires
after five minutes. **Change Graphics…** appears when another supported
choice is available; you choose the setting before playing again. Close the
game first if it's still running. **Try Again…** needs the game to be listed
in Library.

### Problem reports

Choose **Help → Report a Problem…**, or **…** → **Report a Problem…** for the
selected app in Library. You review the report, then send it to the Limen
developers or save it on your Mac.
[Make a report](TROUBLESHOOTING.md#3-make-a-report) walks through it.

## Shared folders and clipboard

**Shared folders** let the desktop and its games use Mac folders directly;
the files stay on your Mac. In Settings → **Sharing**, choose **Add Folder…**.
Each folder appears in the desktop under `Mac/Shared/<name>` in your home
folder (also `/mnt/mac/Shared/<name>`). You can share up to 8 folders.
Set **Access** to **Read Only** where you can, so games can't change the
files. Only share folders a game needs, and check your sharing and clipboard
settings before running unfamiliar software.

Changes reach a running desktop within about a second. After **Remove**, a
file that is already open can stay readable until it's closed; shut down
Limen first if you need all access to end at once.

**Clipboard** shares copied text only (up to 64 KB), and it's **Off** by
default. In Settings → General → **Clipboard**, choose **Mac → Limen**,
**Limen → Mac** or **Both Directions**. It applies right away; copy the text
again after changing it. In the desktop, paste with **Command–V** or
Ctrl+Shift+V. In Terminal, Ctrl+Shift+C copies and Ctrl+C still stops a
program.

## Display, full screen and Retina

- **Resizing**: with **Window resizing** set to **Match Window Size** (the
  default), drag the edge of the Limen window and the desktop changes to match
  when you let go. With **Fixed Resolution**, the desktop keeps the
  **Resolution** you chose and the window can't be resized.
- **Full-screen games**: resizing the Mac window scales the picture while the
  game keeps its own display mode. When a game changes mode, your window keeps
  its size and black bars keep the picture's shape. The desktop follows the
  window again after the game leaves full screen.
- **Game windows larger than the desktop**: a game window too big to fit
  below the desktop bar with its title bar opens full screen, so nothing is
  cut off. Smaller game windows keep their title bar. To play in a window,
  choose a smaller window size in the game, or make the Limen window larger
  first. A game you switch back to windowed stays windowed.
- **Full screen**: choose **View → Toggle Full Screen** (Control–Command–F) or
  **Full Screen** in the toolbar. The Mac menu bar, Dock and toolbar hide.
  **Start in** can open Limen in full screen.
- **Retina**: **Interface scale** → **Retina (2×)** makes text and controls
  sharper. A game's own resolution and scaling can differ. **Standard (1×)**
  is the default.
- **Refresh rate**: **Display refresh** (30, 60 or 120 Hz) applies right away.
  It doesn't change your Mac display's own setting.
- Limen shows one desktop in one window; multiple displays aren't supported.

**Resolution**, **Interface scale**, **Window resizing** and **Start in**
apply the next time Limen starts.

## Keyboard and mouse

Click inside the desktop to send the mouse and keyboard to it. Extra mouse
buttons and horizontal scrolling work too.

| Shortcut | What it does |
| --- | --- |
| Command–Escape | Give the mouse and keyboard back to macOS (also **View → Release Mouse and Keyboard**) |
| Control–Option | Also gives back a captured pointer |
| Control–Command–F | Toggle full screen |
| Command–, | Open Settings |
| Command–L | Open the Library |
| Shift–Command–P | Show the performance overlay |
| Command–Q | Quit Limen; the desktop shuts down cleanly first |

Switching to another Mac app also gives the mouse and keyboard back.

**How Mac keys work in the desktop**: Command acts as Ctrl, Option acts as
Alt, and Control stays Control, so Command–C and Command–V copy and paste.
No Mac key sends the Windows key; use **Desktop** and **Windows** in the
toolbar instead. Limen's own shortcuts (Command–, Command–L, Command–Q) stay
with the Mac app.

Inside the desktop:

| Shortcut | What it does |
| --- | --- |
| Option–Tab, Option–Shift–Tab | Switch windows (Command–Tab stays with macOS) |
| Option–F4 | Close the window |
| Option-drag | Move a window |
| Option-right-drag | Resize a window |

If the window switcher stays open after Option–Tab, press Space.

## Shutting down safely

Shut down Limen before you turn off, restart or log out of your Mac:

- Press **Command–Q**, choose **Shut Down** in the toolbar, or close the Limen
  window. Limen shows "Shutting Down…" while the desktop closes.
- Or, in the desktop, open **Quick Settings** in the top bar and choose
  **Shut Down…** → **Shut Down**. Open apps quit.

If shutdown takes longer than about 30 seconds, Limen offers **Force Stop**.
When you quit Limen, it waits up to 45 seconds and then stops by itself.
Waiting is safer: a forced stop can interrupt files being saved, and Limen
then asks you to check the disk before you can play again (see
[Limen asks to check or recover the disk](TROUBLESHOOTING.md#limen-asks-to-check-or-recover-the-disk)).

## Updating Limen

In **Settings → General → Updates**, choose an **Update channel**:
**Stable** (the default), **Beta** or **Alpha**. Beta and Alpha get early
releases.

Choose **Check for Updates…** to look for a new version. **Check at startup**
is off at first; turn it on to have Limen check each time it opens. Downloads
always need your approval, and Limen never installs an update by itself.

To update, replace Limen in Applications with the new version and open it.
If the new version brings new supporting software, Limen shows
"Updating Limen…" and updates your game disk **in place**: your home folder,
Steam, installed games and saves stay. Large disks can take several minutes;
don't quit during the update. If an update is interrupted, Limen finishes or
repairs it the next time it opens. Updates never touch your games, but keep your own
backup of any saves that Steam doesn't sync.

**Keep a backup before updates** (Settings → General, off by default) keeps
one space-saving copy of the game disk from before the update. Limen removes
it once the updated disk has started and shut down cleanly. There is no
**Restore Backup** button yet.

## Disk space

- The game disk starts at about **34 GB**. To make room for more games,
  choose a larger **Disk size** in Settings → General before installing them.
  It applies the next time Limen starts.
- The disk file only uses the Mac space that's actually filled, not its full
  size, so its size can be more than your Mac has free, up to the size of
  your Mac's drive. Growing it needs just 1 GB free on your Mac. Space freed
  inside the desktop is returned to your Mac over time.
- The disk can **only grow**; it can't be made smaller.
- Limen warns you when less than about 2 GB is free on your Mac. At about
  1 GB free it pauses and says "Your Mac is almost out of space," so your Mac
  keeps room to work. Free up space and choose **Resume**.

## Where Limen keeps its data

Everything is in `~/Library/Application Support/Limen`. To open it, choose
**Go → Go to Folder…** in Finder and paste that path.

| Folder or file | What it holds |
| --- | --- |
| `preferences.toml` | Your Settings |
| `games/` | Settings for each game |
| `runtime/` | Limen's installed supporting software |
| `machines/default/` | Your game disk, the optional update backup, and the folders below |
| `machines/default/game-logs/` | Game logs and crash records: `proton` has game logs and `launcher` has Limen's launch records. Crash records are kept even with short logs |
| `machines/default/dependency-downloads/` | Windows components downloaded for your games |
| `app-updates/` | Downloaded Limen updates |
| `Sessions/` | Past sessions shown in History |
| `TelemetryPending/` | Anonymous summaries waiting to be sent; removed after 7 days or when you stop sharing |
| `telemetry-consent.json` | Your sharing choice |
| `Logs/` | Limen's own logs. Settings → Advanced → **Saved logs** → **Show in Finder** opens them |
| `DeveloperAccess/` | Developer access files, if turned on |

Downloads in progress are in `~/Library/Caches/Limen`.

## Uninstalling

Uninstalling deletes your game disk, including installed games and any saves
that Steam doesn't sync. Copy anything you want to keep to a shared Mac folder
first.

1. Quit Limen.
2. Move **Limen** from Applications to the Trash.
3. Delete `~/Library/Application Support/Limen` and `~/Library/Caches/Limen`.

## Licences and third-party notices

Limen's own code is available under MIT or Apache-2.0, your choice. Bundled
graphics drivers, tools and Linux programs keep their own licences. To read
them, Control-click Limen in Finder, choose **Show Package Contents**, and
open `Contents/Resources/third-party/notices/THIRD_PARTY_NOTICES.md`. In the
desktop, the same file is
`/usr/local/share/limen/third-party/THIRD_PARTY_NOTICES.md`.

## Settings explained

Open Settings with **Command–,** (Limen menu → **Settings…**). Changes are
saved automatically. Most hardware and display settings apply the next time
Limen starts (shut it down and open it again). Graphics settings apply to
programs you open next.

When Limen first starts, it picks CPU cores and memory from your Mac: 4 cores
on M1–M5 Macs with up to 10 cores, otherwise all but two (at most 8), and
about half of your memory (between 8 and 16 GB; 3.5 GB on 8 GB Macs), always
leaving enough for macOS. Games' graphics memory comes out of the same
memory, so it's sized alongside it. You can change all three. Limen never changes your
saved settings by itself, even after an update.

### General

Controls are grouped under Hardware, Connections, Storage, Updates and
Privacy. Hover over an unavailable control for a short explanation.

| Setting | What it does | When to change it |
| --- | --- | --- |
| **CPU cores** | Processor cores Limen can use. Two always stay with macOS. | Lower it if macOS feels slow while playing; raise it for demanding games. |
| **Memory** | Memory Limen can use. 4 GB or a quarter of your Mac's memory, whichever is more, always stays with macOS. | Raise it if games run out of memory; lower it if your Mac slows down. |
| **Graphics memory** | How much memory games may use for graphics. Macs share one pool of memory between Limen and graphics, so **Automatic** uses what Memory and macOS leave (2 GB on an 8 GB Mac, 4 GB on 16 GB). Settings only offers sizes that leave macOS enough. Next start. | Lower it if your Mac slows down or swaps during games; raise it if a game's textures look blurry and your Mac has memory to spare. |
| **Internet access** | Network access for games, downloads and the browser. On by default. Next start. | Turn off to play offline. |
| **Sound** | Plays the desktop's sound through your Mac. On by default. Next start. | Turn off to rule out sound problems. |
| **Clipboard** | Shares copied text; see [Shared folders and clipboard](#shared-folders-and-clipboard). **Off** by default. | To copy and paste between your Mac and the desktop. |
| **Disk size** | The largest size the game disk can grow to. Type a size in GB or TB, or use the arrows. | When games need more room. You can't make it smaller later. |
| **Keep a backup before updates** | Keeps one copy of the game disk during an update, removed after Limen next shuts down normally. Off by default. | If you want an extra copy while updating. |
| **Free up space** | **Delete Backup** removes the update backup; **Free Up Space…** removes older versions of the disk. | To get Mac space back after an update. |
| **Cleanup** | **Retry Cleanup** runs storage cleanup again. | Only if cleanup reported a problem. |
| **Linux Games** | **Download** adds support for games' Linux versions. | If you want to try a game's Linux version. |
| **Update channel**, **Check at startup**, **Check now** | See [Updating Limen](#updating-limen). | |
| **Share anonymous summaries** | Your answer to the question Limen asks at first start. **What Limen shares** → **Show Details…** lists exactly what is and isn't sent. | Whenever you change your mind. |

### Display

| Setting | What it does | When to change it |
| --- | --- | --- |
| **Resolution** | Desktop size: 1280 × 720 (default), 1920 × 1080 or 2560 × 1440. Next start. | Choose a larger size for a large display, especially with **Fixed Resolution**. |
| **Interface scale** | **Standard (1×)** (default) or **Retina (2×)**. Next start. | Retina for sharper text and controls. |
| **Start in** | **Windowed** (default) or **Full Screen**. Next start. | If you always play full screen. |
| **Window resizing** | **Match Window Size** (default) or **Fixed Resolution**. Next start. | **Fixed Resolution** if a game misbehaves when the desktop size changes. |
| **Display refresh** | 30, 60 (default) or 120 Hz. Applies right away. | 120 Hz on a ProMotion display; 30 Hz to save power. |

### Graphics

One menu for each kind of graphics a game can use: **Direct3D 8**,
**Direct3D 9**, **Direct3D 10**, **Direct3D 11**, **Direct3D 12**, **OpenGL**
and **Vulkan**. Each lists the options that work with your current desktop.
Changes apply to programs you open next; running programs keep their
setting. Leave these alone unless a game has a problem. To change one game
only, use its [App settings](#app-settings). The options are explained
in [How it works](HOW_IT_WORKS.md#graphics-routes).

**Desktop graphics** (under **Limen desktop**) chooses how the desktop itself
is drawn: **Vulkan · KosmicKrisp** (the default) or **OpenGL 2.1 (Most
compatible)**. Builds that include Apple OpenGL also offer the experimental
**OpenGL 4.1 · Apple OpenGL**. Changing it needs a restart and
may reset graphics settings that don't work with the new choice; Limen tells
you if it does.

### Sharing

**Shared folders** lists the Mac folders the desktop can see, with **Access**
(**Read and Write** or **Read Only**) for the selected folder, and
**Add Folder…** / **Remove**. See
[Shared folders and clipboard](#shared-folders-and-clipboard).

### Advanced

**Compatibility** options apply to **every game**, not just one. Changes
apply to apps you start from then on; only **Frame buffering** waits for the
next time Limen starts. To change one game only, use the same choices under **Advanced** in
that game's [App settings](#app-settings), or its Steam
**Launch Options**, for example `VKD3D_FEATURE_LEVEL=12_1 %command%`; launch
options win over these settings.

| Setting | What it does | When to change it |
| --- | --- | --- |
| **Frame buffering** | **3 frames (smoother)** (default) or **2 frames (more responsive)** waiting to be shown. Next start. | 2 frames can make controls feel more responsive, with some risk of stutter. |
| **Frame rate** | **Match display** (default) keeps games at your display's refresh rate; **Unlimited** lets them draw as fast as they can. Applies to games you start next. | Matching the display saves battery and heat with no visible difference. Choose Unlimited if a game feels less responsive. |
| **Report a different GPU** | Makes games see an AMD Radeon RX 6800, NVIDIA GeForce RTX 3070 or Intel Arc A770 instead of your Mac's graphics. | For games that refuse to start on an unknown or Apple graphics card. |
| **Direct3D 12 compatibility** | On by default. Stricter memory handling so Direct3D 12 games can see feature level 12_0, which some need before they offer Direct3D 12. | Turn off only for a Direct3D 12 game that shows missing or flickering textures. |
| **Direct3D 12 shader model 6.6** | Tells games shader model 6.6 is available, although some of it isn't. | For Direct3D 12 games that refuse to start without it. |
| **Direct3D 12 feature level** | Claims 12.0 or 12.1 whatever the Mac supports. Effects it can't do may be missing or fail. | Last resort for a game that refuses to start. For one game, prefer launch options. |
| **Graphics debug logs** | Extra graphics logging. Off by default. | Only when asked for graphics logs; it slows things down. |

**Diagnostics** has logging and cache controls. **Saved logs** →
**Show in Finder** opens Limen's logs.

| Setting | What it does | When to change it |
| --- | --- | --- |
| **Translation cache** | Keeps translated game code until Limen restarts, up to 256 MB. Off by default. Next start. | Leave it off unless you're comparing performance. |
| **Detailed app logs** | Logs every program in detail. Off by default, when only crash records are kept. Applies the next time an app starts. | Prefer [diagnostics mode](#diagnostics-mode-for-one-game) for one game, and turn this off afterwards: detailed logs slow games down. |

### Developer tools

Developer tools are hidden. To show them, quit Limen, run
`defaults write dev.limen.vm LimenDeveloperMode -bool true` in Terminal on your
Mac, then open Limen. To hide them again, run
`defaults delete dev.limen.vm LimenDeveloperMode` and reopen Limen. Showing the
controls doesn't turn anything on, and commands and file paths never appear
in the window.

| Developer setting | What it does |
| --- | --- |
| **SSH access** | Lets you connect to the desktop with `ssh` from this Mac only (127.0.0.1, port 38722), with a key Limen creates. Next start. Off by default. Needs **Internet access**. **Connect with SSH** → **Copy Command** gives the exact command. |
| **Recovery console** | A private text console into the desktop, for when it doesn't start. Off by default. Next start. |

The **Preparing graphics** card, which shows graphics preparation over the
game, is also hidden. Turn it on with
`defaults write dev.limen.vm LimenGraphicsPreparationNotices -bool true` and
off with `defaults delete dev.limen.vm LimenGraphicsPreparationNotices`.
Debug builds show it by default. History records graphics preparation either
way.
