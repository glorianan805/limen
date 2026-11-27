#!/usr/bin/env python3
"""Exercise the shipped MSC record codec under ASan and UBSan on macOS."""
import argparse
import platform
from pathlib import Path
import subprocess
import tempfile

def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--output", type=Path)
    args = p.parse_args()
    if platform.system() != "Darwin":
        p.error("the MSC record codec uses macOS CommonCrypto")
    root = Path(__file__).resolve().parents[2]
    patch = (root / "patches/kosmickrisp/0080-msc-persistent-cache.patch").read_text()
    marker = "+++ b/src/kosmickrisp/vulkan/kk_msc_cache.h\n"
    section = patch.split(marker, 1)[1].split("\n--- ", 1)[0]
    header = "".join(line[1:] + "\n" for line in section.splitlines()
                     if line.startswith("+"))
    if not header.startswith("#ifndef KK_MSC_CACHE_H"):
        raise RuntimeError("cannot extract the new MSC cache codec header from patch")
    with tempfile.TemporaryDirectory(prefix="limen-msc-codec-") as temporary:
        work = Path(temporary)
        (work / "kk_msc_cache.h").write_text(header)
        binary = work / "codec"
        subprocess.run(["clang", "-std=c11", "-Wall", "-Wextra", "-Werror",
                        "-Wno-deprecated-declarations", "-fsanitize=address,undefined",
                        "-fno-omit-frame-pointer", "-I" + str(work),
                        str(root / "tools/tests/msc_cache_codec.c"), "-o", str(binary)], check=True)
        result = subprocess.run([str(binary)], check=True, text=True, capture_output=True)
        print(result.stdout, end="")
        if args.output:
            args.output.parent.mkdir(parents=True, exist_ok=True)
            args.output.write_text(result.stdout + result.stderr)
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
