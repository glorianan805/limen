import datetime
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

MODULE_PATH = Path(__file__).resolve().parents[1] / "results_retention.py"
SPEC = importlib.util.spec_from_file_location("results_retention", MODULE_PATH)
assert SPEC and SPEC.loader
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)

TODAY = datetime.date(2026, 10, 7)


class RetentionTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.results = Path(self.temporary.name)
        MODULE.LARGE_BYTES = 6000

    def tearDown(self):
        self.temporary.cleanup()

    def write(self, relative, size=8192):
        path = self.results / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"x" * size)
        return path

    def manifest(self, *entries):
        (self.results / MODULE.MANIFEST).write_text(json.dumps({"keep": list(entries)}))

    def names(self, items):
        return sorted(str(relative) for relative, _, _ in items)

    def test_unclaimed_large_files_and_bundles_are_listed_small_files_are_not(self):
        self.write("run-a/runtime.ext4")
        self.write("run-a/log.txt", 10)
        self.write("heaven/capture.gputrace/MTLHeap-1")
        self.write("heaven/capture.gputrace/MTLHeap-2")
        self.write("profile/small.trace/data", 10)
        kept, unclaimed, problems = MODULE.plan(self.results, TODAY)
        self.assertEqual(kept, [])
        self.assertEqual(self.names(unclaimed), ["heaven/capture.gputrace", "run-a/runtime.ext4"])
        self.assertEqual(problems, [])

    def test_directory_entry_keeps_everything_inside_until_it_expires(self):
        self.write("candidate/machines/default/runtime.ext4")
        self.write("old/runtime.ext4")
        self.manifest(
            dict(path="candidate", reason="quiet app checks", until="2026-10-13"),
            dict(path="old", reason="closed diagnosis", until="2026-10-06"),
        )
        kept, unclaimed, problems = MODULE.plan(self.results, TODAY)
        self.assertEqual(self.names(kept), ["candidate/machines/default/runtime.ext4"])
        self.assertEqual(self.names(unclaimed), ["old/runtime.ext4"])
        self.assertEqual(problems, ["expired 2026-10-06: old"])

    def test_entry_without_reason_does_not_protect(self):
        self.write("quarantine/runtime.ext4")
        self.manifest(dict(path="quarantine", until="2026-12-01"))
        _, unclaimed, problems = MODULE.plan(self.results, TODAY)
        self.assertEqual(self.names(unclaimed), ["quarantine/runtime.ext4"])
        self.assertIn("incomplete entry ignored", problems[0])

    def test_prefix_of_a_name_is_not_a_parent(self):
        self.write("run-10/runtime.ext4")
        self.manifest(dict(path="run-1", reason="other run", until="2026-12-01"))
        _, unclaimed, _ = MODULE.plan(self.results, TODAY)
        self.assertEqual(self.names(unclaimed), ["run-10/runtime.ext4"])

    def test_old_runs_are_removed_whole_unless_something_inside_is_kept(self):
        import os
        old = datetime.datetime(2026, 10, 1).timestamp()
        for relative in ("old-investigation/log.txt", "pathway-profiling/perf-a/capture.png",
                         "kept-root/runtime/seed.tar.zst", "pathway-profiling/perf-new/log.txt"):
            path = self.write(relative, 10)
            if "new" not in relative:
                os.utime(path, (old, old))
        self.manifest(dict(path="kept-root/runtime", reason="candidate", until="2026-10-13"))
        _, unclaimed, _ = MODULE.plan(self.results, TODAY, max_age_days=3)
        self.assertEqual(self.names(unclaimed), ["old-investigation", "pathway-profiling/perf-a"])

    def test_large_file_inside_a_stale_run_is_listed_once(self):
        import os
        path = self.write("old/runtime.ext4")
        old = datetime.datetime(2026, 10, 1).timestamp()
        os.utime(path, (old, old))
        _, unclaimed, _ = MODULE.plan(self.results, TODAY, max_age_days=3)
        self.assertEqual(self.names(unclaimed), ["old"])

    def test_remove_handles_files_and_bundles(self):
        disk = self.write("run/runtime.ext4")
        bundle = self.write("run/a.trace/data").parent
        MODULE.remove(disk)
        MODULE.remove(bundle)
        self.assertFalse(disk.exists())
        self.assertFalse(bundle.exists())

    def test_personal_state_survives_expired_retention_and_stale_run_cleanup(self):
        import os
        disk = self.write("candidate/app-state/machines/default/runtime.ext4")
        marker = self.write(f"candidate/app-state/{MODULE.PERSONAL_STATE}", 10)
        self.manifest(dict(path="candidate/app-state", reason="old claim", until="2026-10-06"))
        old = datetime.datetime(2026, 10, 1).timestamp()
        for path in (disk, marker):
            os.utime(path, (old, old))
        kept, unclaimed, _ = MODULE.plan(self.results, TODAY, max_age_days=3)
        self.assertEqual(self.names(kept), ["candidate/app-state/machines/default/runtime.ext4"])
        self.assertTrue(kept[0][2]["personal"])
        self.assertEqual(unclaimed, [])

    def test_personal_state_needs_no_manifest_and_does_not_protect_sibling_disks(self):
        self.write("candidate/app-state/machine.ext4")
        self.write(f"candidate/app-state/{MODULE.PERSONAL_STATE}", 10)
        self.write("candidate/experiment.ext4")
        kept, unclaimed, problems = MODULE.plan(self.results, TODAY)
        self.assertEqual(self.names(kept), ["candidate/app-state/machine.ext4"])
        self.assertEqual(self.names(unclaimed), ["candidate/experiment.ext4"])
        self.assertEqual(problems, [])

    def test_personal_state_takes_precedence_over_temporary_parent_claim(self):
        self.write("candidate/app-state/machine.ext4")
        self.write(f"candidate/app-state/{MODULE.PERSONAL_STATE}", 10)
        self.manifest(dict(path="candidate", reason="test run", until="2026-10-13"))
        kept, _, _ = MODULE.plan(self.results, TODAY)
        self.assertTrue(kept[0][2]["personal"])

    def test_alias_to_relocated_personal_state_survives_stale_run_cleanup(self):
        import os
        with tempfile.TemporaryDirectory() as external:
            target = Path(external)
            (target / MODULE.PERSONAL_STATE).write_text("Personal library")
            old = datetime.datetime(2026, 10, 1).timestamp()
            run = self.results / "old-bundle"
            run.mkdir()
            (run / "app-state").symlink_to(target, target_is_directory=True)
            log = self.write("old-bundle/log.txt", 10)
            os.utime(log, (old, old))
            _, unclaimed, _ = MODULE.plan(self.results, TODAY, max_age_days=3)
            self.assertEqual(unclaimed, [])


if __name__ == "__main__":
    unittest.main()
