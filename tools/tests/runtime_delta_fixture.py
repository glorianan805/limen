"""Create reproducible inert data for the app's real delta installer tests."""
from pathlib import Path
import hashlib
import json
import random
import sys

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))
from tools import runtime_delta, runtime_requirement, runtime_release_gate, runtime_seed


def fixture(root: Path, *, bulk=False):
    data = random.Random(731).randbytes(1024**2)
    packages = []
    changed = (random.Random(1739).randbytes(96 * 1024) + data[96 * 1024:] if bulk
               else data[:321337] + b"new-seed" + data[321345:])
    for label, payload in (("old", data), ("new", changed)):
        stage = root / label
        (stage / "guest-seed").mkdir(parents=True)
        raw = root / (label + ".ext4")
        raw.write_bytes(payload)
        runtime_seed.pack(raw, stage / "guest-seed/runtime-root.ext4.tar.zst")
        files = {}
        for key, path, contents in (("kernel", "kernel/Image", b"fixture kernel"),
                                    ("initrd", "initrd/initramfs-limen", b"fixture initrd"),
                                    ("guest_seed", "guest-seed/runtime-root.ext4.tar.zst", None)):
            member = stage / path
            member.parent.mkdir(parents=True, exist_ok=True)
            if contents:
                member.write_bytes(contents)
            files[key] = dict(path=path, size=member.stat().st_size,
                              sha256=hashlib.sha256(member.read_bytes()).hexdigest())
        (stage / "manifest.json").write_text(json.dumps(dict(format_version=1, runtime_version="5", files=files)))
        package = root / (label + ".tar.zst")
        runtime_release_gate.pack_stage(stage, package)
        record = runtime_requirement.from_package(package, "5", None, False)
        (root / (label + "-requirement.json")).write_text(json.dumps(record))
        packages.append(package)
    delta = root / "delta.tar.zst"
    runtime_delta.make(*packages, delta, seed=root / "new.ext4", segment_size=64 * 1024)
    record = runtime_requirement.attach_delta(json.loads((root / "new-requirement.json").read_text()), delta)
    (root / "delta-requirement.json").write_text(json.dumps(record))


if __name__ == "__main__":
    fixture(Path(sys.argv[1]))
