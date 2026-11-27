#!/usr/bin/env python3
"""Track the persistent free test games listed in config/test-games.toml.

  status   show which entries are downloaded and whether their bytes match the lock
  record   hash new downloads into config/test-games.lock.json (never overwrites
           a recorded file whose bytes changed; that needs --replace ID)
  inspect  print the PE machine type of every .exe/.dll under a directory
  download fetch each entry's [[game.download]] files that are not present yet
  extract  unpack each entry's downloads into <id>/game/ so it can run in place
  commands print the launcher command for every [[game.run]] (or one ID's)
  shortcuts write a double-clickable Linux shortcut (.desktop) per [[game.run]]
           into each game's folder, with its arguments and working folder

The store (~/LimenTestGames by default) is the folder Limen shares with the
guest, so games are run from it in place instead of being copied into disks.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shlex
import shutil
import struct
import subprocess
import sys
import tomllib
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / "config/test-games.toml"
LOCK = ROOT / "config/test-games.lock.json"
STORE = Path.home() / "LimenTestGames"

MACHINES = {0x014C: "x86 (32-bit)", 0x8664: "x64 (64-bit)", 0xAA64: "ARM64", 0xA641: "ARM64EC"}


def pe_machine(path: Path) -> str | None:
    """Return the COFF machine of a PE image, or None if it isn't one."""
    try:
        with path.open("rb") as handle:
            header = handle.read(64)
            if len(header) < 64 or header[:2] != b"MZ":
                return None
            offset = struct.unpack_from("<I", header, 0x3C)[0]
            handle.seek(offset)
            signature = handle.read(6)
    except OSError:
        return None
    if len(signature) < 6 or signature[:4] != b"PE\0\0":
        return None
    machine = struct.unpack_from("<H", signature, 4)[0]
    return MACHINES.get(machine, f"0x{machine:04x}")


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def load_manifest() -> list[dict]:
    with MANIFEST.open("rb") as handle:
        games = tomllib.load(handle)["game"]
    ids = [game["id"] for game in games]
    if len(ids) != len(set(ids)):
        raise SystemExit("duplicate game id in config/test-games.toml")
    return games


def load_lock() -> dict:
    return json.loads(LOCK.read_text()) if LOCK.exists() else {}


def downloads(game_id: str, store: Path) -> list[Path]:
    directory = store / game_id
    if not directory.is_dir():
        return []
    return sorted(p for p in directory.iterdir()
                  if p.is_file() and not p.name.startswith(".")
                  and p.suffix not in {".part", ".desktop"})


def status(store: Path) -> int:
    lock = load_lock()
    for game in load_manifest():
        files = downloads(game["id"], store)
        recorded = lock.get(game["id"], {})
        if not files:
            state = "not downloaded"
        else:
            changed = [f.name for f in files if f.name in recorded and recorded[f.name]["size"] != f.stat().st_size]
            new = [f.name for f in files if f.name not in recorded]
            state = "changed: " + ", ".join(changed) if changed else (
                "unrecorded: " + ", ".join(new) if new else "recorded")
        print(f"{game['id']:28} {state}")
    return 0


def record(store: Path, replace: set[str]) -> int:
    lock = load_lock()
    known = {game["id"] for game in load_manifest()}
    failed = False
    for game_id in sorted(known):
        for path in downloads(game_id, store):
            entry = {"sha256": sha256(path), "size": path.stat().st_size}
            previous = lock.get(game_id, {}).get(path.name)
            if previous and previous != entry and game_id not in replace:
                print(f"{game_id}/{path.name}: bytes differ from the recorded build; "
                      f"rerun with --replace {game_id} only if this is a deliberate new build",
                      file=sys.stderr)
                failed = True
                continue
            if previous != entry:
                lock.setdefault(game_id, {})[path.name] = entry
                print(f"recorded {game_id}/{path.name} {entry['sha256'][:12]} {entry['size']}")
    LOCK.write_text(json.dumps(lock, indent=2, sort_keys=True) + "\n")
    return 1 if failed else 0


# Not a browser string: SourceForge answers browsers with an HTML countdown
# page instead of redirecting to a mirror.
USER_AGENT = "LimenTestGames/1"


def resolve_url(url: str) -> str:
    """Turn an `itch:<user>/<game>/<upload>` reference into a signed URL.

    itch.io hands out short-lived download URLs for free uploads, so the
    manifest pins the upload id rather than a URL that expires in a minute.
    """
    if not url.startswith("itch:"):
        return url
    user, game, upload = url.removeprefix("itch:").split("/")
    request = urllib.request.Request(
        f"https://{user}.itch.io/{game}/file/{upload}?source=view_game&as_props=1",
        data=b"", headers={"User-Agent": USER_AGENT})
    with urllib.request.urlopen(request, timeout=60) as response:
        return json.load(response)["url"]


def fetch(url: str, destination: Path) -> None:
    partial = destination.with_name(destination.name + ".part")
    request = urllib.request.Request(resolve_url(url), headers={"User-Agent": USER_AGENT})
    with urllib.request.urlopen(request, timeout=60) as response:
        if response.headers.get_content_type() == "text/html":
            raise ValueError(f"{url} returned a web page, not the file")
        with partial.open("wb") as handle:
            shutil.copyfileobj(response, handle, 1 << 20)
    partial.rename(destination)


def download(store: Path, only: set[str]) -> int:
    """Fetch missing files; a URL already fetched for another entry is cloned.

    APFS clones (`cp -c`) share blocks, so data such as LibreQuake used by two
    entries costs its size once.
    """
    fetched: dict[str, Path] = {}
    failed = False
    for game in load_manifest():
        for item in game.get("download", []):
            destination = store / game["id"] / item["file"]
            if destination.exists():
                fetched.setdefault(item["url"], destination)
                continue
            if only and game["id"] not in only:
                continue
            destination.parent.mkdir(parents=True, exist_ok=True)
            try:
                if item["url"] in fetched:
                    subprocess.run(["cp", "-c", str(fetched[item["url"]]), str(destination)], check=True)
                    print(f"cloned  {game['id']}/{item['file']}")
                else:
                    print(f"fetching {game['id']}/{item['file']} ...", flush=True)
                    fetch(item["url"], destination)
                    print(f"fetched {game['id']}/{item['file']} {destination.stat().st_size}")
                fetched[item["url"]] = destination
            except (OSError, subprocess.CalledProcessError, KeyError, ValueError) as error:
                print(f"{game['id']}/{item['file']}: {error}", file=sys.stderr)
                failed = True
    return 1 if failed else 0


# innoextract 1.9 (Homebrew) can't read Inno Setup 6.3 (Stunt Rally 3.3);
# its upstream head can. Point INNOEXTRACT at such a build.
INNOEXTRACT = os.environ.get("INNOEXTRACT", "innoextract")


def extract_one(archive: Path, destination: Path) -> None:
    """Unpack an archive or installer without running it.

    Inno Setup installers (the Unigine benchmarks) need innoextract, RAR5
    needs libarchive, and 7-Zip reads zip, 7z self-extractors and Microsoft
    cabinets.
    """
    destination.mkdir(parents=True, exist_ok=True)
    probe = subprocess.run([INNOEXTRACT, "--info", str(archive)],
                           capture_output=True, text=True, check=False)
    if probe.returncode == 0:
        subprocess.run([INNOEXTRACT, "--silent", "--extract", "--output-dir",
                        str(destination), str(archive)], check=True)
        return
    # Homebrew's p7zip cannot decode RAR5; macOS bsdtar (libarchive) can.
    if archive.suffix.casefold() == ".rar":
        subprocess.run(["bsdtar", "-x", "-f", str(archive), "-C", str(destination)], check=True)
        return
    subprocess.run(["7z", "x", "-y", "-bso0", "-bsp0", f"-o{destination}", str(archive)],
                   check=True)
    # A 7-Zip wrapper may hold the real Inno installer (TrackMania does);
    # unpack it too and drop the intermediate copy.
    for inner in sorted(destination.glob("*.exe")):
        if subprocess.run([INNOEXTRACT, "--info", str(inner)],
                          capture_output=True, check=False).returncode == 0:
            extract_one(inner, destination)
            for leftover in destination.glob(inner.stem + "*"):
                if leftover.is_file() and leftover.suffix.casefold() in {".exe", ".bin"}:
                    leftover.unlink()


def extract(store: Path, only: set[str], force: bool) -> int:
    """Unpack every downloaded file of each entry into `<id>/game/`.

    The downloads stay byte-for-byte as recorded; `game/` is the playable
    tree the guest runs from the shared store, and may gain saves and
    settings. An existing `game/` is kept unless --force.
    """
    failed = False
    for game in load_manifest():
        if only and game["id"] not in only:
            continue
        files = downloads(game["id"], store)
        if not files:
            continue
        destination = store / game["id"] / "game"
        if destination.exists() and not force:
            print(f"kept    {game['id']}/game (use --force to unpack again)")
            continue
        if destination.exists():
            shutil.rmtree(destination)
        try:
            for archive in files:
                extract_one(archive, destination)
            print(f"unpacked {game['id']}/game")
        except (OSError, subprocess.CalledProcessError) as error:
            print(f"{game['id']}: {error}", file=sys.stderr)
            failed = True
    return 1 if failed else 0


# The first backend to try for each API, as in docs/USER_TESTING.md 3b.
FIRST_BACKEND = (
    ("Direct3D 12", "wine-vkd3d-kosmickrisp"),
    ("Direct3D", "dxvk-kosmickrisp"),
    ("OpenGL", "wined3d-zink-kosmickrisp"),
    ("Vulkan", "dxvk-kosmickrisp"),
)


def launch_command(store: Path, game: dict, run: dict, desktop_profile: str) -> str:
    if desktop_profile != "virgl-angle":
        raise ValueError("an explicit available desktop profile is required")
    backend = next((name for prefix, name in FIRST_BACKEND if run["label"].startswith(prefix)),
                   "dxvk-kosmickrisp")
    exe = store / game["id"] / "game" / run["exe"]
    label = run["label"]
    if label.startswith("OpenGL"):
        api = "opengl"
    elif label.startswith("Vulkan"):
        api = "vulkan"
    elif label.startswith("Direct3D "):
        api = "d3d" + label.split()[1].rstrip(",")
    else:
        api = "d3d11"
    words = ["scripts/run-proton-game", "--desktop-profile", desktop_profile,
             "--game-api", api, "--backend", backend, str(exe)]
    if run["args"]:
        words += ["--", *run["args"]]
    return shlex.join(words)


# Where the store appears inside Linux when it is shared under its own name.
GUEST_STORE = "/mnt/mac/Shared/LimenTestGames"


def desktop_quote(value: str) -> str:
    """Quote one Exec argument per the Desktop Entry specification."""
    if value and not any(c in value for c in ' \t\n"\'\\><~|&;$*?#()`'):
        return value
    escaped = value.replace("\\", "\\\\").replace('"', '\\"').replace("`", "\\`").replace("$", "\\$")
    return f'"{escaped}"'


def shortcut(game: dict, run: dict, guest_store: str) -> tuple[str, str]:
    """Return (file name, contents) of a Linux shortcut for one run recipe.

    Double-clicking an .exe starts it with no arguments; some programs need
    them (Heaven's launcher needs -config, Godot needs --rendering-driver).
    The shortcut passes them and starts in the executable's folder, as the
    game's own Windows shortcut would.
    """
    exe = f"{guest_store}/{game['id']}/game/{run['exe']}"
    workdir = exe.rsplit("/", 1)[0]
    words = ["limen-open-exe", exe, *run["args"]]
    label = f"{game['name']} — {run['label']}"
    safe = "-".join(
        "".join(c if c.isalnum() or c in "_." else " " for c in run["label"]).split()
    )
    contents = (
        "[Desktop Entry]\n"
        "Type=Application\n"
        f"Name={label}\n"
        f"Comment=Run with Limen Proton: {' '.join([run['exe'], *run['args']])}\n"
        f"Exec={' '.join(desktop_quote(word) for word in words)}\n"
        f"Path={workdir}\n"
        "Icon=application-x-executable\n"
        "Terminal=false\n"
    )
    return f"Play - {safe}.desktop", contents


def write_shortcuts(store: Path, only: set[str], guest_store: str) -> int:
    for game in load_manifest():
        if only and game["id"] not in only:
            continue
        for run in game.get("run", []):
            name, contents = shortcut(game, run, guest_store)
            path = store / game["id"] / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(contents)
            path.chmod(0o755)
            print(f"wrote {game['id']}/{name}")
    return 0


def commands_for(store: Path, only: set[str], desktop_profile: str) -> int:
    for game in load_manifest():
        if only and game["id"] not in only:
            continue
        for run in game.get("run", []):
            exe = store / game["id"] / "game" / run["exe"]
            missing = "" if exe.is_file() else "   # not extracted yet"
            print(f"# {game['name']}: {run['label']}{missing}")
            print(launch_command(store, game, run, desktop_profile))
    return 0


def inspect(directory: Path) -> int:
    found = False
    for path in sorted(directory.rglob("*")):
        if path.suffix.lower() in {".exe", ".dll"} and path.is_file():
            machine = pe_machine(path)
            if machine:
                found = True
                print(f"{machine:14} {path.relative_to(directory)}")
    if not found:
        print("no PE executables found (extract archives or installers first)", file=sys.stderr)
        return 1
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--store", type=Path, default=STORE, help="download root (default: ~/LimenTestGames)")
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("status")
    record_parser = commands.add_parser("record")
    record_parser.add_argument("--replace", action="append", default=[], metavar="ID")
    inspect_parser = commands.add_parser("inspect")
    inspect_parser.add_argument("directory", type=Path)
    download_parser = commands.add_parser("download")
    download_parser.add_argument("ids", nargs="*", metavar="ID", help="only these entries")
    extract_parser = commands.add_parser("extract")
    extract_parser.add_argument("ids", nargs="*", metavar="ID", help="only these entries")
    extract_parser.add_argument("--force", action="store_true",
                                help="delete and unpack an existing game/ again (loses saves)")
    shortcuts_parser = commands.add_parser("shortcuts")
    shortcuts_parser.add_argument("ids", nargs="*", metavar="ID", help="only these entries")
    shortcuts_parser.add_argument("--guest-store", default=GUEST_STORE,
                                  help=f"the store's path inside Linux (default: {GUEST_STORE})")
    commands_parser = commands.add_parser("commands")
    commands_parser.add_argument("ids", nargs="*", metavar="ID", help="only these entries")
    commands_parser.add_argument("--desktop-profile", required=True, choices=("virgl-angle",),
                                 help="explicit legacy desktop choice while Zink glamor is unavailable")
    args = parser.parse_args(argv)
    if args.command == "status":
        return status(args.store)
    if args.command == "record":
        return record(args.store, set(args.replace))
    if args.command == "download":
        return download(args.store, set(args.ids))
    if args.command == "shortcuts":
        return write_shortcuts(args.store, set(args.ids), args.guest_store)
    if args.command == "commands":
        return commands_for(args.store, set(args.ids), args.desktop_profile)
    if args.command == "extract":
        return extract(args.store, set(args.ids), args.force)
    return inspect(args.directory)


if __name__ == "__main__":
    raise SystemExit(main())
