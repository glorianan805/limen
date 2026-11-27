"""Build gate keys and the app-only reuse guard."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from tools import build_cache


class BuildCacheTests(unittest.TestCase):
    def test_digest_follows_content_mode_links_and_text(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "tree/sub").mkdir(parents=True)
            (root / "tree/a").write_bytes(b"one")
            (root / "tree/sub/b").write_bytes(b"two")
            os.symlink("a", root / "tree/link")
            first = build_cache.tree_digest([root / "tree"], ["image=1"])
            self.assertEqual(first, build_cache.tree_digest([root / "tree"], ["image=1"]))
            self.assertNotEqual(first, build_cache.tree_digest([root / "tree"], ["image=2"]))
            (root / "tree/sub/b").write_bytes(b"TWO")
            second = build_cache.tree_digest([root / "tree"], ["image=1"])
            self.assertNotEqual(first, second)
            os.chmod(root / "tree/a", 0o755)
            third = build_cache.tree_digest([root / "tree"], ["image=1"])
            self.assertNotEqual(second, third)
            os.unlink(root / "tree/link"); os.symlink("sub/b", root / "tree/link")
            self.assertNotEqual(third, build_cache.tree_digest([root / "tree"], ["image=1"]))
            with self.assertRaises(FileNotFoundError):
                build_cache.tree_digest([root / "missing"])

    def test_pass_records_are_not_reused_for_release_builds(self):
        self.assertTrue(build_cache.reuse_allowed({}))
        self.assertFalse(build_cache.reuse_allowed({"LIMEN_RELEASE_BUILD": "1"}))
        self.assertFalse(build_cache.reuse_allowed({"LIMEN_GATE_CACHE": "0"}))

    def test_app_only_rebuild_is_refused_when_a_runtime_input_changed(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)

            def git(*arguments):
                subprocess.run(["git", "-C", str(root), "-c", "user.name=t", "-c", "user.email=t@example.invalid",
                                *arguments], check=True, capture_output=True)

            git("init", "-q")
            for name in ("crates/limen-app/src/main.rs", "crates/limen-core/src/lib.rs", "guest/runtime/proton-run",
                         "docs/notes.md"):
                (root / name).parent.mkdir(parents=True, exist_ok=True)
                (root / name).write_text("first\n")
            git("add", "-A"); git("commit", "-q", "-m", "base")
            base = subprocess.check_output(["git", "-C", str(root), "rev-parse", "HEAD"], text=True).strip()
            (root / "crates/limen-app/src/main.rs").write_text("second\n")
            (root / "docs/notes.md").write_text("second\n")
            (root / "stray-note.md").write_text("untracked, not an input\n")
            git("add", "crates/limen-app"); git("commit", "-q", "-m", "app only")
            self.assertEqual(build_cache.runtime_input_changes(base, root), [])
            # An uncommitted guest edit, a committed shared-crate edit and a
            # new builder tool each make the old runtime stale.
            (root / "guest/runtime/proton-run").write_text("second\n")
            self.assertEqual(build_cache.runtime_input_changes(base, root), ["guest/runtime/proton-run"])
            (root / "crates/limen-core/src/lib.rs").write_text("second\n")
            git("add", "crates/limen-core"); git("commit", "-q", "-m", "core")
            (root / "tools").mkdir(); (root / "tools/new_gate.py").write_text("x\n")
            self.assertEqual(build_cache.runtime_input_changes(base, root),
                             ["crates/limen-core/src/lib.rs", "guest/runtime/proton-run", "tools/new_gate.py"])


if __name__ == "__main__":
    unittest.main()
