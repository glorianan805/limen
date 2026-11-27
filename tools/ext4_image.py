"""Fail-closed safety operations for mutable ext4 disk images."""

from __future__ import annotations

import os
import json
from pathlib import Path
import shutil
import subprocess
import sys
import time

from disk_lease import DiskLease, absolute_disk_path
from ext4_tools import DEFAULT_E2FSCK, Ext4ToolsError, e2fsck_path


class Ext4ImageError(RuntimeError):
    """An ext4 image could not be proved safe for the requested operation."""


VERDICT_CONTRACT = json.loads(Path(__file__).with_name("ext4_verdict.json").read_text())


def diagnostic_reasons(text: str) -> list[str]:
    """C-locale complete forced check; declined optimizations also fail verification.

    A refusal means 'not verified clean', not necessarily filesystem corruption.
    Rust embeds this same contract, including offsets and diagnostic markers.
    """
    reasons = []
    lower = text.lower()
    for marker in VERDICT_CONTRACT["reject"]:
        if marker in lower:
            reasons.append(f"diagnostic: {marker}")
    position = 0
    for heading in VERDICT_CONTRACT["passes"]:
        found = text.find(heading, position)
        if found < 0:
            reasons.append(f"incomplete check: {heading}")
            break
        position = found + len(heading)
    if not any(" files (" in line and "), " in line and line.endswith(" blocks")
               for line in text[position:].splitlines()):
        reasons.append("missing final filesystem summary")
    return reasons


def disk_verdict(image: Path, status: int | None, text: str) -> dict[str, object]:
    """Combine raw fsck status/output with the same stopped image's superblock.

    Callers must hold the disk lease throughout the check and read. No writes,
    journal replay, mounts or extra executables are needed to inspect these fields.
    """
    reasons = diagnostic_reasons(text.replace(str(image), "[image]"))
    if status != 0:
        reasons.append(f"e2fsck exit status: {status}")
    fields = {}
    try:
        with image.open("rb") as stream:
            stream.seek(VERDICT_CONTRACT["superblock_offset"])
            block = stream.read(VERDICT_CONTRACT["superblock_size"])
        if len(block) != VERDICT_CONTRACT["superblock_size"]:
            raise ValueError("short ext4 superblock")
        for field in VERDICT_CONTRACT["fields"]:
            offset = field["offset"]
            value = int.from_bytes(block[offset:offset + field["width"]], "little")
            fields[field["name"]] = value
            if (value & field["required"] != field["required"]
                    or value & field["forbidden"] or value & ~field["allowed"]
                    or field["name"] == "magic" and value != field["required"]):
                reasons.append(f"superblock {field['name']}: 0x{value:x}")
    except (OSError, ValueError) as error:
        reasons.append(f"superblock unreadable: {error}")
    return {"contract_version": VERDICT_CONTRACT["version"], "image": str(image.resolve()),
            "raw_exit_status": status, "clean": not reasons,
            "reasons": reasons, "superblock": fields}


def verified_clean(check: subprocess.CompletedProcess[str]) -> bool:
    # Unannotated results (including legacy/mock results) fail closed.
    return getattr(check, "verdict", {}).get("clean", False) is True


def _resolve_e2fsck(e2fsck: Path | None) -> Path:
    if e2fsck is not None:
        return Path(e2fsck)
    try:
        return e2fsck_path()
    except Ext4ToolsError as error:
        raise Ext4ImageError(str(error)) from error


def read_only_check(
    image: Path,
    *,
    e2fsck: Path | None = None,
    timeout: float | None = 30,
) -> subprocess.CompletedProcess[str]:
    checker = _resolve_e2fsck(e2fsck)
    before = image.stat()
    check = subprocess.run(
        [str(checker), "-fn", "-E", "no_optimize_extents", str(image)],
        capture_output=True,
        text=True,
        check=False,
        timeout=timeout,
        env={**os.environ, "LC_ALL": "C", "LANG": "C"},
    )
    check.verdict = disk_verdict(image, check.returncode, (check.stdout or "") + (check.stderr or ""))
    after = image.stat()
    if (before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns) != (
            after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns):
        check.verdict["clean"] = False
        check.verdict["reasons"].append("image changed during read-only check")
    return check


def write_check_log(check: subprocess.CompletedProcess[str], log: Path) -> None:
    log.parent.mkdir(parents=True, exist_ok=True)
    log.write_text((check.stdout or "") + (check.stderr or ""))
    log.with_suffix(log.suffix + ".exit").write_text(f"{check.returncode}\n")
    log.with_suffix(log.suffix + ".verdict.json").write_text(
        json.dumps(getattr(check, "verdict", {"clean": False, "raw_exit_status": check.returncode,
                                            "reasons": ["missing disk verdict"]}), indent=2) + "\n")


def require_verified_clean(
    image: Path,
    log: Path,
    *,
    description: str = "disk",
    e2fsck: Path | None = None,
    timeout: float | None = 30,
) -> None:
    check = read_only_check(image, e2fsck=e2fsck, timeout=timeout)
    write_check_log(check, log)
    if not verified_clean(check):
        raise Ext4ImageError(
            f"Refusing to modify or boot an unverified {description}; "
            f"read-only filesystem check reported issues. See {log}"
        )


def preserve_recovery_copy(
    image: Path,
    recovery_dir: Path,
    label: str,
    *,
    lease: DiskLease,
) -> Path:
    lease.assert_owns(image)
    recovery_dir.mkdir(parents=True, exist_ok=True)
    stamp = time.strftime("%Y%m%d-%H%M%S")
    backup = recovery_dir / f"{label}-{stamp}-{os.getpid()}.ext4"
    subprocess.run(["cp", "-c", str(image), str(backup)], check=True)
    return backup


def repair_preserved_image(
    image: Path,
    recovery_copy: Path,
    *,
    lease: DiskLease,
    e2fsck: Path | None = None,
    timeout: float | None = 30,
) -> subprocess.CompletedProcess[str]:
    """Run write-capable fsck only after proving a recovery copy exists."""

    lease.assert_owns(image)
    if not recovery_copy.is_file():
        raise Ext4ImageError(
            f"refusing write-capable filesystem repair without preserved copy: {recovery_copy}"
        )
    checker = _resolve_e2fsck(e2fsck)
    return subprocess.run(
        [str(checker), "-fy", str(image)],
        capture_output=True,
        text=True,
        check=False,
        timeout=timeout,
    )


def repair_status_allows_verification(status: int) -> bool:
    """Whether e2fsck reports no uncorrected/operational failure bits."""

    return status in (0, 1, 2)


def repair_after_known_offline_mutation(
    image: Path,
    recovery_dir: Path,
    label: str,
    *,
    lease: DiskLease,
    e2fsck: Path | None = None,
    timeout: float | None = 30,
) -> Path | None:
    """Repair only damage caused by a launcher-controlled offline mutation.

    A recovery copy is always preserved before the first write-capable fsck.
    This function is intentionally not suitable for an uncertain VM exit.
    """

    lease.assert_owns(image)
    check = read_only_check(image, e2fsck=e2fsck, timeout=timeout)
    write_check_log(check, recovery_dir / f"{label}-pre-repair-fsck.log")
    if verified_clean(check):
        return None
    backup = preserve_recovery_copy(image, recovery_dir, label, lease=lease)
    print(
        "Filesystem needs repair after Limen's known offline mutation; "
        f"preserved pre-repair clone: {backup}",
        file=sys.stderr,
        flush=True,
    )
    repaired = repair_preserved_image(
        image,
        backup,
        lease=lease,
        e2fsck=e2fsck,
        timeout=timeout,
    )
    if not repair_status_allows_verification(repaired.returncode):
        raise Ext4ImageError(
            f"write-capable filesystem repair failed with status {repaired.returncode}; "
            f"preserved copy: {backup}"
        )
    post_log = recovery_dir / f"{label}-post-repair-fsck.log"
    require_verified_clean(
        image,
        post_log,
        description="disk after controlled offline repair",
        e2fsck=e2fsck,
        timeout=timeout,
    )
    return backup


def discard_fresh_state(lease: DiskLease, state_dir: Path) -> None:
    """Discard a state directory only while its disk lease is held."""

    root = absolute_disk_path(state_dir)
    if lease.disk.parent != root:
        raise Ext4ImageError(
            f"fresh-state root {root} does not contain leased disk {lease.disk}"
        )
    if root.exists():
        shutil.rmtree(root)


def finish_vm_session(
    lease: DiskLease,
    image: Path,
    vm_status: int,
    log: Path,
    *,
    e2fsck: Path | None = None,
    timeout: float | None = 30,
) -> int:
    """Verify a stopped VM disk and clear quarantine only after a clean exit."""

    lease.assert_owns(image)
    check = read_only_check(image, e2fsck=e2fsck, timeout=timeout)
    write_check_log(check, log)
    if vm_status == 0 and verified_clean(check):
        lease.mark_clean()
        return 0
    if not verified_clean(check):
        print(
            f"Filesystem check reported issues; disk remains quarantined. See {log}. "
            f"Run `scripts/recover-disk inspect {lease.disk}`.",
            file=sys.stderr,
        )
    elif vm_status != 0:
        print(
            "VM did not complete cleanly; disk remains quarantined for explicit recovery. "
            f"Run `scripts/recover-disk inspect {lease.disk}`.",
            file=sys.stderr,
        )
    return vm_status or check.returncode or 1


if __name__ == "__main__":
    import argparse
    parser = argparse.ArgumentParser(description="Read-only ext4 disk verdict (hold a lease while checking).")
    parser.add_argument("image", type=Path)
    parser.add_argument("--log", type=Path, required=True)
    parser.add_argument("--e2fsck", type=Path)
    arguments = parser.parse_args()
    with DiskLease(arguments.image):
        result = read_only_check(arguments.image, e2fsck=arguments.e2fsck, timeout=None)
        write_check_log(result, arguments.log)
    if not verified_clean(result):
        print(json.dumps(result.verdict), file=sys.stderr)
    sys.exit(0 if verified_clean(result) else result.returncode or 1)
