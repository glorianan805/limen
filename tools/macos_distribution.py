#!/usr/bin/env python3
"""Audit Developer ID code and notarize/staple one local app or DMG.

No publication, account credentials or user's application state are involved.
Apple's exact converter remains signed by Apple, as required by converter distribution policy.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import plistlib
import re
import shlex
import subprocess
import sys
import tempfile

try:
    from tools import msc_bundle
except ImportError:
    import msc_bundle


def run(args):
    return subprocess.run([str(a) for a in args], text=True, capture_output=True, check=True)


def signature(path):
    result = run(["codesign", "--display", "--verbose=4", path])
    return result.stdout + result.stderr


def audit(app):
    """Check every regular Mach-O, including code outside standard code folders."""
    app = Path(app).resolve(strict=True)
    run(["codesign", "--verify", "--deep", "--strict", app])
    outer = signature(app)
    team = re.search(r"^TeamIdentifier=(\w+)$", outer, re.M)
    if "Authority=Developer ID Application:" not in outer or not team:
        raise ValueError("distribution requires a Developer ID Application signature")
    converter = app / msc_bundle.APP_LIBRARY
    if converter.exists():
        msc_bundle.verify(app, "app")
    checked = []
    for path in sorted((app / "Contents").rglob("*")):
        if path.is_symlink() or not path.is_file() or path == converter:
            continue
        with path.open("rb") as stream:
            magic = stream.read(4)
        if magic not in (b"\xcf\xfa\xed\xfe", b"\xfe\xed\xfa\xcf", b"\xca\xfe\xba\xbe",
                         b"\xbe\xba\xfe\xca", b"\xca\xfe\xba\xbf", b"\xbf\xba\xfe\xca"):
            continue
        relative = path.relative_to(app).as_posix()
        if run(["/usr/bin/lipo", "-archs", path]).stdout.strip() != "arm64":
            raise ValueError("non-ARM64 code: " + relative)
        run(["codesign", "--verify", "--strict", path])
        record = signature(path)
        if ("TeamIdentifier=" + team[1]) not in record or "(runtime)" not in record:
            raise ValueError("code needs this app's identity and hardened runtime: " + relative)
        if not re.search(r"^Timestamp=.+$", record, re.M):
            raise ValueError("code needs a secure timestamp: " + relative)
        raw = run(["codesign", "--display", "--entitlements", ":-", path]).stdout
        entitlements = plistlib.loads(raw.encode()) if raw.strip() else {}
        expected = ({"com.apple.security.hypervisor": True}
                    if relative in ("Contents/MacOS/limen-vmm", "Contents/MacOS/limen-vmm-cgl")
                    else {})
        if entitlements != expected:
            raise ValueError("unexpected entitlements on " + relative + ": " + repr(entitlements))
        checked.append(relative)
    if not checked:
        raise ValueError("app contains no native code")
    return {"team_id": team[1], "hardened_arm64_files": checked,
            "apple_converter_preserved": converter.exists()}


def notarize(artifact, profile, evidence, *, key=None, key_id=None, issuer=None):
    artifact = artifact.resolve(strict=True)
    if artifact.suffix not in (".app", ".dmg"):
        raise ValueError("choose a signed .app or .dmg")
    if key is not None:
        if not key_id or not issuer or not key.is_file():
            raise ValueError("API notarization requires --key, --key-id and --issuer")
        credentials = ["--key", str(key), "--key-id", key_id, "--issuer", issuer]
    else:
        if key_id or issuer or not profile.strip():
            raise ValueError("set a Keychain profile or all three API key options")
        credentials = ["--keychain-profile", profile]
    if artifact.suffix == ".app":
        audit(artifact)
    else:
        run(["codesign", "--verify", "--strict", artifact])
        if "Authority=Developer ID Application:" not in signature(artifact):
            raise ValueError("DMG needs a Developer ID Application signature")
    try:
        run(["xcrun", "notarytool", "history", *credentials])
    except subprocess.CalledProcessError as error:
        if key is not None:
            raise ValueError("App Store Connect API credentials were rejected") from error
        team = re.search(r"^TeamIdentifier=(\w+)$", signature(artifact), re.M)
        raise ValueError(
            "Notarization profile unavailable. Run this once in your terminal; enter the "
            "app-specific password only at its prompt:\n"
            f"xcrun notarytool store-credentials {shlex.quote(profile)} --apple-id 'YOUR_APPLE_ID' "
            f"--team-id {team[1] if team else 'YOUR_TEAM_ID'}\n" + error.stderr.strip()) from error
    evidence.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(prefix="limen-notarize-") as temporary:
        upload = artifact
        if artifact.suffix == ".app":
            upload = Path(temporary) / "Limen.zip"
            run(["ditto", "-c", "-k", "--keepParent", artifact, upload])
        # Persist Apple's response even if validation fails. Never staple a rejection.
        response = subprocess.run(["xcrun", "notarytool", "submit", str(upload),
                                   *credentials, "--wait", "--output-format", "json"],
                                  text=True, capture_output=True)
        (evidence / "submission.json").write_text(response.stdout)
        (evidence / "submission-stderr.txt").write_text(response.stderr)
        record = json.loads(response.stdout)
        if record.get("id"):
            log = run(["xcrun", "notarytool", "log", record["id"], *credentials])
            (evidence / "notary-log.json").write_text(log.stdout)
        if response.returncode or record.get("status") != "Accepted":
            raise ValueError("Apple did not accept this artifact; see " + str(evidence))
    run(["xcrun", "stapler", "staple", artifact])
    validation = run(["xcrun", "stapler", "validate", artifact])
    (evidence / "stapler.txt").write_text(validation.stdout + validation.stderr)
    return {"artifact": str(artifact), "status": "Accepted", "stapled": True}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    check = commands.add_parser("audit")
    check.add_argument("app", type=Path)
    submit = commands.add_parser("notarize")
    submit.add_argument("artifact", type=Path)
    submit.add_argument("--profile", default=os.environ.get("LIMEN_NOTARY_PROFILE", "Limen"))
    submit.add_argument("--key", type=Path, help="App Store Connect private API key")
    submit.add_argument("--key-id")
    submit.add_argument("--issuer")
    submit.add_argument("--evidence", type=Path, required=True, help="new output directory")
    args = parser.parse_args()
    try:
        result = audit(args.app) if args.command == "audit" else notarize(
            args.artifact, args.profile, args.evidence,
            key=args.key, key_id=args.key_id, issuer=args.issuer)
        print(json.dumps(result, indent=2))
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        print(str(error), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
