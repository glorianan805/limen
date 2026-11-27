#!/usr/bin/env python3
"""Prepare exact Debian sources through signed snapshot indexes, within a budget.

No package script is executed. A local source candidate is never labelled as
completed corresponding-source delivery. Existing matching files are reusable.
"""
from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import lzma
from pathlib import Path, PurePosixPath
import re
import shutil
import subprocess
import time

try:
    from .third_party_notices import paragraphs
except ImportError:
    from third_party_notices import paragraphs


def sha256(path):
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def safe_relative(value):
    p = PurePosixPath(value)
    if not p.parts or p.is_absolute() or ".." in p.parts or p.as_posix() != value:
        raise ValueError("unsafe source path")
    return p


def checksums(value):
    result = {}
    for line in value.splitlines():
        if not line.strip():
            continue
        digest, size, name = line.split()
        safe_relative(name)
        if not re.fullmatch("[0-9a-f]{64}", digest) or not size.isdigit():
            raise ValueError("invalid signed source checksum record")
        row = dict(sha256=digest, size=int(size))
        if name in result:
            raise ValueError("duplicate signed source checksum record")
        result[name] = row
    return result


def cleartext(raw):
    text = raw.decode("utf-8")
    if text.startswith("-----BEGIN PGP SIGNED MESSAGE-----"):
        text = text.split("\n\n", 1)[1].split("-----BEGIN PGP SIGNATURE-----", 1)[0]
        text = "\n".join(line[2:] if line.startswith("- ") else line for line in text.splitlines())
    return text


def fetch(url, destination, expected=None, maximum=32 * 1024 * 1024):
    if not url.startswith("https://snapshot.debian.org/"):
        raise ValueError("only the selected Debian HTTPS snapshot may supply sources")
    if destination.exists():
        if expected and (destination.stat().st_size != expected["size"] or sha256(destination) != expected["sha256"]):
            raise ValueError("existing source file differs from signed index: " + str(destination))
        return
    destination.parent.mkdir(parents=True, exist_ok=True)
    temporary = destination.with_name(destination.name + ".download")
    if temporary.exists():
        temporary.unlink()
    limit = expected["size"] if expected else maximum
    # curl applies --max-filesize to redirect responses too. Snapshot redirects
    # can exceed a 195-byte detached signature; final payload identity remains
    # strictly bounded below by its signed size and digest.
    transfer_limit = max(limit, 1024 * 1024)
    timeout = max(45, min(180, limit // (8 * 1024 * 1024) + 1))
    try:
        subprocess.run(["curl", "--fail", "--location", "--silent", "--show-error",
                        "--max-time", str(timeout), "--max-filesize", str(transfer_limit),
                        "--proto", "=https", "--proto-redir", "=https",
                        "--output", str(temporary), url], check=True, stderr=subprocess.PIPE)
        if temporary.stat().st_size > limit:
            raise ValueError("source download exceeded its bound")
        if expected and (temporary.stat().st_size != expected["size"] or sha256(temporary) != expected["sha256"]):
            raise ValueError("source download differs from signed index")
        temporary.replace(destination)
    finally:
        temporary.unlink(missing_ok=True)


def signed_index(base, suite, directory, keyring):
    safe_relative(suite)
    release = directory / suite / "InRelease"
    fetch(base + "/dists/" + suite + "/InRelease", release)
    verification = subprocess.run(["gpgv", "--keyring", str(keyring.resolve()),
                                   "--status-fd", "1", str(release)],
                                  capture_output=True, text=True)
    (release.parent / "gpgv-status.txt").write_text(verification.stdout + verification.stderr)
    if verification.returncode or "[GNUPG:] VALIDSIG " not in verification.stdout:
        raise ValueError("Debian InRelease signature verification failed: " + suite)
    record = next(paragraphs(cleartext(release.read_bytes())))
    if record.get("Codename") != suite:
        raise ValueError("signed release codename differs from requested suite")
    index_name = "main/source/Sources.xz"
    expected = checksums(record["SHA256"])[index_name]
    index = release.parent / "Sources.xz"
    fetch(base + "/dists/" + suite + "/" + index_name, index, expected)
    with lzma.open(index, "rb") as stream:
        data = stream.read(256 * 1024 * 1024 + 1)
    if len(data) > 256 * 1024 * 1024:
        raise ValueError("source index exceeds decompression bound")
    rows = {}
    for row in paragraphs(data.decode()):
        directory_name = safe_relative(row["Directory"]).as_posix()
        if not directory_name.startswith("pool/"):
            raise ValueError("source directory is outside the Debian pool")
        files = checksums(row["Checksums-Sha256"])
        key = row["Package"], row["Version"]
        if key in rows:
            raise ValueError("duplicate source identity in signed index")
        rows[key] = dict(package=key[0], version=key[1], suite=suite, snapshot=base,
                         directory=directory_name, files=files)
    return rows, dict(suite=suite, snapshot=base, signed_date=record.get("Date"),
                      signed_valid_until=record.get("Valid-Until"),
                      historical_snapshot=True, inrelease_sha256=sha256(release),
                      source_index=expected)


def validate_dsc(row, root):
    names = [name for name in row["files"] if name.endswith(".dsc")]
    if len(names) != 1:
        raise ValueError("source package must contain exactly one .dsc")
    dsc = next(paragraphs(cleartext((root / row["directory"] / names[0]).read_bytes())))
    if dsc.get("Source") != row["package"] or dsc.get("Version") != row["version"]:
        raise ValueError(".dsc identity differs from selected source version")
    declared = checksums(dsc["Checksums-Sha256"])
    indexed = {name: expected for name, expected in row["files"].items() if not name.endswith(".dsc")}
    if declared != indexed:
        raise ValueError(".dsc file closure differs from signed Sources index")


def prepare(args):
    args.output.mkdir(parents=True, exist_ok=True)
    if shutil.disk_usage(args.output).free < args.minimum_free_bytes:
        raise ValueError("insufficient free space for bounded source preparation")
    wanted = json.loads(args.manifest.read_text())["source_packages"]
    suites = (("debian", "trixie"), ("debian", "trixie-updates"),
              ("debian-security", "trixie-security"), ("debian", "trixie-backports"))
    available, evidence, errors = {}, [], []
    for archive, suite in suites:
        base = "https://snapshot.debian.org/archive/" + archive + "/" + args.snapshot
        try:
            rows, record = signed_index(base, suite, args.output / "indices", args.keyring)
            available.update(rows)
            evidence.append(record)
        except (OSError, ValueError, subprocess.CalledProcessError) as error:
            errors.append(dict(suite=suite, error=str(error)))
    states, selected = [], []
    for source in wanted:
        key = source["source_package"], source["source_version"]
        row = available.get(key)
        state = dict(source_package=key[0], source_version=key[1], binaries=source.get("binaries", []))
        if not row:
            state["status"] = "exact-version-not-in-verified-indices"
        else:
            state.update(status="budget-deferred", signed_record=row)
            selected.append(state)
        states.append(state)
    # Complete smaller source packages first; never take only part of a package
    # to make a budget accounting claim. All remaining versions remain recorded.
    selected.sort(key=lambda state: sum(x["size"] for x in state["signed_record"]["files"].values()))
    files, planned = {}, 0
    for state in selected:
        row = state["signed_record"]
        additions = {}
        for name, record in row["files"].items():
            path = row["directory"] + "/" + name
            if path in files and files[path]["expected"] != record:
                raise ValueError("conflicting signed file identities across source versions")
            if path not in files:
                additions[path] = dict(path=path, expected=record, url=row["snapshot"] + "/" + path)
        extra = sum(item["expected"]["size"] for item in additions.values())
        if planned + extra > args.max_bytes:
            continue
        if shutil.disk_usage(args.output).free - planned - extra < args.minimum_free_bytes:
            continue
        files.update(additions)
        planned += extra
        state["status"] = "planned"
    deadline = time.monotonic() + args.max_seconds
    results = {}
    def download(item):
        if args.plan_only or time.monotonic() >= deadline:
            return item["path"], "time-or-plan-deferred"
        try:
            fetch(item["url"], args.output / item["path"], item["expected"])
            return item["path"], "prepared"
        except (OSError, ValueError, subprocess.CalledProcessError) as error:
            return item["path"], "unavailable: " + str(error)
    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        for path, status in pool.map(download, files.values()):
            results[path] = status
    for state in selected:
        if state["status"] != "planned":
            continue
        row = state["signed_record"]
        state["file_status"] = {name: results[row["directory"] + "/" + name] for name in row["files"]}
        if all(status == "prepared" for status in state["file_status"].values()):
            validate_dsc(row, args.output)
            state["status"] = "local-source-candidate-prepared"
        else:
            state["status"] = "incomplete-fetch"
    data = dict(schema_version=1, snapshot=args.snapshot, corresponding_source_delivery_complete=False,
        trust_basis="keyring read from the selected guest's debian-archive-keyring package; signed InRelease -> Sources SHA256 -> complete .dsc and source-file closure",
        dsc_signature_scope="authenticated by the signed Sources index; uploader signature is preserved, not separately qualified",
        index_evidence=evidence, index_errors=errors, planned_source_bytes=planned,
        prepared_file_bytes=sum(files[path]["expected"]["size"] for path, status in results.items() if status == "prepared"),
        source_packages=states, limitations=["local preparation only; no publication or source offer",
            "local custom modifications/build/install/relinking inputs require separate review",
            "missing exact source versions are never replaced with current versions"])
    (args.output / "SOURCE_PREPARATION.json").write_text(json.dumps(data, indent=2) + "\n")
    print(json.dumps({k: data[k] for k in ("planned_source_bytes", "prepared_file_bytes", "index_errors")}))
    print(json.dumps({"statuses": {status: sum(x["status"] == status for x in states) for status in sorted({x["status"] for x in states})}}))
    return data


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--keyring", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--snapshot", default="20260919T000000Z")
    parser.add_argument("--max-bytes", type=int, default=3 * 1024 ** 3)
    parser.add_argument("--minimum-free-bytes", type=int, default=100 * 1024 ** 3)
    parser.add_argument("--max-seconds", type=int, default=420)
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--plan-only", action="store_true")
    args = parser.parse_args()
    if not re.fullmatch(r"[0-9]{8}T[0-9]{6}Z", args.snapshot) or args.max_bytes <= 0 or not 1 <= args.jobs <= 8:
        parser.error("invalid snapshot, byte budget or concurrency")
    prepare(args)


if __name__ == "__main__":
    main()
