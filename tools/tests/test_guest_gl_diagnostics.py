
try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import importlib.util
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import Mock


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    "glx_capability_probe", ROOT / "guest/zink-qualification/glx-capability-probe.py"
)
PROBE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(PROBE)


class OffscreenClearTests(unittest.TestCase):
    def setUp(self):
        self.gl = Mock()
        self.gl.glGenTextures.side_effect = lambda count, pointer: setattr(pointer._obj, "value", 7)
        self.gl.glGenFramebuffers.side_effect = lambda count, pointer: setattr(pointer._obj, "value", 9)
        self.gl.glCheckFramebufferStatus.return_value = 0x8CD5
        self.gl.glGetError.return_value = 0

    def test_reads_private_attachment_and_restores_default_framebuffer(self):
        def read_pixel(x, y, width, height, format_, type_, pointer):
            for component, value in enumerate((17, 91, 203, 255)):
                pointer._obj[component] = value

        self.gl.glReadPixels.side_effect = read_pixel

        result = PROBE.offscreen_clear_probe(self.gl)

        self.assertEqual(result["readback_rgba8"], [17, 91, 203, 255])
        self.gl.glFramebufferTexture2D.assert_called_once_with(0x8D40, 0x8CE0, 0x0DE1, 7, 0)
        self.gl.glBindFramebuffer.assert_called_with(0x8D40, 0)
        self.gl.glDeleteFramebuffers.assert_called_once()
        self.gl.glDeleteTextures.assert_called_once()

    def test_incomplete_attachment_is_reported_without_reading(self):
        self.gl.glCheckFramebufferStatus.return_value = 0x8CD6

        result = PROBE.offscreen_clear_probe(self.gl)

        self.assertEqual(result["framebuffer_status"], 0x8CD6)
        self.gl.glClear.assert_not_called()
        self.gl.glReadPixels.assert_not_called()


class CandidateComponentRejectionTests(unittest.TestCase):
    def reject(self, backend, component, message):
        result = subprocess.run(
            [str(ROOT / "scripts/run-guest-capability-probe"), "--host-vulkan", backend,
             "--moltenvk-component", str(component)],
            capture_output=True, text=True,
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn(message, result.stderr)

    def test_rejects_non_moltenvk_backend_before_boot(self):
        self.reject("kosmickrisp", ROOT / "build/results", "requires MoltenVK")

    def test_rejects_component_outside_owned_results_before_boot(self):
        self.reject("moltenvk", ROOT / "build/runtime/moltenvk", "owned build/results")

    def test_rejects_incomplete_component_before_boot(self):
        with tempfile.TemporaryDirectory(dir=ROOT / "build/results", prefix="candidate-check-") as directory:
            self.reject("moltenvk", directory, "missing its library")

    def test_rejects_zink_component_outside_owned_results_before_boot(self):
        result = subprocess.run(
            [str(ROOT / "scripts/run-guest-capability-probe"), "--host-vulkan", "moltenvk",
             "--zink-component", str(ROOT / "build/runtime/zink-guest")],
            capture_output=True, text=True,
        )

        self.assertEqual(result.returncode, 2)
        self.assertIn("owned build/results", result.stderr)


if __name__ == "__main__":
    unittest.main()
