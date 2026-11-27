#!/usr/bin/env python3
"""Exercise the patched Mesa disk-cache API using retained build utility archives.

The disk-cache OS object is rebuilt with an allocation guard so a regression in
checking the declared UINT32_MAX length is reported without a huge allocation.
"""
import argparse
import json
import os
from pathlib import Path
import selectors
import shlex
import subprocess
import tempfile
import time


def check_contention(exe, cache_dir, env):
    """Release eight ready processes onto one cache key, then read the winner."""
    children, lines = [], []
    try:
        with selectors.DefaultSelector() as selector:
            for writer in range(8):
                child = subprocess.Popen([str(exe), cache_dir, "--race", str(writer)],
                                         stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                         stderr=subprocess.PIPE, text=True, env=env)
                children.append(child)
                selector.register(child.stdout, selectors.EVENT_READ, writer)
            deadline = time.monotonic() + 15
            while selector.get_map():
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise RuntimeError("cache writers did not all reach the start barrier")
                for key, _ in selector.select(remaining):
                    line = key.fileobj.readline()
                    if line != f"READY {key.data}\n":
                        raise RuntimeError(f"unexpected writer readiness: {line!r}")
                    lines.append(line)
                    selector.unregister(key.fileobj)
        for child in children:
            child.stdin.write("g\n")
            child.stdin.flush()
            child.stdin.close()
            child.stdin = None
        for writer, child in enumerate(children):
            stdout, stderr = child.communicate(timeout=30)
            lines.extend([stdout, stderr])
            if child.returncode or stdout != f"MSC_CACHE_OUTER_WRITER_OK id={writer}\n":
                raise RuntimeError(f"cache writer {writer} failed: {child.returncode}\n{stdout}{stderr}")
        result = subprocess.run([str(exe), cache_dir, "--race", "verify"], env=env,
                                text=True, stdout=subprocess.PIPE,
                                stderr=subprocess.STDOUT, timeout=30, check=True)
        lines.append(result.stdout)
        return "".join(lines)
    finally:
        for child in children:
            if child.poll() is None:
                child.kill()
                child.communicate()


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--source", type=Path, required=True)
    p.add_argument("--patched", type=Path, required=True)
    p.add_argument("--archives", type=Path, required=True)
    p.add_argument("--output", type=Path, required=True)
    args = p.parse_args()
    source, patched, archives, output = (x.resolve() for x in (args.source, args.patched, args.archives, args.output))
    output.mkdir(parents=True, exist_ok=True)
    root = Path(__file__).resolve().parents[2]
    commands = json.loads((archives / "compile_commands.json").read_text())
    command = next(x for x in commands if x["file"].endswith("/disk_cache_os.c"))
    flags = [x for x in shlex.split(command["command"]) if x.startswith("-D") and x != "-DNDEBUG"]
    flags += ["-std=c11", "-O1", "-g", "-fsanitize=address,undefined", "-fno-omit-frame-pointer",
              "-I" + str(patched / "src"), "-I" + str(source / "src"), "-I" + str(source / "include")]
    obj = output / "disk_cache_os_guarded.o"
    exe = output / "msc-cache-outer"
    subprocess.run(["clang", *flags, "-Dmalloc=msc_test_malloc", "-c", str(patched / "src/util/disk_cache_os.c"), "-o", str(obj)], check=True)
    libs = [str(archives / x) for x in ["libmesa_util.a", "libmesa_util_simd.a", "libblake3.a", "libmesa_util_c11.a"]]
    subprocess.run(["clang", *flags, str(root / "tools/tests/msc_cache_outer.c"), str(obj), *libs, "-lz", "-lpthread", "-o", str(exe)], check=True)
    with tempfile.TemporaryDirectory(prefix="records-", dir=output) as cache_dir:
        env = dict(os.environ, ASAN_OPTIONS="detect_leaks=0:allocator_may_return_null=1")
        result = subprocess.run([str(exe), cache_dir], env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        (output / "result.txt").write_text(result.stdout)
        print(result.stdout, end="")
        result.check_returncode()
    with tempfile.TemporaryDirectory(prefix="contention-", dir=output) as cache_dir:
        contention = check_contention(exe, cache_dir, env)
        (output / "contention.txt").write_text(contention)
        with (output / "result.txt").open("a") as f:
            f.write(contention)
        print(contention, end="")


if __name__ == "__main__":
    main()
