#!/usr/bin/env python3
"""Collect notices from the artifacts and source pins selected by a Limen build.

The output is an inventory and original notice texts, not a legal-compliance
certificate. Missing notices are failures by default. Corresponding-source
delivery is recorded separately; an upstream URL is never marked as delivery.
No upstream tree, installed package, personal disk or existing output is edited.
"""
from __future__ import annotations

import argparse
import base64
from collections import deque
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import subprocess
import sys
import tarfile
import tomllib
from urllib.parse import quote, urlparse

MAX_NOTICE = 16 * 1024 * 1024
NAME = re.compile(r"^[A-Za-z0-9_.+-]+$")


def safe_name(value: str) -> str:
    if not NAME.fullmatch(value) or value in {".", ".."}:
        raise ValueError(f"unsafe component name: {value!r}")
    return value


def notice_name(value: str) -> bool:
    name = PurePosixPath(value).name.lower()
    return (name.startswith(("license", "licence", "copying", "copyright", "notice", "acknowledgements"))
            or name.endswith((".copyright", ".license", ".copying"))) or name in {
        "dist.license", "patents", "patents.av1"
    }


def command(arguments, **kwargs):
    return subprocess.check_output(arguments, stderr=subprocess.PIPE, **kwargs)


def git_bytes(root: Path, revision: str, name: str) -> bytes:
    return command(["git", "-C", str(root), "show", f"{revision}:{name}"])


def git_tree(root: Path, revision: str, prefixes=()):
    args = ["git", "-C", str(root), "ls-tree", "-r", "-z", revision]
    if prefixes:
        args += ["--", *prefixes]
    data = command(args)
    entries = []
    for raw in data.split(b"\0"):
        if raw:
            header, name = raw.split(b"\t", 1)
            mode, kind, digest = header.decode().split()
            entries.append((mode, kind, digest, name.decode()))
    return entries


def digest(path: Path) -> str:
    result = hashlib.sha256()
    with path.open("rb") as stream:
        for data in iter(lambda: stream.read(1024 * 1024), b""):
            result.update(data)
    return result.hexdigest()


def inside_guest(root: Path, relative: str) -> Path:
    """Resolve guest absolute/relative symlinks without escaping onto the host."""
    pending = deque(PurePosixPath(relative).parts)
    if pending and pending[0] == "/":
        pending.popleft()
    resolved = []
    followed = 0
    while pending:
        part = pending.popleft()
        if part in {"", "."}:
            continue
        if part == "..":
            if not resolved:
                raise ValueError("guest symlink escapes its root")
            resolved.pop()
            continue
        candidate = root.joinpath(*resolved, part)
        if candidate.is_symlink():
            followed += 1
            if followed > 40:
                raise ValueError("guest symlink loop")
            target = PurePosixPath(os.readlink(candidate))
            if target.is_absolute():
                resolved = []
            pending.extendleft(reversed([p for p in target.parts if p != "/"]))
        else:
            resolved.append(part)
    return root.joinpath(*resolved)


def paragraphs(text: str):
    result = {}
    previous = None
    for line in text.splitlines() + [""]:
        if not line:
            if result:
                yield result
            result, previous = {}, None
        elif line[:1].isspace() and previous:
            result[previous] += "\n" + line[1:]
        elif ":" in line:
            previous, value = line.split(":", 1)
            result[previous] = value.lstrip()


class Collector:
    def __init__(self, project: Path, output: Path, catalog: dict, overrides=None,
                 source_cache=None, fetch=False):
        self.project = project.resolve()
        self.output = output
        if output.exists():
            raise ValueError(f"refusing existing notice output: {output}")
        output.mkdir(parents=True)
        self.catalog = catalog
        self.overrides = overrides or {}
        self.components = []
        self.gaps = []
        self.roots = {}
        self.source_cache = source_cache
        self.fetch = fetch

    def gap(self, component, kind, detail, blocking=True):
        detail = str(detail).replace(str(self.project), "$PROJECT").replace(str(Path.home()), "$HOME")
        self.gaps.append(dict(component=component, kind=kind, detail=detail, blocking=blocking))

    def add_text(self, component: str, relative: str, data: bytes) -> str:
        safe_name(component)
        parts = PurePosixPath(relative)
        if parts.is_absolute() or ".." in parts.parts or not parts.parts:
            raise ValueError(f"unsafe notice path: {relative}")
        if not data or len(data) > MAX_NOTICE:
            raise ValueError(f"empty or oversized notice: {component}/{relative}")
        target = self.output / "texts" / component / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        if target.exists() and target.read_bytes() != data:
            raise ValueError(f"conflicting notice bytes: {component}/{relative}")
        target.write_bytes(data)
        return str(target.relative_to(self.output))

    def spec(self, name):
        spec = self.catalog["components"].get(name)
        seen = set()
        while spec and "alias" in spec:
            alias = spec["alias"]
            if alias in seen:
                raise ValueError("notice catalog alias cycle")
            seen.add(alias)
            spec = self.catalog["components"].get(alias)
        return spec

    def source_root(self, name, revision, spec):
        roots = [self.overrides[name]] if name in self.overrides else [
            self.project / p for p in spec["sources"]
        ]
        for root in roots:
            try:
                command(["git", "-C", str(root), "cat-file", "-e", f"{revision}^{{commit}}"])
                return root
            except (OSError, subprocess.CalledProcessError):
                pass
        raise ValueError(f"no source checkout contains the recorded revision {revision}")

    def git_notices(self, name, root, revision, prefixes=(), recurse=False, prefix="", seen=None,
                    exclusions=None):
        seen = seen or set()
        key = (str(root.resolve()), revision)
        if key in seen:
            return []
        seen.add(key)
        paths = []
        for mode, kind, oid, filename in git_tree(root, revision, prefixes):
            if kind == "blob" and (notice_name(filename) or "/licenses/" in "/" + filename.lower()):
                if mode == "120000":
                    # Do not follow a pinned Git symlink into a mutable checkout.
                    self.gap(name, "notice_symlink", prefix + filename)
                    continue
                paths.append(self.add_text(name, prefix + filename, git_bytes(root, revision, filename)))
            elif kind == "commit" and recurse:
                exclusion = (exclusions or {}).get(prefix + filename)
                if exclusion:
                    if exclusion.get("revision") != oid or not exclusion.get("reason"):
                        raise ValueError("submodule exclusion does not match the pinned build scope")
                    continue
                child = root / filename
                try:
                    paths += self.git_notices(name, child, oid, recurse=True,
                                              prefix=prefix + filename + "/", seen=seen,
                                              exclusions=exclusions)
                except (OSError, ValueError, subprocess.CalledProcessError):
                    self.gap(name, "submodule_notices_unavailable",
                             f"{prefix}{filename}@{oid}; its inclusion in this binary needs review")
        return paths

    def component(self, name, record, artifacts=None):
        spec = self.spec(name)
        source_url = record.get("source_repository", "")
        if not spec:
            if name in {"guest-control", "desktop"} and source_url == "urn:limen:source":
                return
            self.gap(name, "component_not_catalogued", source_url or "no source repository")
            return
        row = dict(id=name, version=record.get("version"), source_repository=source_url or spec["repository"],
                   source_revision=record.get("source_revision"), artifacts=artifacts or [],
                   notices=[], patches=[], source_delivery="not-prepared")
        self.components.append(row)
        revision = row["source_revision"]
        if not revision or not re.fullmatch(r"[A-Za-z0-9_.+/-]+", revision):
            self.gap(name, "source_revision_missing", "a recorded source revision is required")
            return
        try:
            root = self.source_root(name, revision, spec)
            self.roots[name] = root
            row["notice_scope_exclusions"] = spec.get("excluded_submodules", {})
            row["notices"] = self.git_notices(name, root, revision, spec.get("prefixes", ()),
                                             spec.get("submodules", False),
                                             exclusions=row["notice_scope_exclusions"])
            # These are separately cloned dependencies, not MoltenVK gitlinks.
            if name == "moltenvk":
                for child, pin in re.findall(r"^(.+)_repo_revision=([a-f0-9]{40})$",
                                             record.get("lock_text", ""), re.MULTILINE):
                    child_root = root / "External" / child
                    if child == "SPIRV-Headers":
                        child_root = root / "External/SPIRV-Tools/external/spirv-headers"
                    row["notices"] += self.git_notices(
                        name, child_root, pin, recurse=True, prefix="External/" + child + "/")
            if not row["notices"]:
                self.gap(name, "notices_missing", "the pinned source contains no selected notice")
        except (OSError, ValueError, subprocess.CalledProcessError) as error:
            self.gap(name, "source_notices_unavailable", str(error).splitlines()[0])
        patches = record.get("patches", {})
        if isinstance(patches, list):
            patches = {p.get("path", p.get("id")): p["sha256"] for p in patches}
        for filename, expected in patches.items():
            if not filename:
                self.gap(name, "recorded_patch_unavailable", "patch record lacks a path or id")
                continue
            path = self.project / filename
            if "/" not in filename and not path.is_file():
                candidates = [candidate for base in ("patches", "tools")
                              for candidate in (self.project / base).rglob(filename)
                              if candidate.is_file() and digest(candidate) == expected]
                if len(candidates) == 1:
                    path = candidates[0]
                    filename = str(path.relative_to(self.project))
            if not path.is_relative_to(self.project) or ".." in Path(filename).parts:
                self.gap(name, "unsafe_patch_path", filename)
                continue
            if not path.is_file() or digest(path) != expected:
                self.gap(name, "recorded_patch_unavailable", filename)
                continue
            output = self.output / "patches" / name / filename
            output.parent.mkdir(parents=True, exist_ok=True)
            output.write_bytes(path.read_bytes())
            row["patches"].append(dict(path=str(output.relative_to(self.output)), sha256=digest(output)))
            changed = re.findall(r"^\+\+\+ b/(.+)$", path.read_text(errors="replace"), re.MULTILINE)
            if any(notice_name(x) for x in changed):
                self.gap(name, "patched_notice_needs_review", filename)
        builder = record.get("builder")
        if builder:
            recipe = self.project / "scripts" / builder
            if recipe.is_file():
                target = self.output / "recipes" / name / builder
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(recipe, target)
                row["builder_recipe"] = str(target.relative_to(self.output))
                row["builder_recipe_scope"] = "current recipe snapshot; build-time identity requires source-package review"
        return row

    def directory_notices(self, name, root, prefix="", all_files=False):
        result = []
        if not root.is_dir():
            return result
        for path in sorted(root.rglob("*")):
            if path.is_file() and not path.is_symlink() and (all_files or notice_name(path.name)):
                result.append(self.add_text(name, prefix + str(path.relative_to(root)), path.read_bytes()))
        return result

    def tar_notices(self, name, archive, prefix="source-archive/"):
        result = []
        with tarfile.open(archive) as source:
            for entry in source.getmembers():
                if not (entry.isfile() or entry.issym() or entry.islnk()):
                    continue
                if notice_name(entry.name) or "/licenses/" in "/" + entry.name.lower():
                    if entry.isfile() and entry.size == 0:  # Empty build-directory placeholders.
                        continue
                    if PurePosixPath(entry.name).is_absolute() or ".." in PurePosixPath(entry.name).parts:
                        raise ValueError("unsafe archive notice path")
                    if entry.issym() or entry.islnk():
                        link = PurePosixPath(entry.linkname)
                        if link.is_absolute():
                            raise ValueError("absolute archive notice link")
                        parts = list(PurePosixPath(entry.name).parent.parts) if entry.issym() else []
                        for part in link.parts:
                            if part == "..":
                                if not parts:
                                    raise ValueError("archive notice link escapes its archive")
                                parts.pop()
                            elif part != ".":
                                parts.append(part)
                    if entry.size > MAX_NOTICE:
                        raise ValueError(f"oversized archive notice: {entry.name}")
                    try:
                        stream = source.extractfile(entry)
                    except KeyError as error:
                        raise ValueError(f"missing archive notice link target: {entry.name}") from error
                    if stream:
                        result.append(self.add_text(name, prefix + entry.name, stream.read(MAX_NOTICE + 1)))
        return result

    def cargo(self, packages, target="aarch64-apple-darwin"):
        args = ["cargo", "metadata", "--offline", "--locked", "--format-version", "1",
                "--filter-platform", target]
        if target == "aarch64-apple-darwin":
            args += ["--features", "limen-vmm/venus,limen-vmm/virgl-cgl"]
        data = json.loads(command(args, cwd=self.project))
        by_id = {p["id"]: p for p in data["packages"]}
        nodes = {n["id"]: n for n in data["resolve"]["nodes"]}
        todo = [p["id"] for p in data["packages"] if p["name"] in packages
                and p["id"] in data["workspace_members"]]
        if len(todo) != len(packages):
            raise ValueError("unknown Cargo root package")
        visited = set()
        while todo:
            identity = todo.pop()
            if identity in visited:
                continue
            visited.add(identity)
            for dependency in nodes[identity]["deps"]:
                if any(k["kind"] != "dev" for k in dependency["dep_kinds"]):
                    todo.append(dependency["pkg"])
        for identity in sorted(visited):
            if identity in data["workspace_members"]:
                continue
            package = by_id[identity]
            name = safe_name(f"crate-{package['name']}-{package['version']}")
            root = Path(package["manifest_path"]).parent
            notices = self.directory_notices(name, root)
            if package.get("license_file"):
                path = root / package["license_file"]
                if path.is_file() and path.resolve().is_relative_to(root.resolve()):
                    target = self.add_text(name, path.name, path.read_bytes())
                    if target not in notices:
                        notices.append(target)
            vcs_path = root / ".cargo_vcs_info.json"
            vcs = json.loads(vcs_path.read_text()) if vcs_path.is_file() else {}
            vcs_revision = vcs.get("git", {}).get("sha1")
            if not notices and vcs.get("git", {}).get("dirty"):
                self.gap(name, "published_crate_vcs_dirty", "repository revision cannot describe all published modifications")
            repository = package.get("repository") or ""
            # Some crates omit the repository-wide notices from their .crate.
            # Use their embedded publishing revision, never the upstream HEAD.
            if not notices and self.source_cache and vcs_revision and re.fullmatch(r"[a-f0-9]{40}", vcs_revision):
                match = re.fullmatch(r"https://github.com/([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+?)(?:\.git)?/?", repository)
                if match:
                    owner, repo = match.groups()
                    archive = self.source_cache / "cargo" / f"{owner}-{repo}-{vcs_revision}.tar.gz"
                    if self.fetch and not archive.is_file():
                        fetch_archive(archive, f"https://codeload.github.com/{owner}/{repo}/tar.gz/{vcs_revision}")
                    if archive.is_file():
                        notices += self.tar_notices(name, archive, "upstream-repository/")
            if not notices:
                self.gap(name, "notices_missing", "resolved crate has no licence text; prepare its recorded upstream revision")
            self.components.append(dict(id=name, version=package["version"], source_revision=vcs_revision,
                source_repository=package.get("repository"), package_source=package.get("source"),
                license_expression=package.get("license"), notices=notices,
                source_revision_basis="publisher .cargo_vcs_info metadata; not independent source attestation",
                scope="resolved non-dev Cargo closure; includes build dependencies",
                source_delivery="not-prepared"))
        sysroot = Path(command(["rustc", "--print", "sysroot"], text=True).strip())
        version = command(["rustc", "--version"], text=True).strip()
        notices = []
        for filename in ("COPYRIGHT-library.html",):
            path = sysroot / "share/doc/rust" / filename
            if path.is_file():
                notices.append(self.add_text("rust-standard-library", filename, path.read_bytes()))
        notices += self.directory_notices("rust-standard-library", sysroot / "share/doc/rust/licenses", "licenses/", all_files=True)
        if not notices:
            self.gap("rust-standard-library", "notices_missing", "Rust toolchain licence documents unavailable")
        self.components.append(dict(id="rust-standard-library", version=version, notices=notices,
            source_repository="https://github.com/rust-lang/rust", source_delivery="not-prepared"))

    def debian(self, root, label):
        status = root / "var/lib/dpkg/status"
        if not status.is_file():
            self.gap(label, "package_database_missing", "var/lib/dpkg/status")
            return
        common = []
        common_root = root / "usr/share/common-licenses"
        if common_root.is_dir():
            for path in sorted(common_root.iterdir()):
                resolved = inside_guest(root, str(path.relative_to(root)))
                if resolved.is_file():
                    common.append(self.add_text(label, "common-licenses/" + path.name, resolved.read_bytes()))
        for package in paragraphs(status.read_text()):
            if package.get("Status") != "install ok installed":
                continue
            name = package["Package"]
            identity = safe_name(f"{label}-{name}")
            version = package["Version"]
            source = package.get("Source", name)
            match = re.fullmatch(r"(\S+)(?: \((.+)\))?", source)
            source_name, source_version = match.groups() if match else (source, None)
            source_version = source_version or version
            row = dict(id=identity, package=name, version=version,
                architecture=package.get("Architecture"), source_package=source_name,
                source_version=source_version,
                source_repository="https://snapshot.debian.org/package/" + quote(source_name, safe="") + "/" + quote(source_version, safe="") + "/",
                source_delivery="not-prepared", notices=[], common_licenses=common)
            self.components.append(row)
            try:
                path = inside_guest(root, f"usr/share/doc/{name}/copyright")
                if not path.is_file():
                    raise ValueError("package copyright is absent")
                row["notices"].append(self.add_text(identity, "copyright", path.read_bytes()))
            except (ValueError, OSError) as error:
                self.gap(identity, "notices_missing", str(error))

    def relocated_debian(self, root, label):
        metadata = root / "packages.tsv"
        if not metadata.is_file():
            self.gap(label, "package_database_missing", "relocated packages.tsv is absent")
            return
        common = []
        common_root = root / "common-licenses"
        if common_root.is_dir():
            for path in sorted(common_root.iterdir()):
                if path.is_file() and not path.is_symlink():
                    common.append(self.add_text(label, "common-licenses/" + path.name, path.read_bytes()))
        for line in metadata.read_text().splitlines():
            fields = line.split("\t")
            if len(fields) != 5:
                raise ValueError("invalid relocated Debian package metadata")
            package, version, architecture, source, source_version = fields
            identity = safe_name(label + "-" + package.replace(":", "-"))
            safe_name(package.replace(":", "-"))
            copyright_path = root / "packages" / package / "copyright"
            notices = []
            if copyright_path.is_file() and not copyright_path.is_symlink():
                notices.append(self.add_text(identity, "copyright", copyright_path.read_bytes()))
            else:
                self.gap(identity, "notices_missing", "relocated package copyright is absent")
            self.components.append(dict(id=identity, package=package, version=version,
                architecture=architecture, source_package=source, source_version=source_version,
                source_repository="https://snapshot.debian.org/package/" + quote(source, safe="") + "/" + quote(source_version, safe="") + "/",
                notices=notices, common_licenses=common, source_delivery="not-prepared"))

    def finish(self, kind):
        rows = sorted(self.components, key=lambda row: row["id"])
        data = dict(schema_version=1, kind=kind, components=rows, gaps=self.gaps,
                    notices_complete=not any(g["blocking"] for g in self.gaps),
                    corresponding_source_delivery_complete=False)
        (self.output / "inventory.json").write_text(json.dumps(data, indent=2) + "\n")
        lines = ["# Third-party components", "",
                 "Original notice texts are preserved in texts/. This inventory records the",
                 "selected build inputs; it is not a licence-compliance certificate.",
                 "Source URLs identify upstream material. They do not constitute delivery",
                 "of the matching modified source or satisfy a written source offer.", "",
                 "| Component | Version / revision | Notice files |",
                 "|---|---|---|"]
        for row in rows:
            pin = row.get("version") or row.get("source_revision") or "see inventory"
            lines.append(f"| {row['id']} | {pin} | {len(row.get('notices', []))} |")
        lines += ["", "## Outstanding records", ""]
        if not self.gaps:
            lines.append("No missing notice was detected by this collector.")
        for gap in self.gaps:
            lines.append(f"- {gap['component']}: {gap['kind']} — {gap['detail']}")
        lines += ["", "Matching source delivery and the final distribution review remain separate release work.", ""]
        (self.output / "THIRD_PARTY_NOTICES.md").write_text("\n".join(lines))
        return data


def macho_uuids(path):
    result = subprocess.run(["dwarfdump", "--uuid", str(path)], capture_output=True, text=True)
    return set(re.findall(r"UUID: ([A-Fa-f0-9-]+) \(([^)]+)\)", result.stdout))


def fetch_archive(target, url, expected=None):
    target.parent.mkdir(parents=True, exist_ok=True)
    temporary = target.with_name(target.name + ".partial")
    subprocess.run(["curl", "--silent", "--show-error", "--fail", "--location",
                    "--proto", "=https", "--proto-redir", "=https", "--retry", "2",
                    "--max-time", "300", "--max-filesize", "536870912",
                    "--output", str(temporary), url], check=True)
    if expected and digest(temporary) != expected:
        temporary.unlink()
        raise ValueError("source archive does not match the recorded build input")
    temporary.rename(target)


def homebrew(collector, formula, files, prefix, source_cache, fetch):
    name = safe_name("homebrew-" + formula)
    root = (prefix / "opt" / formula).resolve()
    receipt_path = root / "INSTALL_RECEIPT.json"
    formula_path = root / ".brew" / (formula + ".rb")
    if not receipt_path.is_file() or not formula_path.is_file():
        collector.gap(name, "package_receipt_missing", formula)
        return
    receipt = json.loads(receipt_path.read_text())
    text = formula_path.read_text()
    version = root.name
    notices = []
    for path in root.iterdir():
        if path.is_file() and not path.is_symlink() and notice_name(path.name):
            notices.append(collector.add_text(name, path.name, path.read_bytes()))
    # Only the installed docs tree, never executable/package-manager caches.
    notices += collector.directory_notices(name, root / "share/doc", "installed-docs/")
    url_match = re.search(r'^\s*url "([^"]+)"', text, re.MULTILINE)
    sha_match = re.search(r'^\s*sha256 "([a-f0-9]{64})"', text, re.MULTILINE)
    archive = None
    if url_match and sha_match and "#{" not in url_match[1]:
        url, expected = url_match[1], sha_match[1]
        archive = source_cache / name / Path(urlparse(url).path).name
        if fetch and not archive.exists():
            fetch_archive(archive, url, expected)
        if archive.is_file():
            if digest(archive) != expected:
                raise ValueError(f"source archive mismatch for {formula}")
            notices += collector.tar_notices(name, archive)
    else:
        url, expected = None, None
    # Retain the build formula without a home-directory-bearing install receipt.
    recipe = collector.output / "recipes" / name / formula_path.name
    recipe.parent.mkdir(parents=True, exist_ok=True)
    recipe.write_text(text)
    associations = []
    for artifact in files:
        installed = root / "lib" / artifact.name
        if artifact.name == "zstd":
            installed = root / "bin/zstd"
        original = macho_uuids(installed) if installed.is_file() else set()
        same = bool(original) and original == macho_uuids(artifact)
        associations.append(dict(artifact=artifact.name, installed_uuid_matches=same))
        if not same:
            collector.gap(name, "binary_source_association_unverified", artifact.name)
    if not notices:
        collector.gap(name, "notices_missing", "installed package has no licence text; prepare the exact source archive")
    collector.components.append(dict(id=name, version=version, notices=notices,
        formula_tap=receipt.get("source", {}).get("tap"), source_archive_url=url,
        source_archive_sha256=expected, source_archive_prepared=bool(archive and archive.is_file()),
        source_delivery="prepared-locally-not-published" if archive and archive.is_file() else "not-prepared",
        artifacts=associations, builder_recipe=str(recipe.relative_to(collector.output))))


def host(collector, arguments):
    bundle = arguments.bundle / "Contents"
    provenance_path = bundle / "Resources/config/host-graphics-provenance.json"
    data = json.loads(provenance_path.read_text())
    components = data["components"]
    for name, record in components.items():
        collector.component(name, record)
    framework_files = []
    for path in (bundle / "Frameworks").rglob("*"):
        if path.is_file() and not path.is_symlink() and (
            path.suffix == ".dylib" or path.name in {"EGL", "GLESv2"}):
            framework_files.append(path)
    brew = {}
    for artifact in framework_files:
        name = artifact.name
        owner = collector.catalog["host_artifacts"].get(name)
        if owner == "virglrenderer" and "virgl-cgl" in artifact.parts:
            owner = "virgl-cgl"
        if owner:
            relative = str(artifact.relative_to(bundle))
            if owner not in components:
                collector.gap(owner, "artifact_without_provenance", relative)
            for row in collector.components:
                if row["id"] == owner:
                    row["artifacts"].append(relative)
            continue
        formula = collector.catalog["homebrew_artifacts"].get(name)
        if formula:
            brew.setdefault(formula, []).append(artifact)
        elif name == "libmetalirconverter.dylib":
            paths = collector.directory_notices("metal-shader-converter",
                bundle / "Resources/third-party/metal-shader-converter")
            if not paths:
                collector.gap("metal-shader-converter", "notices_missing", "use msc_bundle.py before collecting notices")
            collector.components.append(dict(id="metal-shader-converter", notices=paths,
                source_delivery="proprietary-SDK-see-separate-licence"))
        else:
            collector.gap("host", "unmapped_binary", str(artifact.relative_to(bundle)))
    zstd = bundle / "MacOS/zstd"
    if zstd.is_file():
        brew.setdefault("zstd", []).append(zstd)
    for formula, artifacts in sorted(brew.items()):
        try:
            homebrew(collector, formula, artifacts, arguments.homebrew_prefix,
                     arguments.source_cache, arguments.fetch_homebrew_sources)
        except (OSError, ValueError, subprocess.CalledProcessError, tarfile.TarError) as error:
            collector.gap("homebrew-" + formula, "package_notices_unavailable", str(error))
    ext4_path = bundle / "Resources/ext4-tools/provenance.json"
    if ext4_path.is_file():
        provenance = json.loads(ext4_path.read_text())
        upstream = provenance["upstream"]
        archive = collector.project / "build/upstream/e2fsprogs" / provenance["source_archive"]
        notices = collector.directory_notices("e2fsprogs", ext4_path.parent / "licenses", "bundled/")
        if archive.is_file() and digest(archive) == upstream["archive_sha256"]:
            notices += collector.tar_notices("e2fsprogs", archive)
        else:
            collector.gap("e2fsprogs", "source_archive_unavailable", provenance["source_archive"])
        row = dict(id="e2fsprogs", version=upstream["version"], source_revision=upstream["commit"],
                   source_repository=upstream["repository"], notices=notices,
                   source_archive_url=upstream["archive_url"],
                   source_delivery="not-prepared; includes Limen ext4 overlay modifications",
                   build_provenance={k: provenance[k] for k in ("builder", "configure_args", "cflags") if k in provenance})
        collector.components.append(row)
        if not notices:
            collector.gap("e2fsprogs", "notices_missing", "no e2fsprogs licence text")
    if not arguments.skip_cargo:
        collector.cargo(["limen-app", "limen-vmm", "limen-xpc"])


def guest(collector, arguments):
    root = arguments.root
    manifest_path = root / "usr/local/share/limen/runtime-manifest.toml"
    manifest = tomllib.loads(manifest_path.read_text())
    embedded = {"memory-guard": "usr/share/doc/earlyoom/limen", "dependencies": "opt/limen/dependencies",
                "media-client-probe": "opt/limen/media/vendor",
                "frame-limiter": "opt/limen/frame-limiter"}
    for name, record in manifest["components"].items():
        artifacts = [item["path"] for item in record.get("artifacts", [])]
        if name in embedded:
            paths = collector.directory_notices(name, root / embedded[name])
            if not paths:
                collector.gap(name, "notices_missing", embedded[name])
            collector.components.append(dict(id=name, version=record.get("version"),
                source_repository=record.get("source_repository"), source_revision=record.get("source_revision"),
                notices=paths, artifacts=artifacts, patches=record.get("patches", []),
                source_delivery="see-runtime-build-records"))
        else:
            collector.component(name, record, artifacts)
            if name in ("proton-media", "proton-media-plugins", "proton-media-wine",
                        "system-media-asf"):
                source = root / f"usr/share/doc/limen-{name}/source"
                files = sorted(path for path in source.iterdir() if path.is_file())
                row = collector.components[-1]
                row["corresponding_source"] = [dict(
                    path="/" + str(path.relative_to(root)), sha256=digest(path)) for path in files]
                row["source_delivery"] = "complete unmodified source, configuration and builder embedded in guest"
    collector.debian(root, "debian-arm64")
    x86 = root / "opt/limen/x86-rootfs"
    if x86.is_dir():
        collector.debian(x86, "debian-x86-64")
    # Preserve notices copied with independently built/relocated payloads too.
    for name, relative in (
        ("proton-distribution", "opt/limen/proton"),
        ("sfwbar-distribution", "opt/limen/sfwbar/share/doc"),
        ("plank-local-build", "usr/share/doc/libplank1/limen-build"),
    ):
        paths = collector.directory_notices(name, root / relative)
        if (root / relative).is_dir():
            collector.components.append(dict(id=name, notices=paths, source_delivery="see-runtime-build-records"))
    if (root / "opt/limen/chromium/chromium").exists():
        collector.relocated_debian(root / "opt/limen/chromium/licenses", "chromium-distribution")
    labwc = root / "usr/share/doc/labwc/limen-build"
    if labwc.is_dir():
        for archive in sorted(labwc.glob("*.tar.gz")):
            name = safe_name("desktop-source-" + archive.name.removesuffix(".tar.gz"))
            paths = collector.tar_notices(name, archive)
            collector.components.append(dict(id=name, notices=paths,
                source_delivery="base archive embedded; local patches and builder also required"))
    if not arguments.skip_cargo:
        collector.cargo(["limen-agent", "limen-probe"], "aarch64-unknown-linux-musl")


def kernel(collector, arguments):
    archive = arguments.source_archive
    match = re.fullmatch(r"linux-([0-9.]+)\.tar\.(?:xz|gz)", archive.name)
    if not match:
        raise ValueError("kernel source archive must name its upstream Linux version")
    version = match[1]
    paths = collector.tar_notices("linux", archive)
    if not paths:
        collector.gap("linux", "notices_missing", "kernel COPYING and LICENSES are unavailable")
    row = dict(id="linux", version=version, source_repository="https://git.kernel.org/pub/scm/linux/kernel/git/stable/linux.git",
               source_revision="v" + version, source_archive_url="https://cdn.kernel.org/pub/linux/kernel/v" + version.split(".")[0] + ".x/" + archive.name,
               notices=paths, source_delivery="not-prepared; matching config, local patches and recipes required")
    collector.components.append(row)
    for filename in ("config", "build-input.sha256"):
        path = (getattr(arguments, "config", None) if filename == "config" else None) or arguments.build / filename
        if not path.is_file():
            collector.gap("linux", "kernel_build_record_missing", filename)
            continue
        target = collector.output / "build-records/linux" / filename
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(path, target)
    selected_image = getattr(arguments, "image", None) or arguments.build / "Image"
    if not selected_image.is_file():
        collector.gap("linux", "kernel_image_missing", "selected kernel Image is absent")
    else:
        row["artifacts"] = [dict(path="kernel/Image", size=selected_image.stat().st_size,
                                 sha256=digest(selected_image))]


def notice_collection_payload(root):
    """Preserve notice bytes; publish portable preparation metadata.

    Inventory locators describe the builder, not corresponding-source delivery.
    Keep their original digest while removing local preparation directories.
    License texts and recipes are never rewritten.
    """
    if root.is_symlink():
        raise ValueError("notice collection contains a symlink")
    original_files = {}
    total = 0
    for path in sorted(root.rglob("*")):
        if path.is_symlink():
            raise ValueError("notice collection contains a symlink")
        if path.is_file():
            total += path.stat().st_size
            if total > MAX_NOTICE:
                raise ValueError("notice collection exceeds the package limit")
            data = path.read_bytes()
            if path == root / "inventory.json":
                original_inventory_sha256 = hashlib.sha256(data).hexdigest()

                def portable(value):
                    if isinstance(value, dict):
                        return {key: portable(item) for key, item in value.items()}
                    if isinstance(value, list):
                        return [portable(item) for item in value]
                    if isinstance(value, str) and value.startswith(("$PROJECT/", "$HOME/")):
                        return "build/input/" + PurePosixPath(value).name
                    return value

                inventory = portable(json.loads(data))
                data = (json.dumps(inventory, indent=2, sort_keys=True) + "\n").encode()
            original_files[path.relative_to(root).as_posix()] = {
                "encoding": "base64", "size": len(data), "data": base64.b64encode(data).decode("ascii")}
    return dict(inventory=inventory, original_files=original_files,
                source_inventory_sha256=original_inventory_sha256)


def runtime_package_payload(kernel_notices, records, initrd_origin, initrd_notices=None):
    """Bind original notice texts and qualified inventory to selected bytes.

    Prepared initrd input is optional. Missing or incomplete inputs remain
    explicit gaps; a matching artifact record is necessary even for a partial
    inventory. No collection asserts that corresponding source was delivered.
    """
    kernel_payload = notice_collection_payload(kernel_notices)
    linux = next((row for row in kernel_payload["inventory"]["components"] if row["id"] == "linux"), None)
    if not linux or records["kernel"] not in linux.get("artifacts", []):
        raise ValueError("kernel notice inventory does not match the selected package Image")
    payload = dict(schema_version=1, notices_complete=False,
        corresponding_source_delivery_complete=False,
        kernel=kernel_payload,
        initrd=dict(id="alpine-initramfs", selected_origin=initrd_origin,
                    artifact=records["initrd"], notices_complete=False,
                    source_delivery="matching Alpine inputs, notices and local initramfs modifications not collected"),
        guest=dict(artifact=records["guest_seed"],
                   notice_location="inside guest seed: /usr/local/share/limen/third-party",
                   notice_status="guest-stage inventory is separate; package composer does not qualify its completeness"),
        gaps=[dict(component="alpine-initramfs", kind="matching_notice_and_source_inputs_missing",
                   detail="Selected initrd is outside the Debian guest-stage inventory; collect its exact Alpine/BusyBox/package and local build inputs before publication."),
              dict(component="guest", kind="separate_guest_inventory",
                   detail="Retain and review the guest-stage inventory alongside this package record.")])
    if initrd_notices is not None:
        prepared = notice_collection_payload(initrd_notices)
        inventory = prepared["inventory"]
        if inventory.get("kind") != "alpine-initrd" or records["initrd"] not in inventory.get("artifacts", []):
            raise ValueError("initrd notice inventory does not match the selected package initrd")
        payload["initrd"].update(prepared)
        payload["initrd"]["notices_complete"] = inventory.get("notices_complete") is True
        payload["initrd"]["source_delivery"] = "local source preparation only; review inventory gaps before publication"
        payload["gaps"] = [gap for gap in payload["gaps"] if gap["component"] != "alpine-initramfs"]
        payload["gaps"].extend(inventory.get("gaps", []))
    return payload


def parse_overrides(values):
    result = {}
    for value in values:
        name, separator, root = value.partition("=")
        if not separator:
            raise ValueError("--source-root must be component=/absolute/path")
        safe_name(name)
        path = Path(root)
        if not path.is_absolute():
            raise ValueError("--source-root requires an absolute source path")
        result[name] = path
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--project", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--source-root", action="append", default=[])
    parser.add_argument("--allow-incomplete", action="store_true", help="development inventory only; retain all gaps")
    parser.add_argument("--skip-cargo", action="store_true", help="fixture/subset inventory; cannot qualify a complete bundle")
    commands = parser.add_subparsers(dest="kind", required=True)
    host_parser = commands.add_parser("host")
    host_parser.add_argument("--bundle", type=Path, required=True)
    host_parser.add_argument("--homebrew-prefix", type=Path, default=Path("/opt/homebrew"))
    host_parser.add_argument("--source-cache", type=Path, required=True)
    host_parser.add_argument("--fetch-homebrew-sources", action="store_true",
                             help="fetch pinned upstream source archives, including missing crate notices")
    guest_parser = commands.add_parser("guest")
    guest_parser.add_argument("--root", type=Path, required=True)
    guest_parser.add_argument("--source-cache", type=Path)
    guest_parser.add_argument("--fetch-sources", action="store_true")
    kernel_parser = commands.add_parser("kernel")
    kernel_parser.add_argument("--build", type=Path, required=True)
    kernel_parser.add_argument("--image", type=Path, help="selected Image when it differs from build/Image")
    kernel_parser.add_argument("--config", type=Path, help="selected kernel build configuration")
    kernel_parser.add_argument("--source-archive", type=Path, required=True)
    args = parser.parse_args()
    catalog = json.loads((args.project / "config/third-party-notices.json").read_text())
    collector = Collector(args.project, args.output, catalog, parse_overrides(args.source_root),
                          getattr(args, "source_cache", None), getattr(args, "fetch_homebrew_sources", False)
                          or getattr(args, "fetch_sources", False))
    if args.skip_cargo:
        collector.gap("cargo", "omitted_by_request", "subset inventory only", blocking=True)
    if args.kind == "host":
        host(collector, args)
    elif args.kind == "guest":
        guest(collector, args)
    else:
        kernel(collector, args)
    data = collector.finish(args.kind)
    print(json.dumps(dict(components=len(data["components"]), gaps=len(data["gaps"]),
                          notices_complete=data["notices_complete"],
                          corresponding_source_delivery_complete=False)))
    return 0 if args.allow_incomplete or data["notices_complete"] else 1


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, ValueError, subprocess.CalledProcessError, tarfile.TarError) as error:
        raise SystemExit(f"third-party notice collection failed: {error}")
