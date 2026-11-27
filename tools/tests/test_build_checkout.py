"""Exercise bundle checkout policy with disposable Git repositories only."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from tools.build_checkout import CheckoutError, require_main_checkout

ROOT = Path(__file__).resolve().parents[2]


@unittest.skipUnless(shutil.which("git"), "git is required")
class BuildCheckoutTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="limen-build-checkout-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.primary = self.root / "primary"
        self.environment = dict(
            os.environ, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
            GIT_AUTHOR_NAME="Fixture", GIT_AUTHOR_EMAIL="fixture@localhost",
            GIT_COMMITTER_NAME="Fixture", GIT_COMMITTER_EMAIL="fixture@localhost",
        )
        for name in ("GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE"):
            self.environment.pop(name, None)
        self.git("init", "-q", str(self.primary))
        self.git("-C", str(self.primary), "symbolic-ref", "HEAD", "refs/heads/main")
        for name in ("scripts/build-macos-app", "scripts/build-user-test-app",
                     "tools/build_checkout.py"):
            # Some source distributions omit the local candidate wrapper.
            if name == "scripts/build-user-test-app" and not (ROOT / name).is_file():
                continue
            target = self.primary / name
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / name, target)
        self.git("-C", str(self.primary), "add", "scripts", "tools")
        self.git("-C", str(self.primary), "commit", "-qm", "fixture")

    def git(self, *arguments):
        return subprocess.run(
            ["git", *arguments], env=self.environment, capture_output=True,
            text=True, check=True, timeout=20,
        )

    def linked_main(self):
        self.git("-C", str(self.primary), "checkout", "-qb", "development")
        linked = self.root / "linked"
        self.git("-C", str(self.primary), "worktree", "add", "-q", str(linked), "main")
        return linked

    def test_primary_main_and_its_symlink_alias_are_accepted(self):
        self.assertEqual(require_main_checkout(self.primary), self.primary)
        alias = self.root / "alias"
        alias.symlink_to(self.primary, target_is_directory=True)
        self.assertEqual(require_main_checkout(alias), self.primary)

    def test_primary_other_branch_is_rejected(self):
        self.git("-C", str(self.primary), "checkout", "-qb", "feature")
        with self.assertRaisesRegex(CheckoutError, "branch main"):
            require_main_checkout(self.primary)

    def test_detached_head_is_rejected(self):
        self.git("-C", str(self.primary), "checkout", "-q", "--detach")
        with self.assertRaisesRegex(CheckoutError, "branch main"):
            require_main_checkout(self.primary)

    def test_hosted_release_accepts_only_clean_matching_tag(self):
        self.git("-C", str(self.primary), "tag", "v0.2.0-alpha.1")
        self.git("-C", str(self.primary), "checkout", "-q", "--detach")
        with patch.dict(os.environ, GITHUB_ACTIONS="true", RUNNER_ENVIRONMENT="github-hosted",
                        GITHUB_EVENT_NAME="workflow_dispatch", RELEASE_TAG="v0.2.0-alpha.1"):
            self.assertEqual(require_main_checkout(self.primary), self.primary)
            (self.primary / "scripts/build-macos-app").write_text("changed")
            with self.assertRaisesRegex(CheckoutError, "tracked changes"):
                require_main_checkout(self.primary)
        with patch.dict(os.environ, GITHUB_ACTIONS="true", RUNNER_ENVIRONMENT="github-hosted",
                        GITHUB_EVENT_NAME="workflow_dispatch", RELEASE_TAG="v0.2.0"):
            with self.assertRaisesRegex(CheckoutError, "alpha"):
                require_main_checkout(self.primary)

    def test_linked_main_is_rejected(self):
        with self.assertRaisesRegex(CheckoutError, "linked worktree"):
            require_main_checkout(self.linked_main())

    def test_subdirectory_and_non_git_directory_are_rejected(self):
        with self.assertRaisesRegex(CheckoutError, "primary checkout"):
            require_main_checkout(self.primary / "scripts")
        with self.assertRaisesRegex(CheckoutError, "primary Git checkout"):
            require_main_checkout(self.root)

    def test_exported_repository_variables_cannot_hide_linked_checkout(self):
        linked = self.linked_main()
        with patch.dict(os.environ, {
            "GIT_DIR": str(self.primary / ".git"),
            "GIT_WORK_TREE": str(self.primary),
            "GIT_COMMON_DIR": str(self.primary / ".git"),
        }):
            with self.assertRaisesRegex(CheckoutError, "linked worktree"):
                require_main_checkout(linked)

    def test_available_builders_refuse_linked_main_before_build_or_storage_access(self):
        linked = self.linked_main()
        output = self.root / "never-created"
        for name, arguments in (
            ("build-macos-app", [str(output / "Limen.app")]),
            ("build-user-test-app", [
                "--data-root", str(output / "personal"),
                "--output-root", str(output / "build"),
                "--app", str(output / "Limen.app"),
                "--neptune-root", str(output / "neptune"),
            ]),
        ):
            if name == "build-user-test-app" and not (ROOT / "scripts" / name).is_file():
                continue
            with self.subTest(builder=name):
                result = subprocess.run(
                    ["/bin/sh", str(linked / "scripts" / name), *arguments],
                    env=self.environment, text=True, capture_output=True,
                    check=False, timeout=15,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("linked worktree", result.stderr)
                self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()
