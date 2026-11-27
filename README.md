# Limen

Limen lets you play Windows games from Steam on a Mac with Apple silicon.
It opens a small Linux desktop inside a Mac window, with Steam ready to sign
in, and runs your Windows games there. You don't need Windows, Rosetta or a
separate virtual machine app.

> **Pre-release.** Limen is experimental. Some games don't start, draw
> incorrectly or pause while preparing graphics. Online games with
> kernel-level anti-cheat are not expected to work. Don't use Limen for
> anything you can't afford to lose.

## Requirements

Limen needs a Mac with Apple silicon running macOS 26 or later, an internet
connection, and room for your games. [What you need](docs/GETTING_STARTED.md#what-you-need)
has the details.

## Get started

Public downloads aren't available yet. When an official pre-release is out,
[Getting started](docs/GETTING_STARTED.md) takes you from download to your
first game. To compile Limen yourself, see
[Building from source](docs/BUILDING.md).

## Documentation

- [Getting started](docs/GETTING_STARTED.md): install Limen and play your
  first game.
- [Using Limen](docs/USER_GUIDE.md): the desktop, the Library, settings for
  one game, sharing files, the display, updates and every setting.
- [Games and compatibility](docs/COMPATIBILITY.md): which games have been
  tried, and what the results mean.
- [Troubleshooting](docs/TROUBLESHOOTING.md): fixes for common problems, and
  how to report a new one.
- [How it works](docs/HOW_IT_WORKS.md): the Linux system, Proton and the
  graphics routes, for the curious.
- [Building from source](docs/BUILDING.md), [Contributing](CONTRIBUTING.md),
  [Security](SECURITY.md) and the [Changelog](CHANGELOG.md).

## Licence and credits

Limen's own code is available under [MIT or Apache-2.0](LICENSE), your
choice. Limen builds on many other projects, which keep their own licences;
their notices and source requirements apply separately.

[fxgl/steamac](https://github.com/fxgl/steamac), by FX GAMES FZ LLC and the
recorded patch authors, contributed the sparse-residency, large query-pool
and diagnostic work adapted for Limen's KosmicKrisp/Venus graphics path, and
the kernel-based host file-descriptor limit policy. The original patch
authors are kept and the pinned source is credited in every adopted patch.
steamac is distributed under Apache-2.0; its Mesa and virglrenderer changes
keep their MIT file licences. See [its notices](docs/third-party/steamac/README.md)
for individual authors, origins and licences.
