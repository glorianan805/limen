#!/usr/bin/env python3
"""Fetch and build pinned upstream workloads without running measurements."""

import argparse
import configparser
import datetime
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shlex
import shutil
import subprocess
import sys

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
MANIFEST = HERE / "upstream_workloads.json"


def run(argv, *, cwd=None, capture=False):
    print("+ " + shlex.join(str(x) for x in argv), file=sys.stderr, flush=True)
    env = dict(os.environ, GIT_TERMINAL_PROMPT="0")
    result = subprocess.run([str(x) for x in argv], cwd=cwd, env=env,
                            check=True, text=True,
                            stdout=subprocess.PIPE if capture else None)
    return result.stdout.strip() if capture else None


def git(path, *args):
    return run(["git", "-C", path, *args], capture=True)


def sha256(path):
    with path.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256") if hasattr(hashlib, "file_digest") else None
        if digest is not None:
            return digest.hexdigest()
        h = hashlib.sha256()
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(block)
        return h.hexdigest()


def declared_patches(path, spec, fetch):
    patches = spec.get("patches", [])
    expected = ""
    for patch in patches:
        patch_path = (HERE / patch["path"]).resolve()
        if HERE not in patch_path.parents or sha256(patch_path) != patch["sha256"]:
            raise RuntimeError(f"Patch path/hash mismatch: {patch_path}")
        expected += patch_path.read_text()
    git(path, "diff", "--cached", "--quiet")
    diff_args = ("diff", "--binary", "--full-index", "--no-ext-diff", "--no-color",
                 "--no-renames", "--src-prefix=a/", "--dst-prefix=b/", "HEAD")
    actual = git(path, *diff_args)
    if not actual and patches:
        if not fetch:
            raise RuntimeError(f"Declared patches are absent from {path}; run fetch to apply them")
        for patch in patches:
            patch_path = HERE / patch["path"]
            run(["git", "-C", path, "apply", "--check", patch_path])
            run(["git", "-C", path, "apply", patch_path])
        actual = git(path, *diff_args)
    if actual != expected.strip():
        raise RuntimeError(f"Tracked source changes differ from the declared patch in {path}")
    return patches


def checkout(path, spec, fetch):
    revision = spec["revision"]
    if not re.fullmatch(r"[0-9a-f]{40}", revision):
        raise ValueError(f"Expected a full commit ID: {revision!r}")
    if not path.exists():
        if not fetch:
            raise RuntimeError(f"Not imported: {path}; run fetch first")
        path.mkdir(parents=True)
        run(["git", "init", "--quiet", path])
    if not (path / ".git").is_dir():
        raise RuntimeError(f"Refusing to replace a non-checkout: {path}")
    head = subprocess.run(["git", "-C", str(path), "rev-parse", "--verify", "HEAD"],
                          text=True, capture_output=True)
    if head.returncode:
        if not fetch or any(p.name != ".git" for p in path.iterdir()):
            raise RuntimeError(f"Incomplete or foreign checkout: {path}")
        run(["git", "-C", path, "fetch", "--depth=1", "--no-tags", spec["url"], revision])
        if git(path, "rev-parse", "FETCH_HEAD") != revision:
            raise RuntimeError(f"Fetched commit did not match pin: {path}")
        run(["git", "-C", path, "checkout", "--quiet", "--detach", revision])
    if git(path, "rev-parse", "HEAD") != revision:
        raise RuntimeError(f"Wrong commit in {path}; existing checkouts are never reset")
    patches = declared_patches(path, spec, fetch)
    return {
        "path": str(path), "url": spec["url"], "revision": revision,
        "patches": patches,
        "tree": git(path, "rev-parse", "HEAD^{tree}"),
        "commit_date": git(path, "show", "-s", "--format=%cI", "HEAD"),
    }


def import_project(name, spec, cache, fetch):
    source = cache / "sources" / f"{name}-{spec['revision'][:12]}"
    receipt = checkout(source, spec, fetch)
    receipt["dependencies"] = []
    for dependency in spec.get("dependencies", []):
        pin_file = source / dependency["pin_file"]
        wrap = configparser.ConfigParser()
        wrap.read(pin_file)
        for key in ("url", "revision"):
            if wrap["wrap-git"][key] != dependency[key]:
                raise RuntimeError(f"Manifest differs from {pin_file}: {key}")
        dep_path = source / dependency["path"]
        if source not in dep_path.resolve().parents:
            raise RuntimeError("Dependency path escapes source checkout")
        dep_receipt = checkout(dep_path, dependency, fetch)
        dep_receipt["pin_file_sha256"] = sha256(pin_file)
        receipt["dependencies"].append(dep_receipt)
    receipt["license_files"] = {p: sha256(source / p) for p in spec["license_files"]}
    receipt["verified_at"] = datetime.datetime.now(datetime.timezone.utc).isoformat()
    receipt["manifest_sha256"] = sha256(MANIFEST)
    receipts = cache / "receipts"
    receipts.mkdir(parents=True, exist_ok=True)
    (receipts / f"{name}.json").write_text(json.dumps(receipt, indent=2) + "\n")
    return source, receipt


def commands(name, spec, source, cache, args):
    host = args.platform or platform.system().lower()
    if host not in spec["platforms"]:
        raise RuntimeError(f"{name} has a recipe for {spec['platforms']}; requested {host}")
    build = cache / "build" / f"{name}-{spec['revision'][:12]}-{host}"
    prefix = cache / "install" / f"{name}-{spec['revision'][:12]}-{host}"
    if spec["build_system"] == "meson":
        setup = [args.meson, "setup", str(build), str(source), "--buildtype=release",
                 "--wrap-mode=nofallback", "--prefix=" + str(prefix)]
        if (build / "meson-private/coredata.dat").exists():
            setup += ["--reconfigure"]
        setup += spec["meson_options"]
        if name == "vkoverhead" and args.moltenvk_dir:
            setup += ["-Dmoltenvk-dir=" + str(Path(args.moltenvk_dir).resolve())]
        # Scene modules and assets are part of an upstream scene build.
        compile_cmd = [args.meson, "compile", "-C", str(build), "-j", str(args.jobs)]
        if not spec["install"]:
            compile_cmd += [spec["target"]]
        result = [setup, compile_cmd]
        if spec["install"]:
            result.append([args.meson, "install", "-C", str(build), "--no-rebuild"])
    else:
        result = [[args.cmake, "-S", str(source), "-B", str(build), "-G", "Ninja",
                   "-DCMAKE_BUILD_TYPE=Release", *spec["cmake_options"]],
                  [args.cmake, "--build", str(build), "--parallel", str(args.jobs),
                   "--target", spec["target"]]]
    return build, result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["list", "fetch", "verify", "plan", "build"])
    parser.add_argument("projects", nargs="*")
    parser.add_argument("--cache-root", type=Path, default=REPO / "build/upstream/gfxsuite")
    parser.add_argument("--meson", default=shutil.which("meson") or str(REPO / "build/tools/meson/bin/meson"))
    parser.add_argument("--cmake", default="cmake")
    parser.add_argument("--moltenvk-dir", help="Optional upstream MoltenVK SDK/include root")
    parser.add_argument("--platform", choices=["darwin", "linux"], help="Plan for this OS; build must match the host")
    parser.add_argument("--jobs", type=int, choices=range(1, 5), default=4)
    args = parser.parse_args()
    manifest = json.loads(MANIFEST.read_text())
    projects = manifest["projects"]
    names = args.projects or list(projects)
    unknown = set(names) - set(projects)
    if unknown:
        parser.error("Unknown projects: " + ", ".join(sorted(unknown)))
    cache = args.cache_root.resolve()
    if args.action == "build" and args.platform and args.platform != platform.system().lower():
        parser.error("Cross-OS build is unsupported; use plan or run inside the guest")
    for name in names:
        spec = projects[name]
        source = cache / "sources" / f"{name}-{spec['revision'][:12]}"
        if args.action == "list":
            print(json.dumps({"name": name, **spec}, sort_keys=True))
            continue
        if args.action == "plan":
            _, argv = commands(name, spec, source, cache, args)
            for command in argv:
                print(shlex.join(command))
            continue
        source, receipt = import_project(name, spec, cache, args.action == "fetch")
        if args.action == "build":
            build, argv = commands(name, spec, source, cache, args)
            build.mkdir(parents=True, exist_ok=True)
            record = {"source": receipt, "commands": argv, "status": "started",
                      "host": platform.platform(), "python": sys.version,
                      "build_environment": {k: os.environ[k] for k in
                          ("PATH", "CC", "CXX", "CFLAGS", "CXXFLAGS", "LDFLAGS",
                           "PKG_CONFIG_PATH", "SDKROOT") if k in os.environ}}
            if name == "vkoverhead" and args.moltenvk_dir:
                sdk = Path(args.moltenvk_dir).resolve()
                record["moltenvk_headers"] = {
                    str(p.relative_to(sdk)): sha256(p)
                    for p in sorted((sdk / "include/MoltenVK").glob("*.h"))
                }
            record_path = build / "gfxsuite-build-receipt.json"
            record_path.write_text(json.dumps(record, indent=2) + "\n")
            try:
                for command in argv:
                    run(command)
                binary = build / spec["binary"]
                record.update(status="built", binary=str(binary), binary_sha256=sha256(binary))
            except (OSError, subprocess.CalledProcessError) as error:
                record.update(status="failed", error=str(error))
                raise
            finally:
                record_path.write_text(json.dumps(record, indent=2) + "\n")
        print(json.dumps({"project": name, "action": args.action, "source": str(source), "revision": spec["revision"]}))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError) as error:
        print(f"error: {error}", file=sys.stderr)
        sys.exit(1)
