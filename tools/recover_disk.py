#!/usr/bin/env python3
"""Inspect, preserve, or explicitly recover an Limen ext4 VM disk."""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
from typing import Any

TOOLS = Path(__file__).resolve().parent
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

from disk_lease import DiskLease, DiskLeaseError, dirty_marker_path  # noqa: E402
from ext4_image import (  # noqa: E402
    Ext4ImageError,
    preserve_recovery_copy,
    read_only_check,
    repair_preserved_image,
    repair_status_allows_verification,
    write_check_log,
    verified_clean,
)


class RecoveryError(RuntimeError):
    """An explicit recovery operation could not complete safely."""


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="operation", required=True)

    inspect_parser = subparsers.add_parser(
        "inspect", help="inspect lease, quarantine, and filesystem state without mutation"
    )
    inspect_parser.add_argument("disk", type=Path)

    for name, help_text in (
        ("preserve", "create a COW recovery copy without modifying the source disk"),
        ("repair", "explicitly preserve, repair if needed, verify, and clear quarantine"),
    ):
        command = subparsers.add_parser(name, help=help_text)
        command.add_argument("disk", type=Path)
        command.add_argument(
            "--recovery-dir",
            type=Path,
            help="host directory for preserved copies, fsck logs, and recovery records",
        )
    return parser


def _require_existing_disk(lease: DiskLease) -> None:
    lease.assert_owns(lease.disk)
    try:
        metadata = lease.disk.stat()
    except FileNotFoundError as error:
        raise RecoveryError(f"disk does not exist: {lease.disk}") from error
    except OSError as error:
        raise RecoveryError(f"could not inspect disk {lease.disk}: {error}") from error
    if not stat.S_ISREG(metadata.st_mode):
        raise RecoveryError(f"disk is not a regular file: {lease.disk}")
    if metadata.st_size == 0:
        raise RecoveryError(f"disk is empty: {lease.disk}")


def _recovery_dir(lease: DiskLease, requested: Path | None) -> Path:
    if requested is None:
        return lease.disk.parent / "recovery"
    return requested.expanduser().resolve(strict=False)


def _attempt_identity(operation: str) -> tuple[str, str]:
    now = datetime.now(timezone.utc)
    timestamp = now.isoformat(timespec="microseconds").replace("+00:00", "Z")
    stamp = now.strftime("%Y%m%dT%H%M%S.%fZ")
    return timestamp, f"{operation}-{stamp}-{os.getpid()}"


def _base_record(
    operation: str,
    lease: DiskLease,
    recovery_dir: Path,
) -> tuple[dict[str, Any], Path, str]:
    timestamp, attempt = _attempt_identity(operation)
    record = {
        "schema_version": 1,
        "operation": operation,
        "timestamp": timestamp,
        "canonical_source_path": str(lease.disk),
        "quarantine_marker_path": str(dirty_marker_path(lease.disk)),
        "quarantine_marker_initially_present": lease.is_quarantined(),
        "recovery_copy_path": None,
        "pre_repair_fsck_status": None,
        "write_repair_ran": False,
        "write_repair_status": None,
        "post_repair_fsck_status": None,
        "pre_repair_fsck_error": None,
        "quarantine_cleared": False,
        "outcome": "started",
        "error": None,
    }
    return record, recovery_dir / f"{attempt}.json", attempt


def _write_record(path: Path, record: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(f".{path.name}.{os.getpid()}.tmp")
    with temporary.open("w") as stream:
        json.dump(record, stream, indent=2, sort_keys=True)
        stream.write("\n")
        stream.flush()
        os.fsync(stream.fileno())
    os.replace(temporary, path)


def _write_process_log(result: subprocess.CompletedProcess[str], path: Path) -> None:
    write_check_log(result, path)


def _inspection(lease: DiskLease) -> dict[str, Any]:
    try:
        lease.disk.stat()
    except FileNotFoundError:
        exists = False
    except OSError as error:
        raise RecoveryError(f"could not inspect disk {lease.disk}: {error}") from error
    else:
        exists = True
    result: dict[str, Any] = {
        "canonical_disk": str(lease.disk),
        "exists": exists,
        "quarantined": lease.is_quarantined(),
        "marker_path": str(dirty_marker_path(lease.disk)),
        "fsck_status": None,
        "repair_appears_necessary": None,
    }
    if not exists:
        return result
    _require_existing_disk(lease)
    lease.assert_owns(lease.disk)
    check = read_only_check(lease.disk)
    result["fsck_status"] = check.returncode
    result["disk_verdict"] = check.verdict
    result["repair_appears_necessary"] = not verified_clean(check)
    return result


def inspect_disk(disk: Path) -> dict[str, Any]:
    with DiskLease(disk) as lease:
        return _inspection(lease)


def preserve_disk(disk: Path, recovery_dir: Path | None = None) -> dict[str, Any]:
    with DiskLease(disk) as lease:
        _require_existing_disk(lease)
        artifacts = _recovery_dir(lease, recovery_dir)
        record, record_path, attempt = _base_record("preserve", lease, artifacts)
        try:
            lease.assert_owns(lease.disk)
            try:
                precheck = read_only_check(lease.disk)
            except (OSError, subprocess.SubprocessError) as error:
                record["pre_repair_fsck_error"] = str(error)
            else:
                record["pre_repair_fsck_status"] = precheck.returncode
                record["pre_repair_disk_verdict"] = precheck.verdict
                _write_process_log(precheck, artifacts / f"{attempt}-pre-fsck.log")
            _write_record(record_path, record)
            backup = preserve_recovery_copy(
                lease.disk,
                artifacts,
                attempt,
                lease=lease,
            )
            record["recovery_copy_path"] = str(backup)
            record["outcome"] = "preserved"
            _write_record(record_path, record)
            return {**record, "record_path": str(record_path)}
        except BaseException as error:
            record["outcome"] = "failed"
            record["error"] = str(error)
            try:
                _write_record(record_path, record)
            except OSError:
                pass
            raise


def repair_disk(disk: Path, recovery_dir: Path | None = None) -> dict[str, Any]:
    with DiskLease(disk) as lease:
        _require_existing_disk(lease)
        artifacts = _recovery_dir(lease, recovery_dir)
        record, record_path, attempt = _base_record("repair", lease, artifacts)
        marker_was_present = bool(record["quarantine_marker_initially_present"])
        try:
            lease.assert_owns(lease.disk)
            precheck = read_only_check(lease.disk)
            record["pre_repair_fsck_status"] = precheck.returncode
            record["pre_repair_disk_verdict"] = precheck.verdict
            _write_process_log(precheck, artifacts / f"{attempt}-pre-fsck.log")
            _write_record(record_path, record)

            if verified_clean(precheck) and not marker_was_present:
                record["outcome"] = "not-needed"
                record["post_repair_fsck_status"] = 0
                record["post_repair_disk_verdict"] = precheck.verdict
                _write_record(record_path, record)
                return {**record, "record_path": str(record_path)}

            backup = preserve_recovery_copy(
                lease.disk,
                artifacts,
                attempt,
                lease=lease,
            )
            record["recovery_copy_path"] = str(backup)
            record["outcome"] = "preserved"
            _write_record(record_path, record)

            if not verified_clean(precheck):
                if not 0 <= precheck.returncode <= 7:
                    raise RecoveryError(
                        "read-only filesystem inspection failed operationally with status "
                        f"{precheck.returncode}; refusing write-capable repair"
                    )
                if not lease.is_quarantined():
                    lease.mark_unclean("explicit disk recovery repair in progress")
                lease.assert_owns(lease.disk)
                repaired = repair_preserved_image(
                    lease.disk,
                    backup,
                    lease=lease,
                )
                record["write_repair_ran"] = True
                record["write_repair_status"] = repaired.returncode
                _write_process_log(repaired, artifacts / f"{attempt}-repair.log")
                _write_record(record_path, record)
                if not repair_status_allows_verification(repaired.returncode):
                    raise RecoveryError(
                        f"write-capable fsck failed with status {repaired.returncode}"
                    )

            lease.assert_owns(lease.disk)
            postcheck = read_only_check(lease.disk)
            record["post_repair_fsck_status"] = postcheck.returncode
            record["post_repair_disk_verdict"] = postcheck.verdict
            _write_process_log(postcheck, artifacts / f"{attempt}-post-fsck.log")
            _write_record(record_path, record)
            if not verified_clean(postcheck):
                raise RecoveryError(
                    f"post-recovery read-only fsck failed with status {postcheck.returncode}"
                )

            lease.assert_owns(lease.disk)
            if not lease.is_quarantined():
                lease.mark_unclean("recovery quarantine state changed unexpectedly")
                raise RecoveryError(
                    "quarantine marker disappeared before recovery completion; restored quarantine"
                )

            record["outcome"] = "verified-clean-pending-clear"
            _write_record(record_path, record)
            lease.mark_clean()
            record["quarantine_cleared"] = True
            record["outcome"] = "recovered"
            try:
                _write_record(record_path, record)
            except OSError as error:
                lease.mark_unclean("recovery record finalization failed; quarantine restored")
                record["quarantine_cleared"] = False
                record["outcome"] = "failed"
                raise RecoveryError(
                    f"could not finalize recovery record; quarantine restored: {error}"
                ) from error
            return {**record, "record_path": str(record_path)}
        except BaseException as error:
            if record["outcome"] != "not-needed":
                record["outcome"] = "failed"
            record["error"] = str(error)
            try:
                _write_record(record_path, record)
            except OSError:
                pass
            raise


def _print_inspection(result: dict[str, Any]) -> None:
    print(f"disk: {result['canonical_disk']}")
    print(f"exists: {'yes' if result['exists'] else 'no'}")
    print(f"quarantined: {'yes' if result['quarantined'] else 'no'}")
    print(f"marker: {result['marker_path']}")
    if result["fsck_status"] is None:
        print("read-only fsck: not run")
        print("repair appears necessary: unknown")
    else:
        print(f"read-only fsck status: {result['fsck_status']}")
        necessary = result["repair_appears_necessary"]
        print(
            "repair appears necessary: "
            + ("yes" if necessary else "no" if necessary is False else "unknown")
        )


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        if args.operation == "inspect":
            _print_inspection(inspect_disk(args.disk))
            return 0
        if args.operation == "preserve":
            result = preserve_disk(args.disk, args.recovery_dir)
            print(f"preserved recovery copy: {result['recovery_copy_path']}")
            print(f"recovery record: {result['record_path']}")
            return 0
        result = repair_disk(args.disk, args.recovery_dir)
        if result["outcome"] == "not-needed":
            print("disk is already clean and is not quarantined; recovery is not needed")
            print(f"recovery record: {result['record_path']}")
            return 0
        print(f"preserved recovery copy: {result['recovery_copy_path']}")
        print(f"write-capable repair ran: {'yes' if result['write_repair_ran'] else 'no'}")
        print("quarantine cleared: yes")
        print(f"recovery record: {result['record_path']}")
        return 0
    except (DiskLeaseError, Ext4ImageError, RecoveryError, OSError, subprocess.SubprocessError) as error:
        print(f"recovery refused or failed: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
