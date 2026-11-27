"""Release policy, cache integrity and notarization command regressions."""
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from tools import github_build as build, github_release as release, macos_distribution as distribution

ROOT = Path(__file__).resolve().parents[2]


class ReleasePolicyTests(unittest.TestCase):
    def test_runtime_reuse_preserves_symbols_and_rejects_tampering(self):
        with tempfile.TemporaryDirectory() as temporary:
            root=Path(temporary);remote=root/'remote';remote.mkdir()
            payload=b'full package fixture'
            part=remote/'LimenRuntime-test.part000';part.write_bytes(payload)
            requirement=dict(format_version=1,runtime_version='5',package_url='https://example.invalid/full',
                package_size=len(payload),package_sha256=hashlib.sha256(payload).hexdigest(),
                package_parts=[dict(url='https://example.invalid/'+part.name,size=len(payload),sha256=build.digest(part))])
            for name in release.runtime_auxiliary_names(): (remote/name).write_bytes(name.encode())
            record=dict(inputs={'sha256':'fixture'},requirement=requirement,auxiliary={
                name:dict(size=(remote/name).stat().st_size,sha256=build.digest(remote/name))
                for name in release.runtime_auxiliary_names()})
            (remote/'runtime-inputs.json').write_text(json.dumps(record))
            (remote/'runtime-inputs.json.sig').write_bytes(b'fixture signature')
            def download(repository,tag,name,output):
                import shutil
                shutil.copyfile(remote/name,output/name)
            def fetch(url,path,expected): path.write_bytes(payload)
            with patch.object(release,'download_asset',side_effect=download),patch.object(release,'verify'), \
                 patch.object(release,'runtime_inputs',return_value={'sha256':'fixture'}), \
                 patch.object(release,'fetch',side_effect=fetch),patch.object(release,'run'), \
                 patch.object(release.runtime_release_gate,'inspect_package'),patch.dict(os.environ,
                    GITHUB_REPOSITORY='fixture/repo',LIMEN_RUNTIME_MANIFEST_PUBLIC_KEY_PATH='fixture.pub',
                    LIMEN_RUNTIME_MANIFEST_KEY_ID='fixture'):
                release.reuse('v0.1.0',root/'valid')
                symbols=release.runtime_auxiliary_names()[-1]
                self.assertEqual((root/'valid'/symbols).read_bytes(),(remote/symbols).read_bytes())
                (remote/symbols).write_bytes(b'changed symbols')
                with self.assertRaisesRegex(ValueError,'auxiliary identity'):
                    release.reuse('v0.1.0',root/'tampered')

    def test_asset_verification_refuses_a_changed_part(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            runtime, assets = root / "runtime", root / "assets"
            runtime.mkdir(); assets.mkdir()
            part = assets / "LimenRuntime-test.part000"
            part.write_bytes(b"compressed fragment")
            requirement = {"package_parts": [{"url": "https://example.com/" + part.name,
                "size": part.stat().st_size, "sha256": build.digest(part)}]}
            (runtime / "runtime-inputs.json").write_text(json.dumps({"requirement": requirement}))
            (runtime / "runtime-requirement.json").write_text(json.dumps(requirement))
            (runtime / "runtime.tar.zst").write_bytes(b"complete compressed package")
            with patch.object(release, "verify"), patch.object(release.runtime_release_gate, "inspect_package"), \
                 patch.dict(os.environ, LIMEN_RUNTIME_MANIFEST_PUBLIC_KEY="public", LIMEN_RUNTIME_MANIFEST_KEY_ID="key-id"):
                release.verify_assets(assets, runtime)
                part.write_bytes(b"changed")
                with self.assertRaisesRegex(ValueError, "part identity"):
                    release.verify_assets(assets, runtime)

    def test_source_archive_rejects_inherited_parent_repository(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / "export"
            root.mkdir()
            with patch.object(build, "ROOT", root), patch.object(build, "run", return_value=SimpleNamespace(
                    stdout=str(root.parent) + "\n")) as commands:
                with self.assertRaisesRegex(ValueError, "parent Git repository"):
                    build.source_archive(root / "source.tar.gz")
                self.assertEqual(commands.call_count, 1)

    def test_runtime_digest_ignores_app_and_host_toolchains_but_tracks_guest(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            names = ["crates/limen-app/src/app_updates.rs", "config/github-host-toolchains.json", "guest/runtime/proton-run"]
            for name in names:
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text("original")
            with patch.object(build, "ROOT", root), patch.object(build, "run", return_value=SimpleNamespace(
                    stdout=("\0".join(names) + "\0").encode())):
                before = build.runtime_inputs()["sha256"]
                (root / names[0]).write_text("new UI")
                (root / names[1]).write_text("new file entry")
                self.assertEqual(before, build.runtime_inputs()["sha256"])
                (root / names[2]).write_text("new routing")
                self.assertNotEqual(before, build.runtime_inputs()["sha256"])

    def test_semver_precedence_and_strict_channels(self):
        tags = ["v0.2.0-alpha.2", "v0.2.0-alpha.10", "v0.2.0-beta.1", "v0.2.0"]
        rows = [build.tag_info(tag) for tag in tags]
        self.assertEqual(rows, sorted(rows, key=lambda row: row["precedence"]))
        self.assertEqual([r["channel"] for r in rows], ["alpha", "alpha", "beta", "stable"])
        for value in ["v01.2.0", "v1.2.3-alpha.01", "v1.2.3-rc.1", "v1.2.3+test", "$(touch nope)"]:
            with self.subTest(value=value), self.assertRaises(ValueError):
                build.tag_info(value)

    def test_update_feed_binds_dmg_identity_and_short_expiry(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            (directory / 'Limen.dmg').write_bytes(b'dmg')
            with patch.object(release, 'sign'), patch.object(release, 'verify'), \
                 patch.object(release.time, 'time', return_value=1000), \
                 patch.dict(os.environ, {'GITHUB_REPOSITORY': 'example/limen',
                                         'LIMEN_UPDATE_KEY_ID': 'updates',
                                         'LIMEN_UPDATE_PUBLIC_KEY': 'unused'}):
                release.feed('v0.3.0-beta.1', directory)
            record = json.loads((directory / 'beta.json').read_text())
        self.assertEqual(record['expires_unix'], 1000 + 180 * 86400)
        self.assertEqual((record['size'], record['sha256']), (3, hashlib.sha256(b'dmg').hexdigest()))

    def test_manual_stable_build_rejected_before_network(self):
        with tempfile.TemporaryDirectory() as temporary, patch.object(release, "ROOT", Path(temporary)), \
             patch.dict(os.environ, GITHUB_EVENT_NAME="workflow_dispatch"), \
             patch.object(release, "github_json") as network:
            with self.assertRaisesRegex(ValueError, "alpha"):
                release.plan("v0.2.0", Path(temporary) / "plan.json")
            network.assert_not_called()

    def test_component_key_reuses_unrelated_changes_but_tracks_source_pin(self):
        with patch.object(build, "runtime_inputs", return_value={"files": {
            "scripts/build-linux-4k": "a", "tools/linux-kernel-builder/Dockerfile": "b",
            "guest/runtime/proton-run": "c"}}) as inputs:
            first = build.component_key("kernel")
            inputs.return_value["files"]["guest/runtime/proton-run"] = "changed"
            self.assertEqual(first, build.component_key("kernel"))
            inputs.return_value["files"]["scripts/build-linux-4k"] = "changed"
            self.assertNotEqual(first, build.component_key("kernel"))

    def test_component_archive_roundtrip_and_tampering(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            relative = "build/runtime/fixture"
            path = root / relative
            path.mkdir(parents=True)
            (path / "tool").write_bytes(b"compiled bytes")
            with patch.object(build, "ROOT", root), patch.object(build, "CACHE", root / "build"), \
                 patch.dict(build.COMPONENTS, fixture=([], [relative])), \
                 patch.object(build, "ASSEMBLY_COMPONENTS", {"fixture"}), \
                 patch.object(build, "component_key", return_value="input-hash"):
                archive = root / "component.tar.gz"
                build.pack_component("fixture", archive)
                build.verify_components()
                (path / "tool").write_bytes(b"tampered")
                with self.assertRaisesRegex(ValueError, "hash mismatch"):
                    build.verify_components()
                build.unpack_component(archive)
                build.verify_components()

    def test_archive_path_traversal_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            archive = root / "bad.tar.gz"
            with tarfile.open(archive, "w:gz") as output:
                info = tarfile.TarInfo("build/../../outside")
                info.size = 4
                output.addfile(info, io.BytesIO(b"data"))
            with patch.object(build, "ROOT", root), self.assertRaises(tarfile.TarError):
                build.unpack_component(archive)
            self.assertFalse((root.parent / "outside").exists())

    def test_release_source_inputs_fail_closed(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            payload = root / "payload"
            payload.mkdir()
            (payload / "source-delivery.json").write_text(json.dumps({
                "schema_version": 1, "corresponding_source_delivery_complete": False}))
            archive = root / "input.tar.gz"
            with tarfile.open(archive, "w:gz") as output:
                output.add(payload / "source-delivery.json", arcname="source-delivery.json")
            cache = root / "cache"
            with patch.object(release, "CACHE", cache), patch.dict(os.environ, {
                "LIMEN_RELEASE_INPUTS_URL": archive.as_uri(),
                "LIMEN_RELEASE_INPUTS_SHA256": build.digest(archive)}):
                (cache / "github").mkdir(parents=True)
                import shutil
                shutil.copyfile(archive, cache / "github/release-inputs.tar.gz")
                with self.assertRaisesRegex(ValueError, "corresponding-source"):
                    release.prepare_inputs()

    def test_workflows_are_pinned_and_isolate_releases(self):
        source = (ROOT / ".github/workflows/ci.yml").read_text()
        workflow = (ROOT / ".github/workflows/release.yml").read_text()
        runtime = (ROOT / ".github/workflows/runtime-build.yml").read_text()
        for text in [source, workflow, runtime]:
            self.assertNotIn("pull_request" + "_target", text)
            import re
            for action in re.findall(r"uses: (actions/[^\s]+)", text):
                self.assertRegex(action, r"@[0-9a-f]{40}$")
        self.assertNotIn("secrets.", source)
        self.assertNotIn("build-runtime-guest", source)
        self.assertNotIn("release create", source)
        self.assertIn("tags: ['v*']", workflow)
        self.assertIn("--draft", workflow)
        self.assertIn("--verify-tag", workflow)
        self.assertNotIn("--clobber", workflow)
        self.assertIn("environment: release", workflow)
        self.assertIn("environment: release", runtime)
        self.assertIn("ubuntu-24.04-arm", runtime)

class NotaryApiTests(unittest.TestCase):
    def test_api_key_notarization_preserves_profile_support_and_staples_only_acceptance(self):
        for accepted in (True, False):
            with self.subTest(accepted=accepted), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                artifact = root / "Limen.dmg"
                artifact.write_bytes(b"fixture")
                key = root / "AuthKey.p8"
                key.write_text("test-only")
                response = SimpleNamespace(stdout=json.dumps({"id": "submission", "status":
                    "Accepted" if accepted else "Invalid"}), stderr="", returncode=0)
                with patch.object(distribution, "signature", return_value="Authority=Developer ID Application: Fixture"), \
                     patch.object(distribution, "run", return_value=SimpleNamespace(stdout="{}", stderr="")) as commands, \
                     patch.object(distribution.subprocess, "run", return_value=response) as submit:
                    if accepted:
                        distribution.notarize(artifact, "", root / "evidence",
                            key=key, key_id="key-id", issuer="issuer")
                    else:
                        with self.assertRaises(ValueError):
                            distribution.notarize(artifact, "", root / "evidence",
                                key=key, key_id="key-id", issuer="issuer")
                    arguments = submit.call_args.args[0]
                    self.assertIn("--key", arguments)
                    self.assertIn("--key-id", arguments)
                    self.assertIn("--issuer", arguments)
                    self.assertNotIn("--keychain-profile", arguments)
                    stapled = any("staple" in list(call.args[0]) for call in commands.call_args_list)
                    self.assertEqual(stapled, accepted)


if __name__ == "__main__":
    unittest.main()
