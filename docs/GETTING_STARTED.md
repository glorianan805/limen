# Getting started

Limen lets you play Windows games from Steam on a Mac with Apple silicon.
This page takes you from download to your first game in about five steps.

## What you need

- A Mac with Apple silicon (M1 or later). Intel Macs aren't supported.
  Limen doesn't need Rosetta.
- macOS 26 or later.
- An internet connection for setup, Steam and game downloads.
- Free storage. Setup needs about 7 GB free: Limen itself takes about 5 GB,
  and the rest keeps room for your Mac. The game disk starts at about 34 GB,
  which fits Steam and a small game, but it only uses the Mac space that's
  actually filled. You can make it bigger in Settings before installing
  larger games. Updates need extra room, so keep some space free.
- Enough memory for macOS and your games. Limen always leaves some for macOS;
  see **Memory** in [Settings explained](USER_GUIDE.md#general).

Limen is a pre-release and has mostly been tested on recent high-end Macs.
Reports from other models are especially welcome.

## 1. Install Limen

1. Open the Limen disk image and drag **Limen** to **Applications**.
2. Open Limen from Applications.

If macOS says it can't check Limen for malicious software, open
**System Settings → Privacy & Security**, scroll down and choose
**Open Anyway** next to the message about Limen. Only do this for a copy you
downloaded from Limen's official release page. Never turn off macOS security
protections to run a copy from somewhere else.

## 2. Set up

The first time Limen opens, it asks **Help improve Limen?**: whether to share
anonymous summaries of how games run. Choose **Share** or **Don't Share**. You
can change your answer later in Settings (see
[Sharing anonymous summaries](USER_GUIDE.md#sharing-anonymous-summaries)).

Next, Limen downloads and checks the software it needs to run your games.
This can be several gigabytes. Progress shows how much has arrived. If your
connection drops, Limen keeps what it already has: choose **Try Again** (or
**Resume**, if you paused setup). **Details…** shows what went wrong if you
need help.

When the window says **Limen is ready**, choose **Start**. The Linux desktop
opens inside the Limen window.

## 3. Play your first game

1. Click **Steam** in the dock at the bottom of the desktop. The first time,
   Steam downloads its client from Valve (about 1 GB).
2. Sign in to Steam.
3. Install a Windows game from your library, then choose **Play**.

The first launch of a game can take several minutes while its graphics are
prepared, and it may stutter in new areas. Later launches are usually faster.
Check [Games and compatibility](COMPATIBILITY.md) to see which games have
been tried.

## 4. Get your mouse back

While you play, Limen keeps the mouse and keyboard. Press
**Command–Escape** to give them back to your Mac. Click inside the Limen
window to return to the game. [Keyboard and mouse](USER_GUIDE.md#keyboard-and-mouse)
lists every shortcut.

## 5. Finish safely

1. Save your game and quit it.
2. Wait for Steam to finish syncing your saves.
3. Right-click **Steam** in the dock and choose **Quit Steam**.
4. Press **Command–Q** to quit Limen. Wait until it has shut down before you
   turn off your Mac.

Quitting this way keeps your game disk healthy. If Limen is stopped suddenly,
it asks you to check the disk before you can play again; see
[Shutting down safely](USER_GUIDE.md#shutting-down-safely).

## What next

- [Using Limen](USER_GUIDE.md): the desktop, the Library, settings for one
  game, sharing files and every setting.
- [Troubleshooting](TROUBLESHOOTING.md): what to do when a game doesn't
  start, draws incorrectly or runs slowly, and how to report a problem.
- [How it works](HOW_IT_WORKS.md): what Limen does behind the scenes.
