#!/usr/bin/env python3
"""Inventory a selected Alpine initrd without executing or extracting its files.

Only byte-identical APK members establish a package association. Prepared source
archives must match the pinned APKBUILD digests; source delivery stays a separate,
unfinished release task. All outputs go to a new caller-selected directory.
"""
from __future__ import annotations

import argparse
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
import gzip
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import stat
import subprocess
import tarfile
from urllib.parse import quote

try:
    from .third_party_notices import Collector, digest, safe_name
except ImportError:
    from third_party_notices import Collector, digest, safe_name

MAX_CPIO_BYTES = 128 * 1024 * 1024
MAX_MEMBER_BYTES = 32 * 1024 * 1024
MAX_MEMBERS = 100000


def read_newc(path):
    with gzip.open(path, "rb") as stream:
        data = stream.read(MAX_CPIO_BYTES + 1)
    if len(data) > MAX_CPIO_BYTES:
        raise ValueError("initrd exceeds the inventory size limit")
    offset, members = 0, {}
    while offset + 110 <= len(data):
        header = data[offset:offset + 110]
        if header[:6] not in (b"070701", b"070702"):
            raise ValueError("expected a newc initrd")
        fields = [int(header[6 + i * 8:14 + i * 8], 16) for i in range(13)]
        mode, size, namesize = fields[1], fields[6], fields[11]
        if not 1 <= namesize <= 4096 or size > MAX_MEMBER_BYTES:
            raise ValueError("invalid initrd member size")
        name_bytes = data[offset + 110:offset + 110 + namesize]
        if len(name_bytes) != namesize or name_bytes[-1:] != b"\0":
            raise ValueError("truncated initrd name")
        name = name_bytes[:-1].decode("utf-8")
        offset = (offset + 110 + namesize + 3) & ~3
        body = data[offset:offset + size]
        if len(body) != size:
            raise ValueError("truncated initrd member")
        offset = (offset + size + 3) & ~3
        if name == "TRAILER!!!":
            if any(data[offset:]):
                raise ValueError("additional initrd archive or trailing data")
            return members
        name = name.removeprefix("./")
        parts = PurePosixPath(name)
        if parts.is_absolute() or ".." in parts.parts or "\0" in name:
            raise ValueError("unsafe initrd member path")
        if name in members or len(members) >= MAX_MEMBERS:
            raise ValueError("duplicate or excessive initrd members")
        if header[:6] == b"070702" and sum(body) & 0xffffffff != fields[12]:
            raise ValueError("initrd member checksum mismatch")
        if stat.S_ISREG(mode) and fields[4] > 1:
            raise ValueError("hard-linked initrd files require explicit inventory support")
        members[name] = dict(mode=mode, data=body)
    raise ValueError("initrd lacks its trailer")


def artifact(data, path):
    return dict(path=path, size=len(data), sha256=hashlib.sha256(data).hexdigest())


def apk_matches(apk, wanted):
    """Read concatenated APKv2 tar streams; never run maintainer scripts."""
    with tarfile.open(apk, ignore_zeros=True) as archive:
        metadata = archive.extractfile(".PKGINFO").read(MAX_MEMBER_BYTES).decode()
        fields = {}
        for line in metadata.splitlines():
            if " = " in line:
                key, value = line.split(" = ", 1)
                if key in {"pkgname", "pkgver", "origin", "commit", "license", "url"}:
                    if key in fields:
                        raise ValueError("duplicate APK identity field")
                    fields[key] = value
        matches = []
        for member in archive:
            if member.isfile() and 0 < member.size <= MAX_MEMBER_BYTES:
                data = archive.extractfile(member).read()
                for path, expected in wanted.get(hashlib.sha256(data).hexdigest(), []):
                    if data == expected:
                        matches.append(dict(artifact(data, path), apk_member=member.name))
        if not matches:
            return None
        for key in ("pkgname", "pkgver", "origin", "commit"):
            safe_name(fields[key])
        if not re.fullmatch(r"[0-9a-f]{40}", fields["commit"]):
            raise ValueError("APK lacks a full packaging commit")
        return dict(fields, apk=apk.name, apk_sha256=digest(apk),
                    metadata=metadata.encode(), matches=matches)


def collect_source(collector, origin, commit, source):
    if not source or source.get("aports_commit") != commit:
        collector.gap(origin, "matching_source_recipe_missing", commit)
        return []
    directory = Path(source["aports_directory"])
    listing = json.loads(Path(source["aports_listing"]).read_text())
    entries = {entry["name"]: entry for entry in listing}
    copied = []
    for name, entry in sorted(entries.items()):
        if entry["type"] != "file" or PurePosixPath(name).name != name:
            raise ValueError("unsupported packaging source entry")
        expected_url = f"https://raw.githubusercontent.com/alpinelinux/aports/{commit}/main/{origin}/{quote(name, safe='')}"
        if entry["download_url"] != expected_url:
            raise ValueError("packaging source listing does not use the APK commit")
        data = (directory / name).read_bytes()
        blob = hashlib.sha1(b"blob " + str(len(data)).encode() + b"\0" + data).hexdigest()
        if blob != entry["sha"]:
            raise ValueError("packaging source file differs from its pinned Git blob")
        target = collector.output / "recipes/alpine" / origin / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
        copied.append(str(target.relative_to(collector.output)))
    paths = collector.directory_notices(origin, directory)
    recipe = (directory / "APKBUILD").read_text()
    for item in source.get("source_archives", []):
        path = Path(item["path"])
        expected = item["sha512"]
        if not re.search(r"^" + re.escape(expected) + r"  " + re.escape(path.name) + r"$", recipe, re.M):
            raise ValueError("source digest is not in the pinned APKBUILD")
        if not path.is_file():
            collector.gap(origin, "source_archive_missing", item["url"])
            continue
        if hashlib.sha512(path.read_bytes()).hexdigest() != expected:
            raise ValueError("source archive differs from its pinned APKBUILD")
        paths += collector.tar_notices(origin, path)
        # A few projects place their original notices inside source files.
        # Preserve those files verbatim and retain any manual review gap.
        with tarfile.open(path) as archive:
            for member_name in item.get("inline_notice_members", []):
                member = archive.getmember(member_name)
                if not member.isfile() or not 0 < member.size <= MAX_MEMBER_BYTES:
                    raise ValueError("invalid inline notice member")
                paths.append(collector.add_text(origin, "inline-source/" + member_name,
                                                archive.extractfile(member).read()))
    # Generic licence text can be separate from an original source header.
    # Require an explicit, dated artifact-scope record; never invent a copyright
    # holder or substitute a different project\'s permissive licence notice.
    supplements = source.get("supplemental_notices", [])
    for item in supplements:
        license_id = item["license"]
        safe_name(license_id)
        if (not item.get("url", "").startswith("https://") or not item.get("scope")
                or not re.fullmatch(r"\d{4}-\d{2}-\d{2}", item.get("checked_at", ""))):
            raise ValueError("supplemental licence requires a dated source and artifact scope")
        body = Path(item["path"]).read_bytes()
        if hashlib.sha256(body).hexdigest() != item["sha256"]:
            raise ValueError("supplemental licence differs from its recorded original bytes")
        paths.append(collector.add_text(origin, "supplemental-licenses/" + license_id + ".txt", body))
    review = source.get("notice_review", {})
    reviewed = bool(supplements and review.get("scope") and review.get("sources")
                    and re.fullmatch(r"\d{4}-\d{2}-\d{2}", review.get("checked_at", "")))
    if source.get("notice_review_required") and not reviewed:
        collector.gap(origin, "inline_notice_applicability_review",
                      "Original inline notices are preserved; review complete licence text and applicability before publication.")
    if not paths:
        collector.gap(origin, "notice_text_missing",
                      "Pinned package metadata declares a licence, but its original source files contain no standalone licence text; review applicability and retain original files.")
    return paths


def collect(arguments):
    image = read_newc(arguments.image)
    if digest(arguments.base_initrd) != arguments.base_sha256:
        raise ValueError("original Alpine initrd differs from the selected recipe pin")
    if digest(arguments.modloop) != arguments.modloop_sha256:
        raise ValueError("Alpine modloop differs from the selected recipe pin")
    original = read_newc(arguments.base_initrd)
    collector = Collector(arguments.project, arguments.output, {"components": {}})
    regular = {name: member["data"] for name, member in image.items() if stat.S_ISREG(member["mode"])}
    wanted = defaultdict(list)
    for name, data in regular.items():
        if not name.startswith("usr/lib/modules/"):
            wanted[hashlib.sha256(data).hexdigest()].append((name, data))
    packages = []
    for apk in sorted(arguments.apks.glob("*.apk")):
        row = apk_matches(apk, wanted)
        if row:
            packages.append(row)
    sources = json.loads(arguments.source_inputs.read_text())["origins"]
    by_origin, matched = defaultdict(list), set()
    for package in packages:
        by_origin[package["origin"]].append(package)
        matched.update(item["path"] for item in package["matches"])
    for origin, rows in sorted(by_origin.items()):
        commits = {row["commit"] for row in rows}
        if len(commits) != 1:
            raise ValueError("one initrd source origin has multiple packaging commits")
        commit = commits.pop()
        notices = collect_source(collector, origin, commit, sources.get(origin))
        records = []
        for row in rows:
            target = collector.output / "build-records/apk" / (row["pkgname"] + ".PKGINFO")
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(row.pop("metadata"))
            records.append(row)
        collector.components.append(dict(id=origin, version=rows[0]["pkgver"],
            source_repository="https://gitlab.alpinelinux.org/alpine/aports",
            source_revision=commit, notices=notices, packages=records,
            source_preparation=sources.get(origin), source_delivery="local inputs prepared; not delivered"))
    modules = {name: data for name, data in regular.items() if name.startswith("usr/lib/modules/")}
    def match_module(item):
        name, data = item
        source_name = name.removeprefix("usr/lib/")
        candidate = subprocess.check_output(["7z", "x", "-so", "-spd", str(arguments.modloop), source_name],
                                            stderr=subprocess.PIPE)
        if data != candidate:
            raise ValueError("initrd module differs from Alpine modloop: " + name)
        return artifact(data, name)
    with ThreadPoolExecutor(max_workers=4) as pool:
        module_records = list(pool.map(match_module, modules.items()))
    kernel_notices = collector.tar_notices("alpine-linux-modules", arguments.linux_source)
    collector.components.append(dict(id="alpine-linux-modules", notices=kernel_notices,
        version=sorted({PurePosixPath(name).parts[3] for name in modules}),
        source_archive=arguments.linux_source.name, artifacts=module_records,
        binary_origin=dict(path=arguments.modloop.name, sha256=arguments.modloop_sha256),
        source_delivery="upstream Linux archive prepared; exact Alpine packaging revision remains unconfirmed"))
    collector.gap("alpine-linux-modules", "matching_alpine_kernel_packaging_unconfirmed",
                  "Module bytes match the pinned Alpine modloop, but its exact APK packaging/config/patch provenance has not been established.")
    matched.update(modules)
    local = b"#!/bin/sh\necho LIMEN_DIRECT_BOOT_OK\nexec /bin/sh\n"
    if regular.get("direct-init") == local:
        target = collector.output / "local/initrd/direct-init"
        target.parent.mkdir(parents=True)
        target.write_bytes(local)
        local_notices = []
        for filename in ("LICENSE-MIT", "LICENSE-APACHE"):
            local_notices.append(collector.add_text("limen-initrd", filename,
                                                    (arguments.project / filename).read_bytes()))
        collector.components.append(dict(id="limen-initrd", notices=local_notices,
            artifacts=[artifact(local, "direct-init")],
            source_delivery="actual local init source included; builder snapshot is not historical build proof"))
        matched.add("direct-init")
    metadata = []
    for name, data in regular.items():
        if name.startswith("var/cache/misc/modloop-virt.SIGN.") and original.get(name, {}).get("data") == data:
            metadata.append(artifact(data, name))
            matched.add(name)
    if metadata:
        collector.components.append(dict(id="alpine-release-signatures", artifacts=metadata, notices=[],
            binary_origin="unchanged release metadata in the pinned original initramfs"))
    for name in sorted(regular.keys() - matched):
        collector.gap("alpine-initramfs", "unassociated_file", name)
    for name, member in image.items():
        if not stat.S_ISREG(member["mode"]) and not stat.S_ISDIR(member["mode"]):
            if original.get(name) != member:
                collector.gap("alpine-initramfs", "changed_special_member", name)
    for relative in ("scripts/build-bootstrap-guest", "scripts/fetch-alpine-bootstrap"):
        target = collector.output / "recipes/limen" / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes((arguments.project / relative).read_bytes())
    data = collector.finish("alpine-initrd")
    data["artifacts"] = [dict(path="initrd/initramfs-limen", size=arguments.image.stat().st_size,
                              sha256=digest(arguments.image))]
    data["original_initrd"] = dict(path=arguments.base_initrd.name, sha256=arguments.base_sha256)
    data["recipe_snapshot_status"] = "current snapshot only; selected initrd lacks later GPU-module additions"
    data["base_delta"] = dict(
        added=sorted(image.keys() - original.keys()),
        removed=sorted(original.keys() - image.keys()),
        changed=sorted(name for name in image.keys() & original.keys() if image[name] != original[name]))
    # Local paths are preparation locators, not public corresponding-source URLs.
    encoded = json.dumps(data, indent=2).replace(str(arguments.project.resolve()), "$PROJECT")
    (arguments.output / "inventory.json").write_text(encoded + "\n")
    return data


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--project", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--image", type=Path, required=True)
    parser.add_argument("--base-initrd", type=Path, required=True)
    parser.add_argument("--base-sha256", required=True)
    parser.add_argument("--modloop", type=Path, required=True)
    parser.add_argument("--modloop-sha256", required=True)
    parser.add_argument("--linux-source", type=Path, required=True)
    parser.add_argument("--apks", type=Path, required=True)
    parser.add_argument("--source-inputs", type=Path, required=True)
    parser.add_argument("--allow-incomplete", action="store_true")
    args = parser.parse_args()
    data = collect(args)
    print(json.dumps(dict(components=len(data["components"]), gaps=len(data["gaps"]),
                          notices_complete=data["notices_complete"], corresponding_source_delivery_complete=False)))
    return 0 if args.allow_incomplete or data["notices_complete"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
