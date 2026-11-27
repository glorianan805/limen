"""Verify finished Proton media components without a Wine compiler tree."""

import argparse
import hashlib
from pathlib import Path
import subprocess


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def records(path: Path) -> dict[str, str]:
    return dict(line.split("=", 1) for line in path.read_text().splitlines() if "=" in line)


def verify(root: Path, proton: Path, repo: Path) -> None:
    paired = records(proton / "build.lock")
    for name, builder in (("ffmpeg", "build-proton-media"),
                          ("plugins", "build-proton-media-plugins"),
                          ("wine", "build-proton-media-wine")):
        component = root / name
        lock = records(component / "build.lock")
        recipe = repo / "scripts" / builder
        if lock.get("builder_sha256") != digest(recipe):
            raise ValueError(f"{name}: stale builder receipt")
        if digest(component / "source" / builder) != digest(recipe):
            raise ValueError(f"{name}: archived recipe differs")
        if lock.get("sdk") != paired["sdk_image"]:
            raise ValueError(f"{name}: SDK differs from Proton")
        if name == "wine" and lock.get("wine_revision") != paired["wine_revision"]:
            raise ValueError("wine: source revision differs from Proton")
        if name == "plugins":
            source = repo / "build/upstream/proton/gstreamer"
            revision = subprocess.check_output(
                ["git", "-C", str(source), "rev-parse", "HEAD"], text=True).strip()
            if lock.get("gstreamer_revision") != revision:
                raise ValueError("plugins: source revision differs from Proton")
        patches = []
        if name == "wine":
            patches = [next((repo / "patches/proton").glob(number + "-*.patch"))
                       for number in ("0015", "0016", "0017", "0019", "0020", "0021", "0022")]
        elif name == "plugins":
            patches = list((repo / "patches/gstreamer").glob("*.patch"))
        for patch in patches:
            if digest(component / "source" / patch.name) != digest(patch):
                raise ValueError(f"{name}: stale patch {patch.name}")
        subprocess.run(["shasum", "-a", "256", "-c", "artifacts.sha256"],
                       cwd=component, check=True, stdout=subprocess.DEVNULL)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--proton", type=Path, required=True)
    args = parser.parse_args()
    verify(args.root.resolve(), args.proton.resolve(), Path(__file__).resolve().parents[1])
