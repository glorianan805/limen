#!/usr/bin/env python3
"""CPU-only session ownership/provenance and VM exclusion regressions."""
import contextlib
import io
import json
import os
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import msc_warframe_session as session


APPLE_VM = ("/System/Library/Frameworks/Virtualization.framework/Versions/A/XPCServices/"
            "com.apple.Virtualization.VirtualMachine.xpc/Contents/MacOS/"
            "com.apple.Virtualization.VirtualMachine")


class VirtualMachineGuardTests(unittest.TestCase):
    def test_observed_apple_virtualization_worker_is_a_vm(self):
        self.assertTrue(session.is_vm_process(APPLE_VM, APPLE_VM))

    def test_common_vm_workers_and_limen_boot_are_recognized(self):
        for executable in ("/opt/homebrew/bin/qemu-system-aarch64", "/opt/homebrew/bin/vfkit",
                           "/Applications/VMware Fusion.app/Contents/Library/vmware-vmx",
                           "/Applications/VirtualBox.app/Contents/MacOS/VBoxHeadless",
                           "/Applications/Parallels Desktop.app/Contents/MacOS/prl_vm_app"):
            with self.subTest(executable=executable):
                self.assertTrue(session.is_vm_process(executable, executable))
        self.assertTrue(session.is_vm_process("/tmp/limen-vmm-shader", "/tmp/limen-vmm-shader hvf-boot --disk trial.ext4"))

    def test_inspectors_and_disk_utilities_are_not_vm_workers(self):
        self.assertFalse(session.is_vm_process("/usr/bin/grep", "grep " + APPLE_VM))
        self.assertFalse(session.is_vm_process("/usr/bin/python3", "python3 inspect-vm.py " + APPLE_VM))
        self.assertFalse(session.is_vm_process("/opt/homebrew/bin/qemu-img", "qemu-img info disk.qcow2"))
        self.assertFalse(session.is_vm_process("/tmp/limen-vmm-shader", "/tmp/limen-vmm-shader info"))

    def test_lima_colima_and_docker_backends_block_the_vm_slot(self):
        rows = [
            ("/opt/homebrew/bin/limactl", "limactl hostagent --pidfile owned.pid colima-a"),
            ("/opt/homebrew/bin/limactl", "limactl start --name owned instance.yaml"),
            ("/opt/homebrew/bin/colima", "colima --profile a start --arch aarch64"),
            ("/Applications/Docker.app/Contents/MacOS/com.docker.backend", "com.docker.backend"),
            ("/Applications/Docker.app/Contents/MacOS/com.docker.virtualization", "com.docker.virtualization"),
        ]
        for executable, command in rows:
            with self.subTest(command=command):
                self.assertTrue(session.is_vm_process(executable, command))
        for executable, command in [
            ("/opt/homebrew/bin/limactl", "limactl list --json"),
            ("/opt/homebrew/bin/colima", "colima status --profile a"),
            ("/usr/bin/python3", "python3 inspector.py limactl hostagent"),
            ("/usr/bin/rg", "rg colima start source.txt"),
        ]:
            with self.subTest(command=command):
                self.assertFalse(session.is_vm_process(executable, command))

    def test_vm_blocks_before_disk_lease_or_spawn(self):
        with patch.object(session, "vm_processes", return_value=[{"pid": 91203, "executable": APPLE_VM}]):
            with patch.object(session, "DiskLease") as lease, patch.object(session, "spawn_with_disk_lease") as spawn:
                with self.assertRaisesRegex(RuntimeError, "another VM is running"):
                    session.start({"candidate_status": "released-for-boot"}, Path("/unused"), Path("/unused"), Path("/unused"))
                lease.assert_not_called()
                spawn.assert_not_called()



class RecoveredSeedTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="limen-f2-cpu-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        self.task = self.root / "build/results/owned"
        self.session_dir = self.task / "session"
        self.session_dir.mkdir(parents=True)
        self.seed = self.task / "seed.fixture"
        self.disk = self.session_dir / "clone.fixture"
        self.seed.write_text("seed-fixture")
        self.disk.write_text("seed-fixture")
        self.receipt = self.task / "recovery.json"
        self.clone_receipt = self.session_dir / "clone.json"
        self.component = self.task / "component.fixture"
        self.component.write_text("not an executable")
        self.forbidden = self.root / "never-access-original" / "rc73.fixture"
        self.recovery = dict(
            schema_version=1, operation="repair", outcome="recovered", error=None,
            canonical_source_path=str(self.seed), post_repair_fsck_status=0,
            quarantine_cleared=True,
            post_repair_disk_verdict=dict(clean=True, raw_exit_status=0, image=str(self.seed)))
        self.write_json(self.receipt, self.recovery)
        identity = session.disk_identity(self.disk)
        self.clone = dict(
            schema_version=1, method="apfs-cow-clone", source=str(self.seed),
            source_identity=session.disk_identity(self.seed), destination=str(self.disk),
            destination_identity={key: identity[key] for key in ("device", "inode", "size", "links")},
            recovery_receipt_sha256=session.digest(self.receipt))
        self.write_json(self.clone_receipt, self.clone)
        caches = {}
        for key in ("LIMEN_KK_METAL_CACHE_DIR", "LIMEN_VKR_CACHE_DIR", "MESA_SHADER_CACHE_DIR"):
            path = self.session_dir / key.lower()
            path.mkdir()
            caches[key] = str(path)
        self.config = dict(
            task_root=str(self.task), session_root=str(self.session_dir), disk=str(self.disk),
            source_mode="recovered-seed",
            recovered_seed=dict(path=str(self.seed), identity=session.disk_identity(self.seed),
                recovery_receipt=dict(path=str(self.receipt), sha256=session.digest(self.receipt))),
            clone_provenance=dict(path=str(self.clone_receipt), sha256=session.digest(self.clone_receipt)),
            # Deliberately stale legacy keys must never be read in recovered mode.
            source=str(self.forbidden), source_identity={}, source_marker_sha256="forbidden",
            mode="msc", strict_msc=False, driver="CPU fixture; no driver",
            driver_sha256="CPU fixture; no driver", session_purpose="diagnostic-profile",
            candidate_status="released-for-boot",
            command=["not-executed", "hvf-boot", "--disk", str(self.disk), "--control",
                     "--keep-control-session", "--wait-for-poweroff", "--host-owns-force-stop"],
            components={"fixture": dict(path=str(self.component), sha256=session.digest(self.component))},
            environment=dict(caches, LIMEN_KK_SHADER_COMPILER="msc", LIMEN_KK_MSC_COMPARE="0",
                             DYLD_PRINT_LIBRARIES="1", LIMEN_KK_CACHE_LOG="1", LIMEN_KK_GPL="1"))
        root_patch = patch.object(session, "ROOT", self.root)
        root_patch.start()
        self.addCleanup(root_patch.stop)

    @staticmethod
    def write_json(path, value):
        path.write_text(json.dumps(value, sort_keys=True) + "\n")

    @contextlib.contextmanager
    def reject_original_access(self):
        with contextlib.ExitStack() as stack:
            for name in ("stat", "lstat", "open", "resolve"):
                original = getattr(Path, name)
                def guarded(path, *args, _original=original, **kwargs):
                    if "never-access-original" in path.parts:
                        raise AssertionError("forbidden original access: " + str(path))
                    return _original(path, *args, **kwargs)
                stack.enter_context(patch.object(Path, name, guarded))
            yield

    def mock_session(self, after_wait=None):
        child = Mock(pid=123456789)
        def wait():
            if after_wait is not None:
                after_wait()
            return 0
        child.wait.side_effect = wait
        child.poll.return_value = 0
        def spawn(_command, _lease, **kwargs):
            self.spawn_environment = kwargs["env"]
            kwargs["stdout"].write("LIMEN_RUNTIME_ROOT_READONLY\nLIMEN_RUNTIME_COMPLETE\n")
            kwargs["stdout"].flush()
            return child
        verdict = SimpleNamespace(verdict={"clean": True, "fixture": True})
        with contextlib.ExitStack() as stack:
            replacements = {
                "vm_processes": dict(return_value=[]),
                "power_state": dict(return_value={"power_source": "AC Power", "power_mode": "automatic"}),
                "require_ac_power": {}, "read_only_check": dict(return_value=verdict),
                "verified_clean": dict(return_value=True), "write_check_log": {},
                "DiskLease": {}, "spawn_with_disk_lease": dict(side_effect=spawn)}
            for name, options in replacements.items():
                stack.enter_context(patch.object(session, name, **options))
            stack.enter_context(patch.object(session.shutil, "disk_usage",
                return_value=SimpleNamespace(free=200 * 1024**3)))
            stack.enter_context(patch.object(session.threading, "Thread"))
            stack.enter_context(patch.object(session.signal, "signal"))
            stack.enter_context(contextlib.redirect_stdout(io.StringIO()))
            return session.start(self.config, self.task, self.session_dir, self.disk)

    def test_recovered_session_never_reads_legacy_original_paths(self):
        with self.reject_original_access():
            self.assertEqual(session.validate(self.config), (self.task, self.session_dir, self.disk))
            self.assertEqual(self.mock_session(), 0)
        result = json.loads((self.session_dir / "result.json").read_text())
        self.assertTrue(result["recovered_seed_unchanged"])
        self.assertFalse(result["source_provenance"]["original_source_checked"])
        self.assertNotIn("original_source_unchanged", result)
        self.assertFalse(result["performance_measured"])
        self.assertEqual(result["session_purpose"], "diagnostic-profile")

    def test_game_sessions_enable_fence_and_control_stall_traces(self):
        self.config["environment"]["LIMEN_FENCE_TRACE"] = "0"
        self.assertEqual(self.mock_session(), 0)
        self.assertEqual(self.spawn_environment["LIMEN_FENCE_TRACE"], "1")
        recorded = json.loads((self.session_dir / "session.json").read_text())
        self.assertTrue(recorded["fence_trace"])
        self.assertTrue(recorded["gpu_control_stall_trace"])

    def test_changed_recovery_receipt_is_rejected(self):
        self.receipt.write_text(self.receipt.read_text() + " ")
        with self.assertRaisesRegex(ValueError, "recovery receipt changed"):
            session.validate(self.config)

    def test_failed_recovery_is_rejected_even_with_updated_hash(self):
        self.recovery["post_repair_fsck_status"] = 4
        self.write_json(self.receipt, self.recovery)
        self.config["recovered_seed"]["recovery_receipt"]["sha256"] = session.digest(self.receipt)
        with self.assertRaisesRegex(ValueError, "completed clean seed recovery"):
            session.validate(self.config)

    def test_changed_seed_is_rejected(self):
        self.seed.write_text("changed seed content")
        with self.assertRaisesRegex(ValueError, "recovered seed identity changed"):
            session.validate(self.config)

    def test_quarantined_seed_is_rejected(self):
        session.dirty_marker_path(self.seed).write_text("quarantined fixture")
        with self.assertRaisesRegex(ValueError, "recovered seed is quarantined"):
            session.validate(self.config)

    def test_escaped_seed_is_rejected_without_access(self):
        self.config["recovered_seed"]["path"] = str(self.forbidden)
        with self.reject_original_access(), self.assertRaisesRegex(ValueError, "inside task root"):
            session.validate(self.config)

    def test_symlink_seed_is_rejected_without_following(self):
        alias = self.task / "seed-alias.fixture"
        alias.symlink_to(self.forbidden)
        self.config["recovered_seed"]["path"] = str(alias)
        with self.reject_original_access(), self.assertRaisesRegex(ValueError, "symlinks"):
            session.validate(self.config)

    def test_escaped_receipt_is_rejected_without_access(self):
        self.config["recovered_seed"]["recovery_receipt"]["path"] = str(self.forbidden)
        with self.reject_original_access(), self.assertRaisesRegex(ValueError, "inside task root"):
            session.validate(self.config)

    def test_receipt_cannot_name_an_outside_seed(self):
        self.recovery["canonical_source_path"] = str(self.forbidden)
        self.write_json(self.receipt, self.recovery)
        self.config["recovered_seed"]["recovery_receipt"]["sha256"] = session.digest(self.receipt)
        with self.reject_original_access(), self.assertRaisesRegex(ValueError, "inside task root"):
            session.validate(self.config)

    def test_changed_clone_receipt_is_rejected(self):
        self.clone_receipt.write_text(self.clone_receipt.read_text() + " ")
        with self.assertRaisesRegex(ValueError, "clone provenance changed"):
            session.validate(self.config)

    def test_replaced_clone_is_rejected(self):
        replacement = self.task / "replacement.fixture"
        replacement.write_text(self.disk.read_text())
        replacement.replace(self.disk)
        with self.assertRaisesRegex(ValueError, "clone identity changed"):
            session.validate(self.config)

    def test_clone_size_change_is_rejected(self):
        self.disk.write_text("different clone length")
        with self.assertRaisesRegex(ValueError, "clone identity changed"):
            session.validate(self.config)

    def test_clone_mtime_may_change_during_valid_run(self):
        self.disk.write_text("data-fixture")
        self.assertEqual(len("data-fixture"), len("seed-fixture"))
        session.validate(self.config)

    def test_escaped_clone_is_rejected_without_access(self):
        self.config["disk"] = str(self.forbidden)
        with self.reject_original_access(), self.assertRaisesRegex(ValueError, "inside task root"):
            session.validate(self.config)

    def test_escaped_command_clone_is_rejected_without_access(self):
        self.config["command"][3] = str(self.forbidden)
        with self.reject_original_access(), self.assertRaisesRegex(ValueError, "inside task root"):
            session.validate(self.config)

    def test_clone_receipt_cannot_name_an_outside_destination(self):
        self.clone["destination"] = str(self.forbidden)
        self.write_json(self.clone_receipt, self.clone)
        self.config["clone_provenance"]["sha256"] = session.digest(self.clone_receipt)
        with self.reject_original_access(), self.assertRaisesRegex(ValueError, "inside task root"):
            session.validate(self.config)

    def test_hardlinked_clone_is_rejected(self):
        (self.task / "hardlink.fixture").hardlink_to(self.disk)
        with self.assertRaisesRegex(ValueError, "hard-linked disk"):
            session.validate(self.config)

    def test_seed_and_clone_cannot_be_same_file(self):
        self.config["disk"] = str(self.seed)
        self.config["command"][3] = str(self.seed)
        with self.assertRaisesRegex(ValueError, "must differ"):
            session.validate(self.config)

    def test_checkout_alias_spelling_is_accepted(self):
        alias = self.root / "checkout-alias"
        alias.symlink_to(self.root, target_is_directory=True)
        raw_task = alias / "build/results/owned"
        result = session.task_owned_path(str(raw_task / "seed.fixture"), self.task, str(raw_task))
        self.assertEqual(result, self.seed)

    def test_changed_seed_after_mock_exit_is_reported_and_fails(self):
        with self.reject_original_access():
            self.assertEqual(self.mock_session(lambda: self.seed.write_text("changed after wait")), 1)
        result = json.loads((self.session_dir / "result.json").read_text())
        self.assertFalse(result["recovered_seed_unchanged"])
        self.assertIn("recovered seed identity changed", result["source_provenance"]["source_error"])
        self.assertFalse(result["source_provenance"]["original_source_checked"])

    def test_legacy_mode_keeps_original_and_marker_checks(self):
        original = self.root / "legacy.fixture"
        original.write_text("legacy original fixture")
        marker = session.dirty_marker_path(original)
        marker.write_text("legacy marker fixture")
        self.config.pop("source_mode")
        self.config.update(source=str(original), source_identity=session.disk_identity(original),
                           source_marker_sha256=session.digest(marker))
        session.validate(self.config)
        marker.write_text("changed marker")
        with self.assertRaisesRegex(ValueError, "original source quarantine changed"):
            session.validate(self.config)

    def test_unknown_source_mode_is_rejected(self):
        self.config["source_mode"] = "invented"
        with self.reject_original_access(), self.assertRaisesRegex(ValueError, "unsupported source"):
            session.validate(self.config)


    @contextlib.contextmanager
    def real_lease_session(self, after_wait=None):
        """Real lease/marker behavior on tiny fixtures; child and fsck mocked."""
        lease_class = session.DiskLease
        records = dict(leases=[], checks=[], output=io.StringIO())
        child = Mock(pid=123456789)
        child.poll.return_value = 0
        def wait():
            if after_wait:
                after_wait()
            return 0
        child.wait.side_effect = wait
        def lease_factory(path):
            lease = lease_class(path)
            records["leases"].append(lease.disk)
            self.addCleanup(lease.lock.unlink, missing_ok=True)
            return lease
        def checker(path):
            records["checks"].append(path)
            return SimpleNamespace(verdict={"clean": True, "fixture": True})
        def spawn(_command, _lease, **kwargs):
            kwargs["stdout"].write("LIMEN_RUNTIME_ROOT_READONLY\nLIMEN_RUNTIME_COMPLETE\n")
            kwargs["stdout"].flush()
            return child
        with contextlib.ExitStack() as stack:
            for name, options in {
                "vm_processes": dict(return_value=[]),
                "power_state": dict(return_value={"power_source": "AC Power", "power_mode": "automatic"}),
                "require_ac_power": {}, "verified_clean": dict(return_value=True),
                "write_check_log": {}, "DiskLease": dict(side_effect=lease_factory),
                "read_only_check": dict(side_effect=checker),
                "spawn_with_disk_lease": dict(side_effect=spawn),
            }.items():
                records[name] = stack.enter_context(patch.object(session, name, **options))
            stack.enter_context(patch.object(session.shutil, "disk_usage",
                return_value=SimpleNamespace(free=200 * 1024**3)))
            stack.enter_context(patch.object(session.threading, "Thread"))
            stack.enter_context(patch.object(session.signal, "signal"))
            stack.enter_context(contextlib.redirect_stdout(records["output"]))
            # Catch direct opens/stats too: real DiskLease uses os.open for
            # F_GETPATH on macOS before its later Path.stat.
            for name in ("open", "stat", "lstat"):
                original = getattr(os, name)
                def guarded(path, *args, _original=original, **kwargs):
                    if not isinstance(path, int) and "never-access-original" in os.fsdecode(path):
                        raise AssertionError("forbidden outside-fixture access: " + os.fsdecode(path))
                    return _original(path, *args, **kwargs)
                stack.enter_context(patch.object(os, name, guarded))
            yield records

    def outside_fixture(self):
        self.forbidden.parent.mkdir()
        self.forbidden.write_text("outside-task tiny fixture")
        marker = self.forbidden.with_name(self.forbidden.name + ".limen-unclean")
        marker.write_text("outside quarantine must remain unchanged")
        return marker

    def replace_clone_with_symlink(self):
        self.disk.rename(self.session_dir / "retained-clone.fixture")
        self.disk.symlink_to(self.forbidden)

    def test_source_provenance_rejects_clone_link_before_stat(self):
        self.disk.unlink()
        self.disk.symlink_to(self.forbidden)
        with self.reject_original_access(), self.assertRaisesRegex(ValueError, "symlinks"):
            session.source_provenance(self.config, self.task, self.disk)

    def test_validated_clone_link_is_rejected_before_start_writes_or_lease(self):
        self.outside_fixture()
        session.validate(self.config)
        self.replace_clone_with_symlink()
        with self.reject_original_access(), self.real_lease_session() as records:
            with self.assertRaisesRegex(ValueError, "symlinks"):
                session.start(self.config, self.task, self.session_dir, self.disk)
        self.assertEqual(records["leases"], [])
        self.assertEqual(records["checks"], [])
        records["spawn_with_disk_lease"].assert_not_called()
        self.assertFalse((self.session_dir / "session.json").exists())

    def test_validated_clone_replacement_is_rejected_before_start_writes_or_lease(self):
        session.validate(self.config)
        self.disk.rename(self.session_dir / "retained-clone.fixture")
        self.disk.write_text("seed-fixture")
        with self.real_lease_session() as records:
            with self.assertRaisesRegex(ValueError, "clone identity changed"):
                session.start(self.config, self.task, self.session_dir, self.disk)
        self.assertEqual(records["leases"], [])
        self.assertEqual(records["checks"], [])
        self.assertFalse((self.session_dir / "session.json").exists())

    def test_real_fixture_lease_normal_exit_clears_only_owned_marker(self):
        outside_marker = self.outside_fixture()
        owned_marker = session.dirty_marker_path(self.disk)
        with self.reject_original_access(), self.real_lease_session() as records:
            self.assertEqual(session.start(self.config, self.task, self.session_dir, self.disk), 0)
        self.assertEqual(records["leases"], [self.disk])
        self.assertEqual(records["checks"], [self.disk, self.disk])
        self.assertFalse(owned_marker.exists())
        self.assertEqual(outside_marker.read_text(), "outside quarantine must remain unchanged")

    def test_post_exit_clone_link_skips_fsck_and_preserves_both_markers(self):
        outside_marker = self.outside_fixture()
        owned_marker = session.dirty_marker_path(self.disk)
        marker_before = []
        def substitute():
            marker_before.append(owned_marker.read_bytes())
            self.replace_clone_with_symlink()
        with self.reject_original_access(), self.real_lease_session(substitute) as records:
            self.assertEqual(session.start(self.config, self.task, self.session_dir, self.disk), 1)
        self.assertEqual(records["checks"], [self.disk])
        self.assertEqual(owned_marker.read_bytes(), marker_before[0])
        self.assertEqual(outside_marker.read_text(), "outside quarantine must remain unchanged")
        result = json.loads((self.session_dir / "result.json").read_text())
        self.assertFalse(result["post_fsck_run"])
        self.assertFalse(result["clean_shutdown"])
        self.assertFalse(result["recovered_seed_unchanged"])
        self.assertIn("symlinks", result["source_provenance"]["source_error"])

    def test_post_exit_clone_inode_change_preserves_owned_marker(self):
        owned_marker = session.dirty_marker_path(self.disk)
        marker_before = []
        def substitute():
            marker_before.append(owned_marker.read_bytes())
            self.disk.rename(self.session_dir / "retained-clone.fixture")
            self.disk.write_text("seed-fixture")
        with self.real_lease_session(substitute) as records:
            self.assertEqual(session.start(self.config, self.task, self.session_dir, self.disk), 1)
        self.assertEqual(records["checks"], [self.disk])
        self.assertEqual(owned_marker.read_bytes(), marker_before[0])
        result = json.loads((self.session_dir / "result.json").read_text())
        self.assertFalse(result["post_fsck_run"])
        self.assertIn("clone identity changed", result["source_provenance"]["source_error"])

    def test_session_link_is_rejected_before_start_writes(self):
        self.forbidden.parent.mkdir()
        session.validate(self.config)
        self.session_dir.rename(self.task / "retained-session")
        self.session_dir.symlink_to(self.forbidden.parent, target_is_directory=True)
        with self.reject_original_access(), self.real_lease_session() as records:
            with self.assertRaisesRegex(ValueError, "symlinks"):
                session.start(self.config, self.task, self.session_dir, self.disk)
        self.assertEqual(records["leases"], [])
        self.assertEqual(records["checks"], [])
        self.assertEqual(list(self.forbidden.parent.iterdir()), [])

    def test_task_link_is_rejected_before_start_writes(self):
        self.forbidden.parent.mkdir()
        session.validate(self.config)
        self.task.rename(self.task.with_name("retained-task"))
        self.task.symlink_to(self.forbidden.parent, target_is_directory=True)
        with self.reject_original_access(), self.real_lease_session() as records:
            with self.assertRaisesRegex(ValueError, "symlinks"):
                session.start(self.config, self.task, self.session_dir, self.disk)
        self.assertEqual(records["leases"], [])
        self.assertEqual(records["checks"], [])
        self.assertEqual(list(self.forbidden.parent.iterdir()), [])

    def test_post_exit_session_link_reports_failure_without_outside_write(self):
        self.forbidden.parent.mkdir()
        retained = self.task / "retained-session"
        def substitute():
            self.session_dir.rename(retained)
            self.session_dir.symlink_to(self.forbidden.parent, target_is_directory=True)
        with self.reject_original_access(), self.real_lease_session(substitute) as records:
            self.assertEqual(session.start(self.config, self.task, self.session_dir, self.disk), 1)
        self.assertEqual(records["checks"], [self.disk])
        self.assertTrue((retained / "clone.fixture.limen-unclean").is_file())
        self.assertEqual(list(self.forbidden.parent.iterdir()), [])
        result = json.loads(records["output"].getvalue().splitlines()[-1])
        self.assertFalse(result["post_fsck_run"])
        self.assertFalse(result["clean_shutdown"])
        self.assertIn("symlinks", result["result_write_error"])


if __name__ == "__main__":
    unittest.main()
