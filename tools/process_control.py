"""Small shared process-control primitives for Limen launcher children."""

from __future__ import annotations

import os
import signal
import subprocess
import sys
from typing import Any

from disk_lease import DiskLease, inherited_lease_fds


DEFAULT_SHUTDOWN_GRACE_SECONDS = 15.0


def normalize_exit_status(status: int) -> int:
    return 128 - status if status < 0 else status


def signal_process_group(process: subprocess.Popen[Any], sig: int) -> None:
    try:
        os.killpg(process.pid, sig)
    except ProcessLookupError:
        pass


def kill_owned_process_group(process: subprocess.Popen[Any]) -> None:
    """Kill every process in a child-owned process group, then reap the leader."""

    signal_process_group(process, signal.SIGKILL)
    process.wait()


def force_stop_process_group(process: subprocess.Popen[Any]) -> None:
    if process.poll() is None:
        kill_owned_process_group(process)
    else:
        process.wait()


def request_shutdown_then_kill(
    process: subprocess.Popen[Any],
    *,
    grace_seconds: float = DEFAULT_SHUTDOWN_GRACE_SECONDS,
) -> bool:
    """SIGTERM the child itself, then SIGKILL its owned group if it hangs.

    Returns True only when escalation to SIGKILL was required.
    """

    if process.poll() is not None:
        return False
    process.send_signal(signal.SIGTERM)
    try:
        process.wait(timeout=grace_seconds)
        return False
    except subprocess.TimeoutExpired:
        force_stop_process_group(process)
        return True


def spawn_with_disk_lease(
    command: list[str],
    lease: DiskLease,
    *,
    env: dict[str, str] | None = None,
    start_new_session: bool = True,
    **kwargs: Any,
) -> subprocess.Popen[Any]:
    """Spawn a child that inherits the exact disk lease held by its parent."""

    if "pass_fds" in kwargs or "env" in kwargs or "start_new_session" in kwargs:
        raise TypeError("lease spawn owns env, pass_fds, and start_new_session")
    return subprocess.Popen(
        command,
        env=lease.child_environment(env),
        pass_fds=lease.child_fds(),
        start_new_session=start_new_session,
        **kwargs,
    )


def spawn_with_inherited_lease(
    command: list[str],
    *,
    env: dict[str, str] | None = None,
    start_new_session: bool = True,
    **kwargs: Any,
) -> subprocess.Popen[Any]:
    """Spawn while forwarding a lease descriptor advertised by the environment."""

    if "pass_fds" in kwargs or "env" in kwargs or "start_new_session" in kwargs:
        raise TypeError("inherited-lease spawn owns env, pass_fds, and start_new_session")
    child_env = dict(os.environ if env is None else env)
    return subprocess.Popen(
        command,
        env=child_env,
        pass_fds=inherited_lease_fds(child_env),
        start_new_session=start_new_session,
        **kwargs,
    )


def wait_for_interactive_shutdown(process: subprocess.Popen[Any]) -> int:
    """Wait normally; first Ctrl-C requests shutdown, second force-stops."""

    try:
        status = process.wait()
    except KeyboardInterrupt:
        print(
            "\nRequesting clean guest shutdown. Press Ctrl-C again only to force-stop.",
            file=sys.stderr,
        )
        process.send_signal(signal.SIGTERM)
        try:
            status = process.wait()
        except KeyboardInterrupt:
            print("\nForce-stopping Limen process group...", file=sys.stderr)
            force_stop_process_group(process)
            status = process.returncode
    assert status is not None
    return normalize_exit_status(status)
