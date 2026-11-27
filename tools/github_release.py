#!/usr/bin/env python3
"""Fail-closed release preparation and signed runtime reuse; never publishes."""
from __future__ import annotations
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import time
import tomllib
import urllib.request
from urllib.parse import urlparse, unquote

try:
    from tools.github_build import ROOT, CACHE, digest, runtime_inputs, tag_info, run, require_public_checkout
    from tools import runtime_requirement, runtime_release_gate, runtime_delta
except ImportError:
    from github_build import ROOT, CACHE, digest, runtime_inputs, tag_info, run, require_public_checkout
    import runtime_requirement
    import runtime_release_gate
    import runtime_delta


def json_file(path, value):
    Path(path).parent.mkdir(parents=True, exist_ok=True)
    Path(path).write_text(json.dumps(value, indent=2, sort_keys=True) + "\n")


def tool(*args, env=None):
    run("cargo", "run", "--quiet", "--locked", "-p", "limen-core", "--bin",
        "limen-manifest-tool", "--", *args, cwd=ROOT, env=env)


def verify(path, key_path, key_id):
    tool("verify", "--manifest", path, "--signature", str(path) + ".sig",
         "--public-key", key_path, "--key-id", key_id)


def sign(path, key_id, key_env):
    tool("sign", "--manifest", path, "--signature", str(path) + ".sig",
         "--key-id", key_id, "--key-env", key_env)


def fetch(url, path, expected):
    if not re.fullmatch("[a-f0-9]{64}", expected) or not url.startswith("https://"):
        raise ValueError("download needs HTTPS and an exact SHA-256")
    path.parent.mkdir(parents=True, exist_ok=True)
    # Do not print private signed URLs or HTTP errors containing them.
    try:
        with urllib.request.urlopen(url, timeout=120) as response, path.open("xb") as output:
            if not response.url.startswith("https://"):
                raise ValueError("download redirected away from HTTPS")
            shutil.copyfileobj(response, output)
    except Exception:
        raise ValueError("pinned download failed") from None
    if digest(path) != expected:
        raise ValueError("pinned download checksum mismatch")


def prepare_inputs():
    root = CACHE / "github/release-inputs"
    archive = CACHE / "github/release-inputs.tar.gz"
    if not archive.exists():
        fetch(os.environ["LIMEN_RELEASE_INPUTS_URL"], archive,
              os.environ["LIMEN_RELEASE_INPUTS_SHA256"])
    if digest(archive) != os.environ["LIMEN_RELEASE_INPUTS_SHA256"]:
        raise ValueError("release source bundle checksum mismatch")
    root.mkdir(parents=True, exist_ok=True)
    with tarfile.open(archive, "r:gz") as source:
        source.extractall(root, filter="data")
    delivery = json.loads((root / "source-delivery.json").read_text())
    if delivery.get("schema_version") != 1 or delivery.get("corresponding_source_delivery_complete") is not True:
        raise ValueError("reviewed corresponding-source delivery is required")
    records = delivery["files"]
    for name, identity in records.items():
        path = root / name
        if not path.resolve().is_relative_to(root.resolve()) or not path.is_file() or path.is_symlink():
            raise ValueError("invalid source bundle member")
        if digest(path) != identity["sha256"] or path.stat().st_size != identity["size"]:
            raise ValueError("source bundle member hash mismatch")
    actual = {p.relative_to(root).as_posix() for p in root.rglob("*") if p.is_file()}
    if actual != set(records) | {"source-delivery.json"}:
        raise ValueError("source bundle inventory is incomplete")
    notices = json.loads((root / "initrd-notices/inventory.json").read_text())
    initrd = root / "initramfs-limen"
    identity = {"path": "initrd/initramfs-limen", "size": initrd.stat().st_size,
                "sha256": digest(initrd)}
    if (notices.get("notices_complete") is not True or notices.get("kind") != "alpine-initrd"
            or notices.get("schema_version") != 1 or notices.get("artifacts") != [identity]):
        raise ValueError("Alpine initrd notices are incomplete")
    if not any((root / "sources").iterdir()):
        raise ValueError("corresponding-source archives are missing")
    target = CACHE / "boot/alpine-3.24.2/initramfs-limen"
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(root / "initramfs-limen", target)
    return root


def github_json(path):
    return json.loads(run("gh", "api", "--paginate", "--slurp", path,
                         capture_output=True, text=True).stdout)


def download_asset(repository, tag, name, output):
    run("gh", "release", "download", tag, "--repo", repository, "--pattern", name,
        "--dir", output)


def runtime_auxiliary_names():
    version = (ROOT / "config/runtime-version").read_text().strip()
    if not re.fullmatch(r"[A-Za-z0-9_.-]{1,64}", version) or version in {".", ".."}:
        raise ValueError("invalid runtime version")
    return ("guest-notices.json", "guest-notices.tar.gz",
            f"LimenRuntime-{version}-symbols.tar.zst")


def previous_runtime(repository, current_tag, key_path, key_id):
    groups = github_json(f"repos/{repository}/releases?per_page=100")
    releases = sorted((r for page in groups for r in page if not r["draft"]),
                      key=lambda r: r["published_at"], reverse=True)
    for release in releases:
        if release["tag_name"] == current_tag:
            continue
        try:
            tag_info(release["tag_name"])
        except ValueError:
            continue
        names = {asset["name"] for asset in release["assets"]}
        if not {"runtime-inputs.json", "runtime-inputs.json.sig", "guest-notices.json", "guest-notices.tar.gz"} <= names:
            continue
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary)
            for name in ("runtime-inputs.json", "runtime-inputs.json.sig"):
                download_asset(repository, release["tag_name"], name, output)
            verify(output / "runtime-inputs.json", key_path, key_id)
            record = json.loads((output / "runtime-inputs.json").read_text())
            if (record["inputs"]["sha256"] == runtime_inputs()["sha256"]
                    and set(record.get("auxiliary", {})) == set(runtime_auxiliary_names())
                    and set(runtime_auxiliary_names()) <= names):
                return release["tag_name"]
            # Compare the latest signed runtime rather than searching for an
            # older coincidental match after inputs changed.
            return ""
    return ""


def plan(tag, output):
    info = tag_info(tag)
    if os.environ["GITHUB_EVENT_NAME"] == "workflow_dispatch" and info["channel"] != "alpha":
        raise ValueError("manual builds can only create alpha drafts")
    require_public_checkout()
    for name in ("LIMEN_RUNTIME_MANIFEST_PUBLIC_KEY", "LIMEN_UPDATE_PUBLIC_KEY"):
        if len(base64.b64decode(os.environ[name].strip(), validate=True)) != 32:
            raise ValueError("invalid release public key: " + name)
    for name in ("LIMEN_RUNTIME_MANIFEST_KEY_ID", "LIMEN_UPDATE_KEY_ID", "LIMEN_CODESIGN_IDENTITY"):
        if not os.environ.get(name):
            raise ValueError("missing release variable: " + name)
    if not re.fullmatch(r"[A-Fa-f0-9]{40}", os.environ["LIMEN_CODESIGN_IDENTITY"]):
        raise ValueError("use the Developer ID certificate fingerprint as the hosted signing identity")
    resolved = run("git", "rev-parse", tag + "^{commit}", capture_output=True, text=True).stdout.strip()
    head = run("git", "rev-parse", "HEAD", capture_output=True, text=True).stdout.strip()
    if resolved != head:
        raise ValueError("release tag must already exist at the checked-out commit")
    repository = os.environ["GITHUB_REPOSITORY"]
    releases = github_json(f"repos/{repository}/releases?per_page=100")
    if any(r["tag_name"] == tag for page in releases for r in page):
        raise ValueError("a release already exists for this immutable tag")
    prepare_inputs()
    previous = previous_runtime(repository, tag, os.environ["LIMEN_RUNTIME_MANIFEST_PUBLIC_KEY_PATH"],
                                os.environ["LIMEN_RUNTIME_MANIFEST_KEY_ID"])
    json_file(output, dict(info, reuse_tag=previous, runtime_changed=not bool(previous)))


def reuse(tag, output):
    repository = os.environ["GITHUB_REPOSITORY"]
    output.mkdir(parents=True, exist_ok=False)
    for name in ("runtime-inputs.json", "runtime-inputs.json.sig"):
        download_asset(repository, tag, name, output)
    verify(output / "runtime-inputs.json", os.environ["LIMEN_RUNTIME_MANIFEST_PUBLIC_KEY_PATH"],
           os.environ["LIMEN_RUNTIME_MANIFEST_KEY_ID"])
    record = json.loads((output / "runtime-inputs.json").read_text())
    if record["inputs"]["sha256"] != runtime_inputs()["sha256"]:
        raise ValueError("runtime inputs changed after planning")
    if set(record.get("auxiliary", {})) != set(runtime_auxiliary_names()):
        raise ValueError("runtime receipt lacks the complete notice/symbols identities")
    for name in runtime_auxiliary_names():
        download_asset(repository, tag, name, output)
        if record["auxiliary"][name] != {"sha256": digest(output / name), "size": (output / name).stat().st_size}:
            raise ValueError("reused runtime auxiliary identity mismatch")
    requirement = runtime_requirement.validate_record(record["requirement"],
        Path(ROOT / "config/runtime-version").read_text().strip(), True)
    json_file(output / "runtime-requirement.json", requirement)
    package = output / "runtime.tar.zst"
    with package.open("xb") as assembled:
        for index, part in enumerate(requirement["package_parts"]):
            name = unquote(Path(urlparse(part["url"]).path).name)
            if not re.fullmatch(r"LimenRuntime-[A-Za-z0-9_.-]+", name):
                raise ValueError("invalid reused runtime part name")
            temporary = output / name
            fetch(part["url"], temporary, part["sha256"])
            if temporary.stat().st_size != part["size"]:
                raise ValueError("runtime part size mismatch")
            with temporary.open("rb") as source:
                shutil.copyfileobj(source, assembled)
    if digest(package) != requirement["package_sha256"] or package.stat().st_size != requirement["package_size"]:
        raise ValueError("reused runtime package identity mismatch")
    # This re-inspects the internal package contract. Signature verification of
    # the seed remains a packaging/app gate, backed by the signed outer receipt.
    runtime_release_gate.inspect_package(package, version=requirement["runtime_version"])
    run("gh", "attestation", "verify", package, "--repo", repository)


def release_assets(runtime, app, output):
    """Assemble reviewed sources, notices and an SPDX dependency inventory."""
    output.mkdir(parents=True, exist_ok=False)
    for path in runtime.iterdir():
        if path.is_file() and path.name != "runtime.tar.zst":
            shutil.copy2(path, output / path.name)
    prepared = prepare_inputs()
    for path in (prepared / "sources").iterdir():
        if not path.is_file() or path.is_symlink() or path.name in {"Limen.dmg", "SHA256SUMS"}:
            raise ValueError("source archives must be plain, uniquely named release assets")
        if (output / path.name).exists():
            raise ValueError("duplicate release asset")
        shutil.copy2(path, output / path.name)
    shutil.copy2(prepared / "source-delivery.json", output / "source-delivery.json")
    with tarfile.open(output / "notices.tar.gz", "x:gz") as archive:
        archive.add(app / "Contents/Resources/third-party", arcname="host")
        archive.add(prepared / "initrd-notices", arcname="initrd")
        # Keep the guest/kernel notices exactly as the runtime package carries them.
        with runtime_release_gate.stream_tar_zst(runtime / "runtime.tar.zst") as source:
            for member in source:
                if member.name == runtime_release_gate.NOTICES_PATH:
                    contents = source.extractfile(member)
                    member.name = "runtime-notices.json"
                    archive.addfile(member, contents)
    packages = []
    cargo = tomllib.loads((ROOT / "Cargo.lock").read_text())
    for index, package in enumerate(cargo["package"]):
        if package["name"].startswith("limen-") or package["name"] == "limen":
            continue
        packages.append({"name": package["name"], "SPDXID": f"SPDXRef-Cargo-{index}",
                         "versionInfo": package["version"], "downloadLocation": "NOASSERTION",
                         "filesAnalyzed": False, "licenseConcluded": "NOASSERTION",
                         "licenseDeclared": "NOASSERTION", "copyrightText": "NOASSERTION"})
    # Original component inventory is attached as a notice archive; retaining
    # NOASSERTION avoids inventing SPDX licence expressions from notice prose.
    components = json.loads((app / "Contents/Resources/third-party/notices/inventory.json").read_text())["components"]
    components += json.loads((runtime / "guest-notices.json").read_text())["components"]
    for index, row in enumerate(components):
        packages.append({"name": row["id"], "SPDXID": f"SPDXRef-Native-{index}",
                         "versionInfo": str(row.get("version", row.get("revision", "unknown"))),
                         "downloadLocation": "NOASSERTION", "filesAnalyzed": False,
                         "licenseConcluded": "NOASSERTION", "licenseDeclared": "NOASSERTION",
                         "copyrightText": "NOASSERTION"})
    identity = os.environ["GITHUB_SHA"]
    json_file(output / "sbom.spdx.json", {"spdxVersion": "SPDX-2.3", "dataLicense": "CC0-1.0",
        "SPDXID": "SPDXRef-DOCUMENT", "name": "Limen release dependencies",
        "documentNamespace": f'https://github.com/{os.environ["GITHUB_REPOSITORY"]}/sbom/{identity}',
        "creationInfo": {"created": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
                         "creators": ["Tool: Limen release builder"]},
        "packages": packages, "relationships": [{"spdxElementId": "SPDXRef-DOCUMENT",
            "relationshipType": "DESCRIBES", "relatedSpdxElement": p["SPDXID"]} for p in packages]})


def runtime_receipt(directory):
    record = {"schema_version": 1, "inputs": runtime_inputs(),
              "auxiliary": {name: {"sha256": digest(directory / name), "size": (directory / name).stat().st_size}
                            for name in runtime_auxiliary_names()},
              "requirement": json.loads((directory / "runtime-requirement.json").read_text())}
    json_file(directory / "runtime-inputs.json", record)
    sign(directory / "runtime-inputs.json", os.environ["LIMEN_RUNTIME_MANIFEST_KEY_ID"],
         "LIMEN_RUNTIME_MANIFEST_SIGNING_KEY")


def verify_delta_assets(directory, delta, package):
    chunks = delta.get("parts") or [delta]
    names = [unquote(Path(urlparse(chunk["url"]).path).name) for chunk in chunks]
    if any(not re.fullmatch(r"LimenRuntime-[A-Za-z0-9_.-]+", name) for name in names):
        raise ValueError("invalid delta asset name")
    paths = [directory / name for name in names]
    if not any(path.exists() for path in paths):
        return set()  # A reused requirement can retain prior release URLs.
    previous = os.environ.get("LIMEN_RUNTIME_DELTA_BASE_PACKAGE")
    if not previous:
        raise ValueError("delta publication requires the reviewed previous package")
    with tempfile.TemporaryDirectory(prefix="limen-release-delta-") as temporary:
        envelope = Path(temporary) / "delta.tar.zst"
        with envelope.open("xb") as target:
            for path, chunk in zip(paths, chunks):
                if (path.is_symlink() or not path.is_file() or path.stat().st_size != chunk["size"]
                        or digest(path) != chunk["sha256"]):
                    raise ValueError("release delta part identity mismatch")
                with path.open("rb") as source:
                    shutil.copyfileobj(source, target, 1024**2)
        if envelope.stat().st_size != delta["size"] or digest(envelope) != delta["sha256"]:
            raise ValueError("release delta identity mismatch")
        canonical = runtime_delta.verify(envelope, Path(previous), package)
        if any(delta.get(key) != value for key, value in canonical.items() if key != "url"):
            raise ValueError("release delta metadata differs from canonical reconstruction")
    return set(names)


def verify_assets(directory, runtime):
    # A numbered compressed fragment is not a standalone archive. Verify each
    # fragment's identity against the signed runtime inputs.
    record = json.loads((runtime / "runtime-inputs.json").read_text())
    with tempfile.NamedTemporaryFile(mode="w", suffix=".pub") as public:
        public.write(os.environ["LIMEN_RUNTIME_MANIFEST_PUBLIC_KEY"] + "\n")
        public.flush()
        verify(runtime / "runtime-inputs.json", public.name, os.environ["LIMEN_RUNTIME_MANIFEST_KEY_ID"])
    requirement = record["requirement"]
    package = runtime / "runtime.tar.zst"
    requirement_path = runtime / "runtime-requirement.json"
    if json.loads(requirement_path.read_text()) != requirement:
        raise ValueError("runtime requirement differs from its signed receipt")
    runtime_release_gate.inspect_package(package, requirement=requirement_path)
    for part in requirement["package_parts"]:
        name = unquote(Path(urlparse(part["url"]).path).name)
        if not re.fullmatch(r"LimenRuntime-[A-Za-z0-9_.-]+", name):
            raise ValueError("invalid runtime part name")
        path = directory / name
        if path.is_symlink() or digest(path) != part["sha256"] or path.stat().st_size != part["size"]:
            raise ValueError("release runtime part identity mismatch")
    if delta := requirement.get("package_delta"):
        verify_delta_assets(directory, delta, package)


def validate_update_config(path):
    record = json.loads(path.read_text())
    if set(record) != {"repository", "public_key", "key_id", "current_version"}:
        raise ValueError("invalid update configuration")
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", record["repository"]):
        raise ValueError("invalid update repository")
    if len(base64.b64decode(record["public_key"], validate=True)) != 32 or not record["key_id"]:
        raise ValueError("invalid update trust")
    tag_info("v" + record["current_version"])
    return record


# Bounds how long an older signed offer stays usable if release discovery is
# manipulated. A quarterly security refresh release on each channel keeps its
# newest feed valid.
FEED_LIFETIME_DAYS = 180


def feed(tag, directory):
    info = tag_info(tag)
    dmg = directory / "Limen.dmg"
    record = {"schema_version": 1, "channel": info["channel"], "tag": tag,
              "version": info["version"], "expires_unix": int(time.time()) + FEED_LIFETIME_DAYS * 86400,
              "download_url": f'https://github.com/{os.environ["GITHUB_REPOSITORY"]}/releases/download/{tag}/Limen.dmg',
              "sha256": digest(dmg), "size": dmg.stat().st_size}
    path = directory / (info["channel"] + ".json")
    json_file(path, record)
    sign(path, os.environ["LIMEN_UPDATE_KEY_ID"], "LIMEN_UPDATE_SIGNING_KEY")
    with tempfile.NamedTemporaryFile(mode="w", suffix=".pub") as public:
        public.write(os.environ["LIMEN_UPDATE_PUBLIC_KEY"] + "\n")
        public.flush()
        verify(path, public.name, os.environ["LIMEN_UPDATE_KEY_ID"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["plan", "prepare-inputs", "reuse", "runtime-receipt",
                                          "feed", "validate-update-config", "checksums", "assets", "verify-assets"])
    parser.add_argument("path", nargs="?", type=Path)
    parser.add_argument("--tag")
    parser.add_argument("--runtime", type=Path)
    parser.add_argument("--app", type=Path)
    args = parser.parse_args()
    if args.command == "plan": plan(args.tag, args.path)
    elif args.command == "prepare-inputs": prepare_inputs()
    elif args.command == "reuse": reuse(args.tag, args.path)
    elif args.command == "runtime-receipt": runtime_receipt(args.path)
    elif args.command == "feed": feed(args.tag, args.path)
    elif args.command == "validate-update-config": validate_update_config(args.path)
    elif args.command == "assets": release_assets(args.runtime, args.app, args.path)
    elif args.command == "verify-assets": verify_assets(args.path, args.runtime)
    elif args.command == "checksums":
        lines = []
        for path in sorted(args.path.iterdir()):
            if path.is_file() and path.name != "SHA256SUMS":
                if path.stat().st_size >= 2 * 1024**3:
                    raise ValueError("release asset reaches GitHub's 2 GiB limit")
                lines.append(f"{digest(path)}  {path.name}\n")
        (args.path / "SHA256SUMS").write_text("".join(lines))


if __name__ == "__main__":
    main()
