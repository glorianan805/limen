#!/usr/bin/env python3
"""Stage immutable GitHub release chunks and the app's reviewed runtime lock.

No upload, repository creation or release publication happens here. Every asset
is below GitHub's 2 GiB limit, including when the guest grows beyond that limit.
"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import re
import shutil
from urllib.parse import quote
from urllib.parse import urlsplit

try:
    from tools import runtime_release_gate, runtime_requirement, runtime_delta
except ImportError:
    import runtime_release_gate
    import runtime_requirement
    import runtime_delta

PART_SIZE = 64 * 1024**2
MAX_REVIEW_BYTES = 4 * 1024**2


def delta_parts(path, output, base, identity, version, part_size):
    """Large optional patches use the same bounded parallel downloader."""
    overall = hashlib.sha256()
    parts = []
    with path.open("rb") as source:
        for index in range((identity["size"] + part_size - 1) // part_size):
            name = f"LimenRuntime-{version}-{identity['sha256'][:16]}.delta.part{index:03}"
            digest, size = hashlib.sha256(), 0
            with (output / name).open("xb") as target:
                while size < part_size:
                    data = source.read(min(1024**2, part_size - size))
                    if not data:
                        break
                    target.write(data)
                    digest.update(data)
                    overall.update(data)
                    size += len(data)
            if not size:
                raise ValueError("delta changed during staging")
            parts.append(dict(url=f"{base}/{name}", size=size, sha256=digest.hexdigest()))
        if source.read(1):
            raise ValueError("delta grew during staging")
    if overall.hexdigest() != identity["sha256"] or sum(p["size"] for p in parts) != identity["size"]:
        raise ValueError("delta changed during staging")
    return parts


def _bounded_json(path: Path, limit: int) -> tuple[dict, bytes]:
    if path.is_symlink() or not path.is_file() or path.stat().st_size > limit:
        raise ValueError("missing, linked or oversized review input: " + str(path))

    def unique(pairs):
        result = {}
        for key, value in pairs:
            if key in result:
                raise ValueError("duplicate review JSON field: " + key)
            result[key] = value
        return result

    with path.open("rb") as stream:
        raw = stream.read(limit + 1)
    if len(raw) > limit:
        raise ValueError("review input grew beyond its limit")
    data = json.loads(raw, object_pairs_hook=unique)
    if not isinstance(data, dict):
        raise ValueError("review input must be a JSON object")
    return data, raw


def read_source_review(path: Path) -> dict:
    """Accept an explicit, bounded public summary; never upload a source folder.

    Ledger identities describe the preparer's local evidence. This does not
    verify its contents against the binary or establish source delivery.
    """
    data, raw = _bounded_json(path, MAX_REVIEW_BYTES)
    if set(data) != {"schema_version", "corresponding_source_delivery_complete",
                     "components", "ledgers"}:
        raise ValueError("source review has unknown or missing fields")
    if type(data["schema_version"]) is not int or data["schema_version"] != 1:
        raise ValueError("unsupported source review schema")
    if data["corresponding_source_delivery_complete"] is not False:
        raise ValueError("a preparation review cannot claim completed source delivery")
    components, ledgers = data["components"], data["ledgers"]
    if not isinstance(components, list) or len(components) > 4096:
        raise ValueError("source review components must be a bounded list")
    if not isinstance(ledgers, list) or len(ledgers) > 128:
        raise ValueError("source review ledgers must be a bounded list")
    identities = set()
    for row in components:
        if not isinstance(row, dict) or set(row) != {"id", "revision", "preparation"}:
            raise ValueError("invalid source review component")
        for field in ("id", "revision"):
            value = row[field]
            if not isinstance(value, str) or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9+_.:@~ -]{0,255}", value):
                raise ValueError("invalid source review " + field)
        if row["id"] in identities:
            raise ValueError("duplicate source review component")
        identities.add(row["id"])
        if row["preparation"] not in ("local-candidate", "partial", "missing"):
            raise ValueError("invalid source preparation state")
    names = set()
    for row in ledgers:
        if not isinstance(row, dict) or set(row) != {"name", "size", "sha256"}:
            raise ValueError("invalid source review ledger")
        if not isinstance(row["name"], str) or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,127}", row["name"]):
            raise ValueError("source review ledger name must be a plain filename")
        if row["name"] in names:
            raise ValueError("duplicate source review ledger")
        names.add(row["name"])
        if type(row["size"]) is not int or row["size"] <= 0:
            raise ValueError("invalid source review ledger size")
        if not isinstance(row["sha256"], str) or not re.fullmatch(r"[a-f0-9]{64}", row["sha256"]):
            raise ValueError("invalid source review ledger SHA-256")
    return {"input": {"size": len(raw), "sha256": hashlib.sha256(raw).hexdigest()},
            "components": components, "ledgers": ledgers}


def preflight_release_inputs(initrd_notices: str, source_review: str = "") -> None:
    """Fail before expensive builds when the explicit prepared input is absent."""
    if not initrd_notices or not Path(initrd_notices).is_absolute():
        raise ValueError("set LIMEN_INITRD_NOTICES to an absolute prepared Alpine notice directory")
    root = Path(initrd_notices)
    if root.is_symlink() or not root.is_dir():
        raise ValueError("LIMEN_INITRD_NOTICES must be an existing, unlinked prepared directory")
    inventory, _ = _bounded_json(root / "inventory.json", 16 * 1024**2)
    if inventory.get("schema_version") != 1 or inventory.get("kind") != "alpine-initrd":
        raise ValueError("LIMEN_INITRD_NOTICES must contain an Alpine initrd notice inventory")
    artifacts = inventory.get("artifacts", [])
    if not isinstance(artifacts, list) or len(artifacts) != 1:
        raise ValueError("prepared initrd notices need one selected initrd identity")
    artifact = artifacts[0]
    if (not isinstance(artifact, dict) or artifact.get("path") != "initrd/initramfs-limen"
            or type(artifact.get("size")) is not int or artifact["size"] <= 0
            or not isinstance(artifact.get("sha256"), str)
            or not re.fullmatch(r"[a-f0-9]{64}", artifact["sha256"])):
        raise ValueError("invalid prepared initrd identity")
    # The package composer checks this identity against the selected initrd.
    # Its original-text collector also enforces the full collection size bound.
    if source_review:
        if not Path(source_review).is_absolute():
            raise ValueError("LIMEN_SOURCE_PREPARATION_REVIEW must be an absolute JSON file")
        read_source_review(Path(source_review))


def source_review_receipt(inspected: dict, prepared: dict | None) -> dict:
    return {
        "schema_version": 1,
        "kind": "corresponding-source-review-receipt",
        "runtime_version": inspected["runtime_version"],
        "package": {"size": inspected["size"], "sha256": inspected["sha256"]},
        "package_members": inspected["members"],
        "preparation": prepared,
        "review_state": "required" if prepared else "prepared-input-not-provided",
        "source_binary_correspondence_verified": False,
        "corresponding_source_delivery_complete": False,
        "source_archives_included": False,
        "scope": ("Review-only receipt bound to the validated runtime package. "
                  "Ledger identities and preparation states are supplied evidence, "
                  "not a completed correspondence review, source offer or delivery."),
    }


def stage(package: Path, output: Path, repository: str, tag: str, version: str,
          *, part_size: int = PART_SIZE, source_review: Path | None = None,
          asset_base_url: str | None = None, delta: Path | None = None,
          delta_base: Path | None = None) -> dict:
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repository):
        raise ValueError("repository must be an explicit GitHub owner/name")
    if not tag or any(ord(c) < 32 for c in tag):
        raise ValueError("release tag must be nonempty without control characters")
    if not 0 < part_size < 2 * 1024**3:
        raise ValueError("release parts must be smaller than 2 GiB")
    prepared = read_source_review(source_review) if source_review else None
    base = f"https://github.com/{repository}/releases/download/{quote(tag, safe='')}"
    if asset_base_url:
        parsed = urlsplit(asset_base_url)
        if (parsed.scheme != "https" or not parsed.hostname or parsed.username or parsed.password
                or parsed.query or parsed.fragment):
            raise ValueError("asset base must be an HTTPS directory without credentials, query or fragment")
        base = asset_base_url.rstrip("/")
    # Validate the complete member/manifest contract before writing assets.
    # Reuse the inspector's archive identity instead of hashing it a second time.
    inspected = runtime_release_gate.inspect_package(package, version=version)
    record = runtime_requirement.validate_record({
        "format_version": 1, "runtime_version": version,
        "package_url": f"{base}/{quote(package.name, safe='')}",
        "package_sha256": inspected["sha256"], "package_size": inspected["size"],
    }, version, True)
    if delta:
        if delta_base is None:
            raise ValueError("delta staging requires its exact previous package")
        verified_delta = runtime_delta.verify(delta, delta_base, package)
        record = runtime_requirement.attach_delta(record, delta)
        if any(record["package_delta"][key] != value for key, value in verified_delta.items() if key != "url"):
            raise ValueError("delta metadata differs from canonical reconstruction")
        record["package_delta"]["url"] = f"{base}/LimenRuntime-{version}-{record['package_delta']['sha256']}.delta.tar.zst"
    if output.exists():
        raise ValueError(f"refusing to overwrite release staging directory: {output}")
    output.mkdir(parents=True)
    try:
        parts = []
        with package.open("rb") as source:
            for _ in range((record["package_size"] + part_size - 1) // part_size):
                name = f"LimenRuntime-{version}-{record['package_sha256'][:16]}.part{len(parts):03d}"
                digest = hashlib.sha256()
                size = 0
                with (output / name).open("xb") as destination:
                    while size < part_size:
                        data = source.read(min(1024 * 1024, part_size - size))
                        if not data:
                            break
                        destination.write(data)
                        digest.update(data)
                        size += len(data)
                parts.append({"url": f"{base}/{name}", "sha256": digest.hexdigest(), "size": size})
                if size == 0:
                    raise ValueError("runtime truncated while staging release chunks")
        record["package_parts"] = parts
        runtime_requirement.validate_record(record, version, True)
        # Detect replacement/mutation while staging, before accepting this lock.
        overall = hashlib.sha256()
        for metadata in parts:
            part = output / metadata["url"].rsplit("/", 1)[1]
            with part.open("rb") as stream:
                for data in iter(lambda: stream.read(1024 * 1024), b""):
                    overall.update(data)
        if overall.hexdigest() != record["package_sha256"]:
            raise ValueError("runtime changed while staging release chunks")
        if delta:
            identity = record["package_delta"]
            name = f"LimenRuntime-{version}-{identity['sha256']}.delta.tar.zst"
            if identity["size"] > part_size:
                identity["parts"] = delta_parts(delta, output, base, identity, version, part_size)
            else:
                shutil.copyfile(delta, output / name)
            identity["url"] = f"{base}/{name}"
            runtime_requirement.validate_record(record, version, True)
        (output / "runtime-requirement.json").write_text(
            json.dumps(record, indent=2, sort_keys=True) + "\n")
        (output / "source-review.json").write_text(
            json.dumps(source_review_receipt(inspected, prepared), indent=2, sort_keys=True) + "\n")
        return record
    except BaseException:
        shutil.rmtree(output)
        raise


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--repository", required=True)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--asset-base-url", help="optional immutable HTTPS mirror/CDN directory")
    parser.add_argument("--delta", type=Path)
    parser.add_argument("--delta-base", type=Path)
    parser.add_argument("--source-review", type=Path,
                        help="bounded preparation summary for review; source archives are not uploaded")
    args = parser.parse_args()
    record = stage(args.package, args.output, args.repository, args.tag, args.version,
                   source_review=args.source_review, asset_base_url=args.asset_base_url,
                   delta=args.delta, delta_base=args.delta_base)
    print(f"Staged {len(record['package_parts'])} verified runtime assets in {args.output}")


if __name__ == "__main__":
    main()
