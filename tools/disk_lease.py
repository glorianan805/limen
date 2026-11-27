"""Cross-process writer ownership and quarantine for Limen disk images.

This module is the Python source of truth for the lease protocol shared with
``limen-disk-lease`` in Rust. Launchers should import the protocol names and
child-inheritance helpers from here rather than reproducing them.
"""

from __future__ import annotations

import fcntl
import hashlib
import os
from pathlib import Path
import stat
import tempfile
from collections.abc import Mapping
from typing import BinaryIO

LEASE_FD_ENV = "LIMEN_DISK_LEASE_FD"
LOCK_DIRECTORY_NAME = "limen-disk-locks"
DIRTY_MARKER_SUFFIX = ".limen-unclean"


class DiskLeaseError(RuntimeError):
    """A mutable disk cannot be safely owned or reused."""


def absolute_disk_path(path: Path) -> Path:
    """Return the canonical identity path used by the Rust lease protocol.

    Existing disks resolve every symlink and are rejected when they have hard
    link aliases. Missing disks resolve their nearest existing ancestor first,
    then append only ordinary missing path components. This keeps a future disk
    under a symlinked parent on the same lock identity as its real path.
    """

    path = Path(path)
    absolute = path if path.is_absolute() else Path.cwd() / path
    try:
        canonical = _canonical_existing_path(absolute)
    except FileNotFoundError:
        canonical = _canonicalize_missing_path(absolute)
    except (OSError, RuntimeError) as error:
        raise DiskLeaseError(f"could not resolve disk path {absolute}: {error}") from error
    else:
        try:
            metadata = canonical.stat()
        except OSError as error:
            raise DiskLeaseError(
                f"could not inspect disk path identity {canonical}: {error}"
            ) from error
        if stat.S_ISREG(metadata.st_mode) and metadata.st_nlink > 1:
            raise DiskLeaseError(
                f"refusing disk path with multiple hard-link aliases: {canonical}"
            )
    return canonical


def _canonical_existing_path(path: Path) -> Path:
    """Resolve an existing path with the filesystem's stored spelling.

    ``pathlib.Path.resolve()`` preserves caller-provided component casing on
    case-insensitive APFS, while Rust's ``std::fs::canonicalize()`` returns the
    spelling stored by the filesystem. That difference changes the SHA-256 lock
    identity. On macOS, ``F_GETPATH`` gives Python the same kernel-canonical
    path Rust sees. Other platforms retain ``Path.resolve()`` semantics.
    """

    resolved = path.resolve(strict=True)
    getpath = getattr(fcntl, "F_GETPATH", None)
    if getpath is None:
        return resolved
    flags = os.O_RDONLY | getattr(os, "O_CLOEXEC", 0)
    fd = os.open(resolved, flags)
    try:
        raw = fcntl.fcntl(fd, getpath, b"\0" * 1024)
    finally:
        os.close(fd)
    encoded = raw.split(b"\0", 1)[0]
    if not encoded:
        raise OSError(f"F_GETPATH returned an empty path for {resolved}")
    return Path(os.fsdecode(encoded))


def _canonicalize_missing_path(path: Path) -> Path:
    ancestor = path
    missing: list[str] = []
    while True:
        try:
            canonical = _canonical_existing_path(ancestor)
        except FileNotFoundError:
            component = ancestor.name
            if component in ("", ".", ".."):
                raise DiskLeaseError(f"could not resolve missing disk path {path}")
            missing.append(component)
            parent = ancestor.parent
            if parent == ancestor:
                raise DiskLeaseError(f"could not resolve missing disk path {path}")
            ancestor = parent
        except (OSError, RuntimeError) as error:
            raise DiskLeaseError(
                f"could not resolve disk path ancestor {ancestor}: {error}"
            ) from error
        else:
            for component in reversed(missing):
                canonical /= component
            return canonical


def lock_path(path: Path) -> Path:
    disk = absolute_disk_path(path)
    digest = hashlib.sha256(os.fsencode(os.fspath(disk))).hexdigest()
    return Path(tempfile.gettempdir()) / LOCK_DIRECTORY_NAME / f"{digest}.lock"


def dirty_marker_path(path: Path) -> Path:
    disk = absolute_disk_path(path)
    return disk.with_name(disk.name + DIRTY_MARKER_SUFFIX)


def quarantine_marker_exists(path: Path) -> bool:
    """Inspect persistent quarantine state without changing it."""

    marker = dirty_marker_path(path)
    try:
        marker.stat()
    except FileNotFoundError:
        return False
    except OSError as error:
        raise DiskLeaseError(
            f"could not inspect disk quarantine marker {marker}: {error}"
        ) from error
    return True


def inherited_lease_fds(
    environment: Mapping[str, str] | None = None,
) -> tuple[int, ...]:
    """Return the lease descriptor advertised by an inherited environment."""

    env = os.environ if environment is None else environment
    value = env.get(LEASE_FD_ENV)
    if value is None:
        return ()
    try:
        fd = int(value)
    except ValueError as error:
        raise DiskLeaseError(f"{LEASE_FD_ENV} must be an integer descriptor") from error
    if fd < 0:
        raise DiskLeaseError(f"{LEASE_FD_ENV} must be a non-negative descriptor")
    return (fd,)


class DiskLease:
    """One non-blocking exclusive writer lease for a logical disk path."""

    def __init__(self, path: Path):
        self.disk = absolute_disk_path(path)
        self.lock = lock_path(self.disk)
        self.lock.parent.mkdir(parents=True, exist_ok=True)
        self._file: BinaryIO | None = self.lock.open("a+b")
        try:
            fcntl.flock(self._file.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            self._file.close()
            self._file = None
            raise DiskLeaseError(
                f"disk is already owned by another Limen process: {self.disk}"
            ) from error
        except OSError as error:
            self._file.close()
            self._file = None
            raise DiskLeaseError(
                f"could not acquire disk lease {self.lock}: {error}"
            ) from error

    @property
    def fd(self) -> int:
        if self._file is None:
            raise DiskLeaseError("disk lease is already closed")
        return self._file.fileno()

    def ensure_reusable(self) -> None:
        if quarantine_marker_exists(self.disk):
            raise DiskLeaseError(
                "disk is quarantined after an active or unclean session: "
                f"{self.disk}; run `scripts/recover-disk inspect {self.disk}`"
            )

    def is_quarantined(self) -> bool:
        return quarantine_marker_exists(self.disk)

    def assert_owns(self, path: Path) -> None:
        requested = absolute_disk_path(path)
        if requested != self.disk:
            raise DiskLeaseError(
                f"disk lease for {self.disk} cannot authorize mutation of {requested}"
            )

    def mark_unclean(self, reason: str) -> None:
        marker = dirty_marker_path(self.disk)
        marker.parent.mkdir(parents=True, exist_ok=True)
        safe_reason = reason.replace("\n", " ").replace("\r", " ")
        with marker.open("w") as out:
            out.write("limen-session-state=unclean\n")
            out.write(f"disk={self.disk}\n")
            out.write(f"reason={safe_reason}\n")
            out.flush()
            os.fsync(out.fileno())

    def mark_clean(self) -> None:
        marker = dirty_marker_path(self.disk)
        try:
            marker.unlink()
        except FileNotFoundError:
            pass
        except OSError as error:
            raise DiskLeaseError(
                f"could not clear disk quarantine marker {marker}: {error}"
            ) from error

    def begin_session(self, reason: str) -> None:
        """Refuse quarantined reuse, then persist the active-session marker."""

        self.ensure_reusable()
        self.mark_unclean(reason)

    def child_environment(self, base: dict[str, str] | None = None) -> dict[str, str]:
        env = dict(os.environ if base is None else base)
        env[LEASE_FD_ENV] = str(self.fd)
        return env

    def child_fds(self) -> tuple[int, ...]:
        return (self.fd,)

    def close(self) -> None:
        if self._file is not None:
            self._file.close()
            self._file = None

    def __enter__(self) -> "DiskLease":
        return self

    def __exit__(self, _type, _value, _traceback) -> None:
        self.close()
