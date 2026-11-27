"""Exercise guest cache policy without mounting or starting a guest."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()


from pathlib import Path
import subprocess
import unittest


ROOT = Path(__file__).resolve().parents[2]
INIT = ROOT / "guest/runtime/limen-runtime-init"
KEY = "a" * 64


class GraphicsCacheTests(unittest.TestCase):
    def configure(self, mode, key=KEY, mount_status=0, install_status=0):
        source = INIT.read_text()
        function = source.split("configure_graphics_cache() {", 1)[1]
        function = "configure_graphics_cache() {" + function.split(
            "\nif ! configure_graphics_cache; then", 1
        )[0]
        script = """
kernel_parameter() {
    case "$1" in
        limen.graphics_cache) printf '%s' "$TEST_MODE" ;;
        limen.cache_key) printf '%s' "$TEST_KEY" ;;
    esac
}
mkdir() { printf 'mkdir:%s\n' "$*"; }
mount() { printf 'mount:%s\n' "$*"; return "$TEST_MOUNT_STATUS"; }
install() { printf 'install:%s\n' "$*"; return "$TEST_INSTALL_STATUS"; }
""" + function + """
configure_graphics_cache || exit 1
env | sort
"""
        return subprocess.run(
            ["/bin/sh", "-c", script],
            capture_output=True,
            text=True,
            check=False,
            env={
                "PATH": "/usr/bin:/bin",
                "TEST_MODE": mode,
                "TEST_KEY": key,
                "TEST_MOUNT_STATUS": str(mount_status),
                "TEST_INSTALL_STATUS": str(install_status),
                "HOME": "/home/limen",
            },
        )

    def test_default_preserves_driver_policy(self):
        result = self.configure("")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("LIMEN_GRAPHICS_CACHE:driver-default:unbounded", result.stdout)
        self.assertNotIn("mount:", result.stdout)
        self.assertNotIn("MESA_SHADER_CACHE_DIR=", result.stdout)

    def test_disabled_turns_off_all_three_guest_caches(self):
        result = self.configure("disabled")
        self.assertEqual(result.returncode, 0, result.stderr)
        for setting in (
            "MESA_SHADER_CACHE_DISABLE=true",
            "DXVK_SHADER_CACHE=0",
            "VKD3D_SHADER_CACHE_PATH=0",
        ):
            with self.subTest(setting=setting):
                self.assertIn(setting, result.stdout)
        self.assertNotIn("mount:", result.stdout)

    def test_bounded_caches_share_one_mount(self):
        result = self.configure("ephemeral-bounded")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.count("mount:"), 1)
        self.assertIn("mount:-t tmpfs -o mode=0755,size=256m", result.stdout)
        root = f"/run/limen/graphics-cache/{KEY}"
        for setting in (
            f"MESA_SHADER_CACHE_DIR={root}/mesa",
            f"DXVK_SHADER_CACHE_PATH={root}/dxvk",
            f"VKD3D_SHADER_CACHE_PATH={root}/vkd3d",
        ):
            with self.subTest(setting=setting):
                self.assertIn(setting, result.stdout)

    def test_bounded_directories_are_writable_by_desktop_user(self):
        result = self.configure("ephemeral-bounded")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("install:-d -m 0700 -o 1000 -g 1000", result.stdout)

    def test_cache_does_not_redirect_home_or_xdg_profile_state(self):
        result = self.configure("ephemeral-bounded")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("HOME=/home/limen", result.stdout)
        self.assertNotIn("XDG_CACHE_HOME=", result.stdout)

    def test_hash_prefix_is_normalized(self):
        result = self.configure("ephemeral-bounded", key=f"sha256-{KEY}")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"key={KEY}", result.stdout)

    def test_invalid_keys_are_rejected_before_mounting(self):
        for key in ("", "..", "a/b", "a" * 63, "a" * 65, "A" * 64):
            with self.subTest(key=key):
                result = self.configure("ephemeral-bounded", key=key)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("LIMEN_GRAPHICS_CACHE_FAILED:invalid-key", result.stdout)
                self.assertNotIn("mount:", result.stdout)

    def test_mount_failure_does_not_enable_cache(self):
        result = self.configure("ephemeral-bounded", mount_status=1)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("LIMEN_GRAPHICS_CACHE_FAILED:mount", result.stdout)
        self.assertNotIn("install:", result.stdout)
        self.assertNotIn("size_mib=256:key=", result.stdout)

    def test_directory_failure_does_not_enable_cache(self):
        result = self.configure("ephemeral-bounded", install_status=1)
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("size_mib=256:key=", result.stdout)

    def test_unknown_policy_is_rejected(self):
        result = self.configure("persistent")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("unsupported-mode=persistent", result.stdout)
        self.assertNotIn("mount:", result.stdout)


if __name__ == "__main__":
    unittest.main()
