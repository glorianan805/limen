from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
PATCH = ROOT / "patches/kosmickrisp/0034-command-pool-large-bo-reuse.patch"
FIXTURE = ROOT / "tools/tests/kosmickrisp_large_bo_cache.c"


class KosmicKrispLargeBoCacheTests(unittest.TestCase):
    @unittest.skipUnless(shutil.which("clang"), "requires a native C compiler")
    def test_actual_patch_allocator_with_fake_bo_backend(self):
        patch = PATCH.read_text()
        pool_diff = patch.split(
            "diff --git a/src/kosmickrisp/vulkan/kk_cmd_pool.c", 1
        )[1]
        first_hunk = pool_diff.split("@@", 2)[2].split("\n@@", 1)[0]
        additions = "\n".join(
            line[1:] for line in first_hunk.splitlines() if line.startswith("+")
        )
        implementation = additions.split("#define KK_LARGE_BO_CACHE_BYTES", 1)[1]
        implementation = "#define KK_LARGE_BO_CACHE_BYTES" + implementation

        with tempfile.TemporaryDirectory() as directory:
            build = Path(directory)
            (build / "cache-under-test.h").write_text(implementation)
            binary = build / "cache-tests"
            subprocess.run(
                [
                    "clang", "-std=c11", "-Wall", "-Wextra", "-Werror",
                    "-fsanitize=address,undefined", "-I", str(build),
                    str(FIXTURE), "-o", str(binary),
                ],
                check=True,
                capture_output=True,
                text=True,
            )
            result = subprocess.run(
                [str(binary)], check=True, capture_output=True, text=True
            )

        self.assertIn("KOSMICKRISP_LARGE_BO_CACHE_OK", result.stdout)


if __name__ == "__main__":
    unittest.main()
