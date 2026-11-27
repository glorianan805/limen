"""Shared host-side setup for launching the Limen VMM."""

from pathlib import Path
import subprocess


def ensure_adhoc_signed(vmm: Path, entitlements: Path) -> None:
    """Apply the development ad-hoc signature required by the VMM."""

    subprocess.run(
        [
            "codesign",
            "--force",
            "--sign",
            "-",
            "--entitlements",
            str(entitlements),
            str(vmm),
        ],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
