"""Require the primary checkout on main before a product bundle build."""
import os
import re
from pathlib import Path
import subprocess
import sys


class CheckoutError(ValueError):
    pass


def require_main_checkout(project: Path) -> Path:
    project = project.resolve(strict=True)
    # Inspect the directory containing the builder, even when it was launched
    # from a shell that has Git's repository-selection variables exported.
    environment = os.environ.copy()
    for name in (
        "GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE", "GIT_PREFIX",
    ):
        environment.pop(name, None)

    def git(*arguments: str) -> str:
        result = subprocess.run(
            ["git", "-C", str(project), *arguments], env=environment,
            capture_output=True, text=True, check=False, timeout=10,
        )
        if result.returncode:
            raise CheckoutError(
                "bundle builds require the primary Git checkout on branch main"
            )
        return result.stdout.strip()

    root = Path(git("rev-parse", "--show-toplevel")).resolve()
    git_dir = Path(git("rev-parse", "--absolute-git-dir")).resolve()
    common_dir = Path(git("rev-parse", "--git-common-dir"))
    if not common_dir.is_absolute():
        common_dir = project / common_dir
    if root != project or git_dir != common_dir.resolve():
        raise CheckoutError(
            "bundle builds require the primary checkout, not a linked worktree"
        )
    if (environment.get("GITHUB_ACTIONS") == "true"
            and environment.get("RUNNER_ENVIRONMENT") == "github-hosted"
            and environment.get("RELEASE_TAG")
            and environment.get("GITHUB_EVENT_NAME") in {"push", "workflow_dispatch"}):
        tag = environment.get("RELEASE_TAG", "")
        if not re.fullmatch(r"v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-(alpha|beta)\.(0|[1-9][0-9]*))?", tag):
            raise CheckoutError("hosted product builds require a release tag")
        if environment["GITHUB_EVENT_NAME"] == "workflow_dispatch" and "-alpha." not in tag:
            raise CheckoutError("manual product builds require an alpha tag")
        if git("rev-parse", "--verify", "refs/tags/" + tag + "^{commit}") != git("rev-parse", "HEAD"):
            raise CheckoutError("release tag does not match the build commit")
        if git("status", "--porcelain", "--untracked-files=no"):
            raise CheckoutError("hosted release checkout has tracked changes")
        return root
    if git("symbolic-ref", "--quiet", "--short", "HEAD") != "main":
        raise CheckoutError("bundle builds require branch main in the primary checkout")
    return root


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: build_checkout.py PROJECT", file=sys.stderr)
        return 2
    try:
        require_main_checkout(Path(sys.argv[1]))
    except (CheckoutError, OSError, subprocess.TimeoutExpired) as error:
        print(str(error), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
