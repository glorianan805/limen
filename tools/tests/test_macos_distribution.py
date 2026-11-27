"""Notarization must fail closed before submitting or stapling unaccepted code."""
from pathlib import Path
import json
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from tools import macos_distribution as distribution


class NotarizationTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.app = self.root / "Limen.app"
        self.app.mkdir()

    @patch.object(distribution, "audit")
    @patch.object(distribution, "signature", return_value="TeamIdentifier=9827C97648\n")
    @patch.object(distribution, "run")
    def test_missing_profile_never_submits_or_creates_evidence(self, run, signature, audit):
        run.side_effect = subprocess.CalledProcessError(1, [], stderr="No Keychain password item found")
        evidence = self.root / "evidence"
        with patch.object(distribution.subprocess, "run") as submit:
            with self.assertRaisesRegex(ValueError, "store-credentials Limen.*9827C97648"):
                distribution.notarize(self.app, "Limen", evidence)
            submit.assert_not_called()
        self.assertFalse(evidence.exists())

    def submission(self, status):
        calls = []

        def run(command):
            calls.append([str(x) for x in command])
            return subprocess.CompletedProcess(command, 0, "{}", "")

        response = subprocess.CompletedProcess([], 0, json.dumps({"id": "fixture", "status": status}), "")
        with patch.object(distribution, "audit"), patch.object(distribution, "run", side_effect=run), \
                patch.object(distribution.subprocess, "run", return_value=response):
            if status == "Accepted":
                self.assertTrue(distribution.notarize(self.app, "Limen", self.root / "evidence")["stapled"])
            else:
                with self.assertRaisesRegex(ValueError, "did not accept"):
                    distribution.notarize(self.app, "Limen", self.root / "evidence")
        self.assertEqual(json.loads((self.root / "evidence/submission.json").read_text())["status"], status)
        return calls

    def test_rejection_is_recorded_and_never_stapled(self):
        calls = self.submission("Invalid")
        self.assertFalse(any("stapler" in c for c in calls))
        self.assertTrue((self.root / "evidence/notary-log.json").is_file())

    def test_only_accepted_submission_is_stapled_and_validated(self):
        calls = self.submission("Accepted")
        self.assertEqual([c[2] for c in calls if "stapler" in c], ["staple", "validate"])


if __name__ == "__main__":
    unittest.main()
