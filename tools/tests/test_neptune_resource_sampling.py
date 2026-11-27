"""CPU fixtures for the existing profilers' Neptune resource samples."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools"))
import profile_pathway as host

spec = importlib.util.spec_from_file_location(
    "neptune_guest_profile", ROOT / "guest/diagnostics/profile-processes.py")
guest = importlib.util.module_from_spec(spec)
spec.loader.exec_module(guest)


class NeptuneResourceSamplingTests(unittest.TestCase):
    def test_guest_fd_and_drm_mapping_counts(self):
        with tempfile.TemporaryDirectory() as temporary:
            process = Path(temporary)
            (process / "fd").mkdir()
            for name in ("0", "2", "19", "not-a-descriptor"):
                (process / "fd" / name).touch()
            maps = (
                "1000-2000 rw-s 0000 00:00 1 /dev/dri/renderD128\n"
                "2000-3000 rw-s 0000 00:00 1 /dev/dri/renderD128 (deleted)\n"
                "3000-4000 rw-p 0000 00:00 0\n"
                "4000-5000 r--p 0000 00:00 2 /tmp/renderD128\n"
            )
            self.assertEqual(guest.resource_counts(process, maps),
                             dict(open_fds=3, map_count=4, renderd_mappings=2))

    def test_missing_guest_resources_stay_unknown(self):
        with tempfile.TemporaryDirectory() as temporary:
            value = guest.resource_counts(Path(temporary), None)
        self.assertIsNone(value["open_fds"])
        self.assertIsNone(value["map_count"])
        self.assertIsNone(value["renderd_mappings"])
        self.assertEqual(value["open_fds_error"], "FileNotFoundError")

    def test_unavailable_fd_does_not_erase_maps(self):
        with tempfile.TemporaryDirectory() as temporary:
            value = guest.resource_counts(Path(temporary), "")
        self.assertIsNone(value["open_fds"])
        self.assertEqual(value["map_count"], 0)
        self.assertEqual(value["renderd_mappings"], 0)

    def test_lsof_ignores_mappings_and_unrequested_processes(self):
        value = host.parse_open_fds(
            "p100\nfcwd\nftxt\nfmem\nf0\nf12\np999\nf0\np101\nftxt\n",
            [100, 101, 102])
        self.assertEqual(value, {100: 2, 101: 0, 102: None})

    def test_lsof_is_pid_scoped_and_bounded(self):
        result = subprocess.CompletedProcess([], 1, "p100\nf4\n", "")
        with patch.object(host.subprocess, "run", return_value=result) as run:
            counts, error = host.host_open_fds([100, 101])
        run.assert_called_once_with(
            ["lsof", "-nP", "-a", "-p", "100,101", "-Fpf"],
            capture_output=True, text=True, timeout=2)
        self.assertEqual(counts, {100: 1, 101: None})
        self.assertEqual(error, "lsof exited 1")

    def test_timeout_and_missing_lsof_are_unknown(self):
        for failure in (subprocess.TimeoutExpired("lsof", 2), FileNotFoundError()):
            with self.subTest(error=type(failure).__name__):
                with patch.object(host.subprocess, "run", side_effect=failure):
                    counts, error = host.host_open_fds([100])
                self.assertEqual(counts, {100: None})
                self.assertTrue(error)

    def test_empty_selection_never_runs_lsof(self):
        with patch.object(host.subprocess, "run") as run:
            self.assertEqual(host.host_open_fds([]), ({}, None))
        run.assert_not_called()

    def test_sampler_preserves_cpu_rows_and_samples_only_owned_pids_every_ten_seconds(self):
        class Stop:
            waits = 0
            def is_set(self):
                return self.waits >= 3
            def wait(self, _seconds):
                self.waits += 1

        rows = [
            dict(pid=100, ppid=1, command="limen-vmm hvf-boot", cpu_seconds=1.0),
            dict(pid=101, ppid=100, command="virgl_render_server", cpu_seconds=2.0),
            dict(pid=900, ppid=1, command="MTLCompilerService", cpu_seconds=3.0),
            dict(pid=999, ppid=1, command="unrelated", cpu_seconds=4.0),
        ]
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary) / "samples.jsonl"
            with patch.object(host, "processes", return_value=rows), \
                 patch.object(host, "host_open_fds", return_value=({100: 10, 101: 20}, None)) as fds, \
                 patch.object(host.time, "time_ns",
                              side_effect=[0, 100_000_000, 1_000_000_000,
                                           10_000_000_000, 10_100_000_000]):
                host.samples(100, output, Stop())
            records = [json.loads(line) for line in output.read_text().splitlines()]
        self.assertEqual(len(records), 9)
        self.assertEqual(fds.call_count, 2)
        self.assertTrue(all(call.args == ([100, 101],) for call in fds.call_args_list))
        self.assertEqual(sum("open_fds" in row for row in records), 4)
        self.assertTrue(all("cpu_percent_interval" in row for row in records))
        self.assertTrue(all("open_fds" not in row for row in records if row["pid"] == 900))
        self.assertTrue(all("open_fds" not in row for row in records[3:6]))


if __name__ == "__main__":
    unittest.main()
