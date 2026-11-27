import importlib.util
from pathlib import Path
import unittest

MODULE_PATH = Path(__file__).resolve().parents[1] / "gpu_clients.py"
SPEC = importlib.util.spec_from_file_location("gpu_clients", MODULE_PATH)
assert SPEC and SPEC.loader
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)


def client(creator, *times):
    return {"IOUserClientCreator": creator,
            "AppUsage": [{"API": "Metal", "accumulatedGPUTime": value} for value in times]}


class GpuClientTests(unittest.TestCase):
    def test_sums_every_client_of_a_process(self):
        totals = MODULE.gpu_times([
            client("pid 610, WindowServer", 100, 20),
            client("pid 610, WindowServer", 5),
            client("pid 42, python3.12"),
            {"AppUsage": []},
        ])
        self.assertEqual(totals, {(610, "WindowServer"): 125, (42, "python3.12"): 0})

    def test_reports_share_of_interval_busiest_first(self):
        before = {(1, "idle"): 50, (2, "ml-job"): 0, (3, "WindowServer"): 0}
        after = {(1, "idle"): 50, (2, "ml-job"): 300_000_000, (3, "WindowServer"): 40_000_000,
                 (4, "new-client"): 0}
        rows = MODULE.busy_clients(before, after, 1_000_000_000)
        self.assertEqual(rows, [
            dict(pid=2, name="ml-job", gpu_percent=30.0),
            dict(pid=3, name="WindowServer", gpu_percent=4.0),
        ])

    def test_client_opened_between_samples_starts_at_zero(self):
        rows = MODULE.busy_clients({}, {(5, "late"): 900}, 1_000)
        self.assertEqual(rows, [])


if __name__ == "__main__":
    unittest.main()
