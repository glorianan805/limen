#!/usr/bin/env python3
"""Ephemeral GitHub macOS signing and private SDK setup; no publication."""
import argparse
import base64
import json
import os
from pathlib import Path
import secrets
import shlex
import shutil
import subprocess
import sys
import tarfile
try:
    from tools.github_build import ROOT, CACHE, run
    from tools.github_release import fetch, json_file
    from tools import msc_sdk
except ImportError:
    from github_build import ROOT, CACHE, run
    from github_release import fetch, json_file
    import msc_sdk


def location():
    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted" or sys.platform != "darwin":
        raise ValueError("credential setup requires an ephemeral hosted Mac")
    return Path(os.environ["RUNNER_TEMP"])


def private_file(path, encoded):
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(descriptor, "wb") as output:
        output.write(base64.b64decode(encoded, validate=True))


def setup_keychain():
    root = location()
    keychain = root / "limen-signing.keychain-db"
    original = run("security", "list-keychains", "-d", "user", capture_output=True, text=True).stdout
    entries = shlex.split(original)
    json_file(root / "limen-original-keychains.json", entries)
    password = secrets.token_urlsafe(32)
    private_file(root / "limen-developer-id.p12", os.environ["LIMEN_DEVELOPER_ID_P12"])
    private_file(root / "limen-notary.p8", os.environ["LIMEN_NOTARY_KEY_P8"])
    # Capture all output: security errors must never include command arguments.
    invoke = lambda *args: run("security", *args, capture_output=True)
    invoke("create-keychain", "-p", password, keychain)
    invoke("set-keychain-settings", "-lut", "21600", keychain)
    invoke("unlock-keychain", "-p", password, keychain)
    invoke("import", root / "limen-developer-id.p12", "-k", keychain,
           "-P", os.environ["LIMEN_DEVELOPER_ID_PASSWORD"], "-T", "/usr/bin/codesign")
    invoke("set-key-partition-list", "-S", "apple-tool:,apple:,codesign:", "-s", "-k", password, keychain)
    invoke("list-keychains", "-d", "user", "-s", keychain, *entries)
    (root / "limen-developer-id.p12").unlink()


def cleanup():
    root = location()
    original = root / "limen-original-keychains.json"
    if original.is_file():
        run("security", "list-keychains", "-d", "user", "-s",
            *json.loads(original.read_text()), capture_output=True)
    keychain = root / "limen-signing.keychain-db"
    if keychain.exists():
        run("security", "delete-keychain", keychain, capture_output=True)
    for name in ("limen-notary.p8", "limen-developer-id.p12", "limen-original-keychains.json"):
        (root / name).unlink(missing_ok=True)
    (root / "limen-private-sdk.tar.gz").unlink(missing_ok=True)
    shutil.rmtree(root / "limen-private-sdk", ignore_errors=True)


def sdk():
    root = location()
    archive = root / "limen-private-sdk.tar.gz"
    destination = root / "limen-private-sdk"
    fetch(os.environ["LIMEN_MSC_SDK_URL"], archive, os.environ["LIMEN_MSC_SDK_SHA256"])
    destination.mkdir()
    with tarfile.open(archive, "r:gz") as source:
        source.extractall(destination, filter="data")
    msc_sdk.verify(destination)
    archive.unlink()
    with open(os.environ["GITHUB_ENV"], "a") as output:
        output.write(f"LIMEN_KOSMICKRISP_MSC_SDK={destination}\n")
        output.write(f"LIMEN_KOSMICKRISP_SOURCE_DIR={CACHE}/results/msc-backend-github/source\n")
        output.write(f"LIMEN_KOSMICKRISP_OUTPUT_DIR={CACHE}/results/msc-backend-github/driver\n")


def toolchains():
    location()
    # A local, non-Git tap lets Homebrew verify the archived formula's bottle
    # digests. Never update the accepted driver compiler pin incidentally.
    run("brew", "tap-new", "--no-git", "limen/build")
    tap = Path(run("brew", "--repository", "limen/build", capture_output=True, text=True).stdout.strip())
    spec = json.loads((ROOT / "config/github-host-toolchains.json").read_text())
    for formula in spec["formulae"]:
        path = tap / "Formula" / (formula["name"] + ".rb")
        fetch(formula["url"], path, formula["sha256"])
        run("brew", "install", "--force-bottle", "limen/build/" + formula["name"])
    for name, expected in (("llvm", "23.1.1"), ("llvm@15", "15.0.7")):
        prefix = Path(run("brew", "--prefix", "limen/build/" + name, capture_output=True, text=True).stdout.strip())
        observed = run(prefix / "bin/llvm-config", "--version", capture_output=True, text=True).stdout.strip()
        if observed != expected:
            raise ValueError("host compiler version mismatch")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["keychain", "cleanup", "sdk", "toolchains"])
    args = parser.parse_args()
    try:
        {"keychain": setup_keychain, "cleanup": cleanup, "sdk": sdk, "toolchains": toolchains}[args.command]()
    except Exception:
        # URLs, private-key data and security command arguments are never logs.
        print("Ephemeral signing/SDK setup failed. Check the release environment configuration.", file=sys.stderr)
        sys.exit(1)
