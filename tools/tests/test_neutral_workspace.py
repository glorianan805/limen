"""A failed build lease must never clean another native build's workspace."""
import hashlib
from pathlib import Path
import shutil
import subprocess
import unittest
import uuid


class NeutralWorkspaceTests(unittest.TestCase):
    def test_existing_workspace_survives_the_failed_callers_exit_trap(self):
        identity = hashlib.sha256(uuid.uuid4().bytes).hexdigest()
        workspace = Path("/tmp") / ("limen-angle-" + identity)
        workspace.mkdir(mode=0o700)
        self.addCleanup(shutil.rmtree, workspace)
        marker = workspace / "another-build"
        marker.write_text("preserve")
        helper = Path(__file__).resolve().parents[2] / "scripts/lib/neutral-native-workspace"
        child = subprocess.run(["/bin/sh", "-eu", "-c",
                                '. "$1"; trap limen_remove_neutral_workspace EXIT; '
                                'limen_prepare_neutral_workspace angle "$2" /unused',
                                "fixture", str(helper), identity], capture_output=True)
        self.assertNotEqual(child.returncode, 0)
        self.assertEqual(marker.read_text(), "preserve")


if __name__ == "__main__":
    unittest.main()
