"""Keep mixed-transport client tests out of the Zink desktop startup probe."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

from pathlib import Path
import runpy
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
BUILD = runpy.run_path(str(ROOT / "scripts/run-guest-capability-probe"))["build_probe_wrapper"]


class CapabilityWrapperTests(unittest.TestCase):
    def test_zink_desktop_uses_only_zink_clients(self):
        with tempfile.TemporaryDirectory() as directory:
            wrapper = Path(directory) / "probe"
            BUILD(wrapper, None, desktop_zink=True, gl_cts_cases=("KHR-GL33.*",))
            text = wrapper.read_text()
            self.assertNotIn("--output /root/gl-virgl", text)
            self.assertIn("--output /root/gl-zink.json", text)
            self.assertIn("LIMEN_CAPS_VIRGL_CONTROLS_SKIPPED:desktop-zink", text)
            self.assertIn("--deqp-case='KHR-GL33.*'", text)
            self.assertIn("LIMEN_CAPS_END", text)
            subprocess.run(["sh", "-n", str(wrapper)], check=True)

    def test_default_retains_virgl_isolation_controls(self):
        with tempfile.TemporaryDirectory() as directory:
            wrapper = Path(directory) / "probe"
            BUILD(wrapper, None)
            text = wrapper.read_text()
            self.assertIn("--output /root/gl-virgl.json", text)
            self.assertIn("--output /root/gl-virgl-after-zink.json", text)
            subprocess.run(["sh", "-n", str(wrapper)], check=True)


if __name__ == "__main__":
    unittest.main()
