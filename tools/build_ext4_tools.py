#!/usr/bin/env python3
"""Build Limen's pinned relocatable ARM64 e2fsprogs host runtime."""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import tomllib


TOOLS = Path(__file__).resolve().parent
PROJECT_ROOT = TOOLS.parent
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

import ext4_tools  # noqa: E402
from ext4_image import read_only_check, verified_clean  # noqa: E402


LOCK_FILE = PROJECT_ROOT / "config/ext4-tools-host.lock.toml"
DEFAULT_OUTPUT = PROJECT_ROOT / "build/runtime/ext4-tools"
UPSTREAM_CACHE = PROJECT_ROOT / "build/upstream/e2fsprogs"
SYSTEM_PATH = "/usr/bin:/bin:/usr/sbin:/sbin"


class BuildError(RuntimeError):
    pass


def run(
    command: list[str],
    *,
    cwd: Path | None = None,
    env: dict[str, str] | None = None,
    capture: bool = False,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        command,
        cwd=cwd,
        env=env,
        text=True,
        capture_output=capture,
        check=True,
    )


def load_lock() -> dict[str, object]:
    with LOCK_FILE.open("rb") as stream:
        lock = tomllib.load(stream)
    if lock.get("schema_version") != 1:
        raise BuildError(f"unsupported ext4-tools lock schema: {LOCK_FILE}")
    return lock


STAGED_TOOLS = (
    Path("bin/e2fsck"),
    Path("bin/e2image"),
    Path("dev-bin/mke2fs"),
    Path("dev-bin/debugfs"),
    Path("dev-bin/resize2fs"),
)


def tool_classification(lock: dict[str, object]) -> dict[str, str]:
    """Map each staged tool name to the lock's shipping/development class."""
    tools = lock["tools"]
    shipping, development = list(tools["shipping"]), list(tools["development"])
    staged = sorted(path.name for path in STAGED_TOOLS)
    if set(shipping) & set(development) or sorted(shipping + development) != staged:
        raise BuildError(f"{LOCK_FILE} [tools] must list each staged tool once: {', '.join(staged)}")
    return {**{name: "shipping" for name in shipping}, **{name: "development" for name in development}}


def require_command(path: str) -> None:
    if not Path(path).is_file():
        raise BuildError(f"missing required host build command: {path}")


def download_source(url: str, expected_sha256: str, version: str) -> Path:
    UPSTREAM_CACHE.mkdir(parents=True, exist_ok=True)
    archive = UPSTREAM_CACHE / f"e2fsprogs-{version}.tar.xz"
    if archive.is_file() and ext4_tools.sha256_file(archive) != expected_sha256:
        raise BuildError(f"cached source checksum mismatch; refusing to replace automatically: {archive}")
    if not archive.exists():
        temporary = archive.with_suffix(archive.suffix + ".download")
        temporary.unlink(missing_ok=True)
        run(
            [
                "/usr/bin/curl",
                "--fail",
                "--location",
                "--proto",
                "=https",
                "--tlsv1.2",
                "--output",
                str(temporary),
                url,
            ]
        )
        actual = ext4_tools.sha256_file(temporary)
        if actual != expected_sha256:
            temporary.unlink(missing_ok=True)
            raise BuildError(f"downloaded source checksum mismatch: expected {expected_sha256}, found {actual}")
        os.replace(temporary, archive)
    return archive


def compiler_identity() -> str:
    return run(["/usr/bin/clang", "--version"], capture=True).stdout.strip()


def tool_sources(build_dir: Path) -> dict[str, Path]:
    return {
        "e2fsck": build_dir / "e2fsck/e2fsck",
        "e2image": build_dir / "misc/e2image",
        "mke2fs": build_dir / "misc/mke2fs",
        "debugfs": build_dir / "debugfs/debugfs",
        "resize2fs": build_dir / "resize/resize2fs",
    }


def make_environment(source_dir: Path, build_dir: Path, deployment_target: str) -> dict[str, str]:
    canonical_source = f"/usr/src/e2fsprogs-{source_dir.name.removeprefix('e2fsprogs-')}"
    canonical_build = "/usr/src/e2fsprogs-build"
    prefix_flags = (
        f"-ffile-prefix-map={source_dir}={canonical_source} "
        f"-fdebug-prefix-map={source_dir}={canonical_source} "
        f"-ffile-prefix-map={build_dir}={canonical_build} "
        f"-fdebug-prefix-map={build_dir}={canonical_build}"
    )
    return {
        "HOME": os.environ.get("HOME", "/tmp"),
        "TMPDIR": os.environ.get("TMPDIR", "/tmp"),
        "PATH": SYSTEM_PATH,
        "CC": "/usr/bin/clang",
        "MACOSX_DEPLOYMENT_TARGET": deployment_target,
        "CFLAGS": (
            f"-O2 -g0 -arch arm64 -mmacosx-version-min={deployment_target} {prefix_flags}"
        ),
        "LDFLAGS": f"-arch arm64 -mmacosx-version-min={deployment_target}",
    }


def copy_and_strip(source: Path, destination: Path) -> None:
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(source, destination)
    destination.chmod(0o755)
    run(["/usr/bin/strip", "-S", "-x", str(destination)])


def ensure_no_build_machine_paths(path: Path) -> None:
    result = run(["/usr/bin/strings", str(path)], capture=True)
    forbidden = (str(PROJECT_ROOT), "/opt/homebrew/", "/usr/local/")
    found = [needle for needle in forbidden if needle in result.stdout]
    if found:
        raise BuildError(f"staged ext4 tool retains build-machine path(s) {found}: {path}")


def sanitized_build_flags(environment: dict[str, str]) -> dict[str, str]:
    """Record durable flag intent without temporary checkout/build paths."""

    flags: dict[str, str] = {}
    for key in ("CFLAGS", "LDFLAGS"):
        value = environment[key]
        value = value.replace(str(PROJECT_ROOT), "<project>")
        # Prefix-map options contain a random temporary build directory.  The
        # right-hand sides are the reproducible identities that matter.
        words = []
        for word in value.split():
            if word.startswith("-ffile-prefix-map=") or word.startswith("-fdebug-prefix-map="):
                left, right = word.split("=", 2)[1:]
                kind = "<build>" if right.endswith("e2fsprogs-build") else "<source>"
                prefix = word.split("=", 1)[0]
                word = f"{prefix}={kind}={right}"
            words.append(word)
        flags[key.lower()] = " ".join(words)
    return flags


def write_metadata(
    stage: Path,
    lock: dict[str, object],
    archive: Path,
    environment: dict[str, str],
) -> None:
    shutil.copy2(LOCK_FILE, stage / "build.lock")
    classification = tool_classification(lock)
    files: list[dict[str, object]] = []
    checksum_lines: list[str] = []
    for relative in STAGED_TOOLS:
        artifact = stage / relative
        digest = ext4_tools.sha256_file(artifact)
        dependencies = list(ext4_tools.macho_dependencies(artifact))
        checksum_lines.append(f"{digest}  {relative.as_posix()}")
        files.append(
            {
                "path": relative.as_posix(),
                "sha256": digest,
                "architecture": list(ext4_tools.macho_architectures(artifact)),
                "dynamic_dependencies": dependencies,
                "classification": classification[relative.name],
            }
        )
    (stage / "artifacts.sha256").write_text("\n".join(checksum_lines) + "\n", encoding="utf-8")
    recorded_flags = sanitized_build_flags(environment)
    provenance = {
        "schema_version": 1,
        "built_at": datetime.now(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z"),
        "inspection_date": lock["inspection_date"],
        "upstream": lock["upstream"],
        "source_archive": str(archive.name),
        "source_sha256": ext4_tools.sha256_file(archive),
        "builder": {
            "path": "tools/build_ext4_tools.py",
            "sha256": ext4_tools.sha256_file(Path(__file__)),
            "lock_sha256": ext4_tools.sha256_file(LOCK_FILE),
            "overlay_io_sha256": ext4_tools.sha256_file(TOOLS / "ext4_overlay_io.c"),
        },
        "toolchain": {
            "compiler": compiler_identity(),
            "host": platform.platform(),
            "target_arch": lock["build"]["target_arch"],
            "macos_deployment_target": lock["build"]["macos_deployment_target"],
        },
        "configure_args": lock["build"]["configure_args"],
        "cflags": recorded_flags["cflags"],
        "ldflags": recorded_flags["ldflags"],
        "app_bundle_resource": lock["layout"]["app_resource"],
        "files": files,
    }
    (stage / "provenance.json").write_text(
        json.dumps(provenance, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
    )


def relocation_smoke(stage: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="limen-ext4-relocation-") as directory:
        root = Path(directory)
        relocated = root / "moved/ext4-tools"
        shutil.copytree(stage, relocated)
        image = root / "disposable.ext4"
        with image.open("wb") as stream:
            stream.truncate(32 * 1024 * 1024)
        run(
            [
                str(relocated / "dev-bin/mke2fs"),
                "-q",
                "-F",
                "-t",
                "ext4",
                str(image),
            ]
        )
        check = read_only_check(image, e2fsck=relocated / "bin/e2fsck")
        if not verified_clean(check):
            raise BuildError(
                f"relocated e2fsck smoke failed with status {check.returncode}:\n{check.stdout}{check.stderr}"
            )


def build(output: Path, jobs: int) -> None:
    if sys.platform != "darwin" or platform.machine() != "arm64":
        raise BuildError("ext4-tools host runtime must be built natively on ARM64 macOS")
    for command in ("/usr/bin/curl", "/usr/bin/tar", "/usr/bin/make", "/usr/bin/clang", "/usr/bin/lipo", "/usr/bin/otool", "/usr/bin/strip", "/usr/bin/strings"):
        require_command(command)

    lock = load_lock()
    tool_classification(lock)
    upstream = lock["upstream"]
    build_config = lock["build"]
    version = str(upstream["version"])
    archive = download_source(
        str(upstream["archive_url"]),
        str(upstream["archive_sha256"]),
        version,
    )

    cache_parent = PROJECT_ROOT / "build/upstream"
    runtime_parent = output.parent
    cache_parent.mkdir(parents=True, exist_ok=True)
    runtime_parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="e2fsprogs-build-", dir=cache_parent) as temporary:
        temp = Path(temporary)
        run(["/usr/bin/tar", "-xf", str(archive), "-C", str(temp)])
        source_dir = temp / f"e2fsprogs-{version}"
        # Limen-only IO manager: intercept every debugfs write into a block
        # overlay while the personal disk descriptor stays read-only. Keep
        # this reproducible here, never only in a generated source checkout.
        shutil.copy2(TOOLS / "ext4_overlay_io.c", source_dir / "debugfs/limen_overlay_io.c")
        debugfs_source = source_dir / "debugfs/debugfs.c"
        text = debugfs_source.read_text()
        anchor = "static void open_filesystem(char *device, int open_flags, blk64_t superblock,"
        if text.count(anchor) != 1:
            raise BuildError("debugfs overlay insertion point changed")
        text = text.replace(anchor, '#include "limen_overlay_io.c"\n\n' + anchor)
        anchor = "io_manager io_ptr = unix_io_manager;"
        if text.count(anchor) != 1:
            raise BuildError("debugfs IO selection changed")
        text = text.replace(anchor, anchor + '\n\tif (!strncmp(device, "limen-overlay-v1:", 17))\n\t\tio_ptr = &lm_manager;')
        debugfs_source.write_text(text)
        # Expose the maximum output offset during upstream's existing no-write
        # pass. QCOW2's inode selection already skips INODE_UNINIT and unused
        # inode-table tails. Never budget all inode tables by virtual capacity.
        image_source = source_dir / "misc/e2image.c"
        text = image_source.read_text()
        anchor = '\tif (nop_flag) {\n'
        if text.count(anchor) != 1:
            raise BuildError("e2image planning insertion point changed")
        text = text.replace(anchor, anchor + '\t\tprintf("Limen metadata end: %llu\\n", (unsigned long long)(seek_relative(fd, 0) + blocksize));\n')
        image_source.write_text(text)
        notice = source_dir / "NOTICE"
        if not notice.is_file():
            raise BuildError(f"upstream source archive is missing NOTICE: {notice}")
        build_dir = temp / "build"
        build_dir.mkdir()
        environment = make_environment(
            source_dir,
            build_dir,
            str(build_config["macos_deployment_target"]),
        )
        configure = [str(source_dir / "configure"), *[str(arg) for arg in build_config["configure_args"]]]
        run(configure, cwd=build_dir, env=environment)
        run(["/usr/bin/make", f"-j{jobs}"], cwd=build_dir, env=environment)

        stage = Path(tempfile.mkdtemp(prefix="ext4-tools-stage-", dir=runtime_parent))
        try:
            sources = tool_sources(build_dir)
            copy_and_strip(sources["e2fsck"], stage / "bin/e2fsck")
            copy_and_strip(sources["e2image"], stage / "bin/e2image")
            for name in ("mke2fs", "debugfs", "resize2fs"):
                copy_and_strip(sources[name], stage / f"dev-bin/{name}")
            (stage / "lib").mkdir()
            (stage / "licenses").mkdir()
            shutil.copy2(notice, stage / "licenses/e2fsprogs-NOTICE")
            for artifact in [*sorted((stage / "bin").iterdir()), *sorted((stage / "dev-bin").iterdir())]:
                ensure_no_build_machine_paths(artifact)
            write_metadata(stage, lock, archive, environment)
            ext4_tools.verify_macho_runtime(stage)
            relocation_smoke(stage)
            if output.exists():
                shutil.rmtree(output)
            os.replace(stage, output)
        except BaseException:
            shutil.rmtree(stage, ignore_errors=True)
            raise

    print(f"staged Limen ext4-tools runtime: {output}")
    classes = tool_classification(lock)
    print("shipping tools: " + ", ".join(name for name, kind in classes.items() if kind == "shipping"))
    print("development tools: " + ", ".join(name for name, kind in classes.items() if kind == "development"))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    parser.add_argument("--jobs", type=int, default=int(os.environ.get("LIMEN_BUILD_JOBS", "4")))
    args = parser.parse_args(argv)
    if args.jobs < 1:
        parser.error("--jobs must be positive")
    try:
        build(args.output.resolve(strict=False), args.jobs)
    except (BuildError, ext4_tools.Ext4ToolsError, OSError, subprocess.SubprocessError) as error:
        print(f"ext4-tools build failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
