"""Private game-capture regression controls; no Steam account, Wine, VM or GPU."""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

from pathlib import Path
import contextlib
import importlib.util
import io
import json
import os
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("msc_game_capture", ROOT / "tools/msc_game_capture.py")
TOOL = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(TOOL)
DIAG = runpy.run_path(str(ROOT / "guest/runtime/limen-game-diagnostics"))


class MscGameCaptureTests(unittest.TestCase):
    def setUp(self):
        # Resolve macOS's /var alias; the guest path guard deliberately rejects
        # symlink components, including benign host temporary-directory aliases.
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name).resolve()
        self.addCleanup(self.temp.cleanup)
        self.project = self.root / "project"
        self.output = self.project / "build/results/future/settings/msc-capture"
        self.output.parent.mkdir(parents=True)
        self.source = self.root / "native-layers"
        self.source.mkdir()
        for manifest, (name, library) in TOOL.LAYERS.items():
            data = bytearray(64)
            data[:6] = b"\x7fELF\x02\x01"
            data[18:20] = (183).to_bytes(2, "little")
            (self.source / library).write_bytes(data)
            (self.source / manifest).write_text(json.dumps({
                "file_format_version": "1.0.0",
                "layer": {"name": name, "type": "GLOBAL", "library_path": "./" + library}}))
        self.share = self.root / "logs"
        self.share.mkdir()
        with mock.patch.object(TOOL, "ROOT", self.project):
            TOOL.prepare(self.source, self.output, "future-warframe-01", ["230410"])
        self.env = {
            "LIMEN_MSC_CAPTURE_SESSION": "future-warframe-01",
            "STEAM_COMPAT_APP_ID": "230410", "SteamAppId": "230410",
            "STEAM_FOSSILIZE_DUMP_PATH": "/steam/rewritten/pipelines",
            "FOSSILIZE_DUMP_PATH": "/old/parent/path",
            "STEAM_FOSSILIZE_DUMP_PATH_READ_ONLY": "/steam/old.foz",
            "STEAM_FOSSILIZE_IDENTIFIER_DUMP_PATH": "/steam/identifiers",
            "STEAM_FOSSILIZE_PIPELINE_USE_DUMP_PATH": "/steam/uses",
            "VK_INSTANCE_LAYERS": "VK_LAYER_VALVE_steam_fossilize_arm64",
            "VK_LAYER_PATH": "/untrusted/layers",
            "VK_LOADER_LAYERS_ENABLE": "VK_LAYER_VALVE_steam_fossilize_arm64",
            "VK_LOADER_LAYERS_ALLOW": "*steam*",
            "VN_LIMEN_HOST_LANE": "kosmickrisp",
            "LIMEN_API_D3D11_PROFILE": "dxvk-kosmickrisp",
            "DXVK_CONFIG_FILE": "/private/game.conf",
        }

    def configure(self, env=None):
        return DIAG["configure_msc_capture"](self.env if env is None else env,
                                             settings=self.output, share=self.share)

    def test_game_boundary_replaces_steam_path_and_duplicates(self):
        route = self.configure()
        self.assertTrue(route.is_relative_to(self.share / "msc-capture/future-warframe-01/230410"))
        self.assertEqual(self.env["STEAM_FOSSILIZE_DUMP_PATH"], str(route / "fossilize/pipelines"))
        self.assertEqual(self.env["FOSSILIZE_DUMP_PATH"], self.env["STEAM_FOSSILIZE_DUMP_PATH"])
        self.assertEqual(self.env["VK_LOADER_LAYERS_ENABLE"],
                         "VK_LAYER_LIMEN_msc_device_capture,VK_LAYER_VALVE_steam_fossilize_1")
        self.assertEqual(self.env["VK_LOADER_LAYERS_DISABLE"], "VK_LAYER_VALVE_steam_fossilize_*")
        self.assertEqual(self.env["VK_LOADER_LAYERS_ALLOW"], "")
        self.assertEqual(self.env["DISABLE_VK_LAYER_VALVE_steam_fossilize_1"], "1")
        for key in ("VK_INSTANCE_LAYERS", "VK_LAYER_PATH",
                    "STEAM_FOSSILIZE_DUMP_PATH_READ_ONLY",
                    "STEAM_FOSSILIZE_IDENTIFIER_DUMP_PATH",
                    "STEAM_FOSSILIZE_PIPELINE_USE_DUMP_PATH"):
            self.assertNotIn(key, self.env)
        self.assertEqual(self.env["VN_LIMEN_HOST_LANE"], "kosmickrisp")
        self.assertEqual(self.env["LIMEN_API_D3D11_PROFILE"], "dxvk-kosmickrisp")
        self.assertEqual(self.env["DXVK_CONFIG_FILE"], "/private/game.conf")
        receipt = json.loads((route / "route.json").read_text())
        self.assertNotIn("DXVK_CONFIG_FILE", receipt["selected_environment"])
        self.assertFalse(receipt["actual_game_or_loader_capture_verified"])

    def test_repeated_launch_does_not_overwrite_earlier_capture(self):
        first = self.configure()
        marker = first / "fossilize/pipelines.fixture.foz"
        marker.write_bytes(b"prior fixture, not a real Fossilize database")
        second = self.configure()
        self.assertNotEqual(first, second)
        self.assertEqual(marker.read_bytes(), b"prior fixture, not a real Fossilize database")

    def test_ordinary_game_and_driver_probe_do_not_access_capture_settings(self):
        for env in ({"SteamAppId": "230410"},
                    dict(self.env, LIMEN_STEAM_DRIVER_PROBE="1"),
                    dict(self.env, STEAM_COMPAT_APP_ID="0", SteamAppId="0")):
            before = dict(env)
            self.assertIsNone(DIAG["configure_msc_capture"](
                env, settings=self.root / "does-not-exist", share=self.root / "absent"))
            self.assertEqual(env, before)

    def test_other_game_keeps_its_original_policy(self):
        env = dict(self.env, STEAM_COMPAT_APP_ID="883710", SteamAppId="883710")
        before = dict(env)
        self.assertIsNone(self.configure(env))
        self.assertEqual(env, before)

    def test_multigame_cli_routes_every_app_to_a_separate_device_capture(self):
        output = self.output.with_name("multigame-capture")
        argv = ["msc_game_capture", "prepare", "--source", str(self.source),
                "--output", str(output), "--session", "multigame-01", "--multigame"]
        with mock.patch.object(TOOL, "ROOT", self.project), \
                mock.patch.object(sys, "argv", argv), contextlib.redirect_stdout(io.StringIO()):
            TOOL.main()
        configured = json.loads((output / "game-capture.json").read_text())["app_ids"]
        self.assertEqual(configured, ["230410", "238960", "570", "12210", "5353770",
                                      "2938050", "2249600", "2231770", "2738000",
                                      "1224230", "754730"])
        paths = set()
        for appid in configured:
            with self.subTest(appid=appid):
                env = dict(self.env, STEAM_COMPAT_APP_ID=appid, SteamAppId=appid,
                           LIMEN_MSC_CAPTURE_SESSION="multigame-01")
                route = DIAG["configure_msc_capture"](env, settings=output, share=self.share)
                self.assertTrue(route.is_relative_to(self.share / "msc-capture/multigame-01" / appid))
                self.assertEqual(env["LIMEN_MSC_DEVICE_CAPTURE_DIR"], str(route / "device"))
                self.assertTrue((route / "device").is_dir())
                self.assertIn("VK_LAYER_LIMEN_msc_device_capture", env["VK_LOADER_LAYERS_ENABLE"])
                self.assertEqual(env["VN_LIMEN_HOST_LANE"], self.env["VN_LIMEN_HOST_LANE"])
                self.assertEqual(env["LIMEN_API_D3D11_PROFILE"], self.env["LIMEN_API_D3D11_PROFILE"])
                paths.add(route)
        self.assertEqual(len(paths), len(configured))

    def test_invalid_or_mismatched_session_and_app_ids_fail_without_env_change(self):
        for values in ({"LIMEN_MSC_CAPTURE_SESSION": "../outside"},
                       {"LIMEN_MSC_CAPTURE_SESSION": "wrong-session"},
                       {"SteamAppId": "883710"}):
            env = dict(self.env, **values)
            before = dict(env)
            with self.assertRaises(ValueError):
                self.configure(env)
            self.assertEqual(env, before)

    def test_modified_library_and_redirected_manifest_are_rejected(self):
        library = self.output / "libVkLayer_steam_fossilize.so"
        library.write_bytes(library.read_bytes() + b"changed")
        before = dict(self.env)
        with self.assertRaisesRegex(ValueError, "hash mismatch"):
            self.configure()
        self.assertEqual(self.env, before)
        # Even a matching hash cannot make an absolute manifest path eligible.
        config_path = self.output / "game-capture.json"
        config = json.loads(config_path.read_text())
        config["artifacts"][library.name] = TOOL.digest(library)
        manifest = self.output / "VkLayer_LIMEN_private_fossilize.json"
        data = json.loads(manifest.read_text())
        data["layer"]["library_path"] = "/outside/capture.so"
        manifest.write_text(json.dumps(data))
        config["artifacts"][manifest.name] = TOOL.digest(manifest)
        config_path.write_text(json.dumps(config))
        with self.assertRaisesRegex(ValueError, "redirects"):
            self.configure()

    def test_symlinked_config_and_output_parent_are_rejected(self):
        config = self.output / "game-capture.json"
        preserved = self.root / "external.json"
        config.rename(preserved)
        config.symlink_to(preserved)
        with self.assertRaisesRegex(ValueError, "regular"):
            self.configure()
        config.unlink()
        preserved.rename(config)
        outside = self.root / "outside"
        outside.mkdir()
        (self.share / "msc-capture").symlink_to(outside, target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "directory"):
            self.configure()
        self.assertEqual(list(outside.iterdir()), [])

    def test_prepare_refuses_existing_output_and_non_arm64_library(self):
        with mock.patch.object(TOOL, "ROOT", self.project):
            with self.assertRaisesRegex(ValueError, "overwrite"):
                TOOL.prepare(self.source, self.output, "future-warframe-02", ["230410"])
            library = self.source / "libVkLayer_steam_fossilize.so"
            data = bytearray(library.read_bytes())
            data[18:20] = (62).to_bytes(2, "little")
            library.write_bytes(data)
            with self.assertRaisesRegex(ValueError, "AArch64"):
                TOOL.prepare(self.source, self.output.with_name("wrong-arch"),
                             "future-warframe-02", ["230410"])
        self.assertFalse(self.output.with_name("wrong-arch").exists())

    def test_prepare_rejects_parent_traversal_and_symlinked_results_ancestor(self):
        with mock.patch.object(TOOL, "ROOT", self.project):
            escaped = self.project / "build/results/../../escaped"
            with self.assertRaisesRegex(ValueError, "inside this checkout"):
                TOOL.prepare(self.source, escaped, "future-warframe-02", ["230410"])
            self.assertFalse((self.project / "escaped").exists())
            cache = self.project / "build"
            retained = self.project / "cache-storage"
            cache.rename(retained)
            cache.symlink_to(retained, target_is_directory=True)
            with self.assertRaisesRegex(ValueError, "results root"):
                TOOL.prepare(self.source, self.output.with_name("redirected"),
                             "future-warframe-02", ["230410"])
            self.assertFalse((retained / "results/future/settings/redirected").exists())

    def test_generated_launcher_only_starts_steam_and_has_valid_shell_syntax(self):
        path = self.output / "start-steam-capture.sh"
        result = subprocess.run(["/bin/sh", "-n", str(path)], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        text = path.read_text()
        self.assertIn("exec /usr/local/bin/limen-steam", text)
        self.assertNotIn("-applaunch", text)
        self.assertNotIn("steam://", text)
        self.assertNotIn("VK_LOADER_LAYERS_ENABLE=", text)
        self.assertNotIn("STEAM_FOSSILIZE_DUMP_PATH=", text)

    def test_prepared_capture_defers_autostart(self):
        marker = self.output / "defer-steam-autostart"
        self.assertEqual(marker.read_text(), "capture-launcher-v1\n")
        receipt = json.loads((self.output / "preparation.json").read_text())
        self.assertEqual(receipt["artifacts"][marker.name], TOOL.digest(marker))
        helper = self.root / "steam-autostart"
        helper.write_text((ROOT / "guest/runtime/limen-steam-autostart").read_text().replace(
            "/mnt/mac/Shared/LimenSettings/msc-capture", str(self.output)))
        cmdline = self.root / "cmdline"
        cmdline.write_text("limen.launch_steam=1 limen.steam_app_id=230410")
        request = ["/bin/sh", str(helper), "--print-request", str(cmdline)]
        deferred = subprocess.run(request, capture_output=True, text=True)
        self.assertEqual(deferred.returncode, 0, deferred.stderr)
        self.assertEqual(deferred.stdout, "")
        self.assertIn("LIMEN_STEAM_AUTOSTART_DEFERRED:", deferred.stderr)
        marker.unlink()
        ordinary = subprocess.run(request, capture_output=True, text=True)
        self.assertEqual(ordinary.returncode, 0, ordinary.stderr)
        self.assertEqual(ordinary.stdout, "steam://rungameid/230410\n")

    def test_incomplete_recording_does_not_fall_back_to_plain_steam(self):
        (self.output / 'game-capture.json').unlink()
        helper = self.root / 'steam-autostart'
        helper.write_text((ROOT / 'guest/runtime/limen-steam-autostart').read_text().replace(
            '/mnt/mac/Shared/LimenSettings/msc-capture', str(self.output)))
        cmdline = self.root / 'cmdline'
        cmdline.write_text('limen.launch_steam=1')
        result = subprocess.run(['/bin/sh', str(helper), '--print-request', str(cmdline)],
                                capture_output=True, text=True)
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, '')
        self.assertIn('AUTOSTART_REJECTED', result.stderr)

    def test_prepared_shortcut_reaches_visible_missing_launcher_error(self):
        entry = (self.output / 'Record With Steam.desktop').read_text()
        self.assertIn('Name=Record With Steam\n', entry)
        self.assertIn('Exec=/usr/local/bin/limen-steam-record\n', entry)
        notice = self.root / 'notice'
        dialog = self.root / 'dialog'
        dialog.write_text('#!/bin/sh\nprintf "%s\\n" "$@" > "$NOTICE_FILE"\n')
        dialog.chmod(0o755)
        helper = self.root / 'record'
        helper.write_text((ROOT / 'guest/runtime/limen-steam-record').read_text()
                          .replace(TOOL.GUEST_SETTINGS, str(self.root / 'absent'))
                          .replace('/usr/local/bin/limen-quick-settings', str(dialog)))
        result = subprocess.run(['/bin/sh', str(helper)], env=dict(os.environ, NOTICE_FILE=str(notice)),
                                capture_output=True, text=True)
        self.assertEqual(result.returncode, 1)
        self.assertIn('Recording Isn’t Ready', notice.read_text())
        self.assertNotIn(str(self.root), notice.read_text())

    def test_generated_capture_restart_requires_confirmation_and_normal_exit(self):
        # Execute the real launcher with private command stubs; no host Steam.
        fakebin = self.root / "bin"
        fakebin.mkdir()
        for name, text in {
            "id": '#!/bin/sh\ncase "$1" in -un) echo limen;; -u) echo 1000;; *) exit 2;; esac\n',
            "pgrep": '#!/bin/sh\ntest "${PROBE_ERROR:-0}" = 0 || exit 2\ntest -f "$RUNNING_FILE"\n',
            "notice": '#!/bin/sh\nprintf "%s\\n" "$@" >> "$NOTICE_FILE"\n'
                      'test "$1" != --confirm || exit "${CONFIRM_STATUS:-1}"\n',
            "steam": '#!/bin/sh\nprintf "start:%s\\n" "$LIMEN_MSC_CAPTURE_SESSION" >> "$ACTIONS_FILE"\n',
            "observer": '#!/bin/sh\nprintf "shutdown:%s:%s\\n" "$*" "${LIMEN_MSC_CAPTURE_SESSION:-unset}" >> "$ACTIONS_FILE"\n'
                        'test "${SHUTDOWN_STATUS:-0}" = 0 || exit 1\nrm "$RUNNING_FILE"\n',
        }.items():
            path = fakebin / name
            path.write_text(text)
            path.chmod(0o755)
        notice = self.root / "notice.txt"
        running = self.root / "running.txt"
        actions = self.root / "actions.txt"
        launcher = self.root / "capture-launcher"
        launcher.write_text((self.output / "start-steam-capture.sh").read_text()
                           .replace(TOOL.GUEST_SETTINGS, str(self.output))
                           .replace(TOOL.GUEST_LOGS, str(self.share))
                           .replace("/usr/local/bin/limen-quick-settings", str(fakebin / "notice"))
                           .replace("/usr/local/bin/limen-steam-observer", str(fakebin / "observer"))
                           .replace("/usr/local/bin/limen-steam", str(fakebin / "steam")))
        env = dict(os.environ, PATH=str(fakebin) + ":/usr/bin:/bin",
                   DISPLAY=":fixture", WAYLAND_DISPLAY="", NOTICE_FILE=str(notice),
                   RUNNING_FILE=str(running), ACTIONS_FILE=str(actions))
        env.pop("LIMEN_MSC_CAPTURE_SESSION", None)
        for case, options, status, expected_actions, message in (
            ("cancel", {}, 0, [], "--confirm"),
            ("restart", {"CONFIRM_STATUS": "0"}, 0,
             ["shutdown:--shutdown-session limen:unset", "start:future-warframe-01"], "--confirm"),
            ("shutdown failed or timed out", {"CONFIRM_STATUS": "0", "SHUTDOWN_STATUS": "1"}, 1,
             ["shutdown:--shutdown-session limen:unset"], "Steam is still closing"),
            ("process probe failed", {"PROBE_ERROR": "1"}, 1, [], "couldn’t check"),
            ("settings missing", {"CONFIRM_STATUS": "0"}, 1, [], "settings are missing"),
        ):
            with self.subTest(case=case):
                running.touch()
                notice.unlink(missing_ok=True)
                actions.unlink(missing_ok=True)
                if case == "settings missing":
                    (self.output / "game-capture.json").unlink()
                result = subprocess.run(["/bin/sh", str(launcher)], env=dict(env, **options),
                                        capture_output=True, text=True, timeout=5)
                self.assertEqual(result.returncode, status, result.stderr)
                self.assertEqual(actions.read_text().splitlines() if actions.exists() else [], expected_actions)
                self.assertIn(message, notice.read_text())
                if case != "restart":
                    self.assertTrue(running.exists())

    def test_generated_launcher_reports_settings_log_and_exec_failures(self):
        # Run the generated script with private process/client/dialog stubs.
        # Filesystem blockers exercise real failed mkdir/redirection operations
        # without relying on chmod permissions or touching a guest/host client.
        fakebin = self.root / "failure-bin"
        fakebin.mkdir()
        for name, text in {
            "id": '#!/bin/sh\ncase "$1" in -un) echo limen;; -u) echo 1000;; *) exit 2;; esac\n',
            "pgrep": "#!/bin/sh\nexit 1\n",
            "notice": '#!/bin/sh\nprintf "%s\\n" "$@" > "$NOTICE_FILE"\n',
            "steam": '#!/bin/sh\necho started > "$STEAM_STARTED"\n',
        }.items():
            path = fakebin / name
            path.write_text(text)
            path.chmod(0o755)
        notice = self.root / "failure-notice.txt"
        started = self.root / "steam-started.txt"
        launcher = self.root / "failure-launcher"
        launcher.write_text(
            (self.output / "start-steam-capture.sh").read_text()
            .replace(TOOL.GUEST_SETTINGS, str(self.output))
            .replace(TOOL.GUEST_LOGS, str(self.share))
            .replace("/usr/local/bin/limen-quick-settings", str(fakebin / "notice"))
            .replace("/usr/local/bin/limen-steam", str(fakebin / "steam")))
        env = dict(os.environ, PATH=str(fakebin) + ":/usr/bin:/bin",
                   DISPLAY=":fixture", WAYLAND_DISPLAY="",
                   NOTICE_FILE=str(notice), STEAM_STARTED=str(started))
        records = self.share / "future-warframe-01"
        config = self.output / "game-capture.json"
        original_config = config.read_bytes()

        def check_failure(message, *arguments):
            notice.unlink(missing_ok=True)
            result = subprocess.run(["/bin/sh", str(launcher), *arguments], env=env,
                                    capture_output=True, text=True, timeout=5)
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertIn(message, result.stderr)
            self.assertEqual(notice.read_text().splitlines()[:2],
                             ["--error", "Recording Couldn’t Start"])
            self.assertIn(message, notice.read_text())
            self.assertNotIn(str(self.root), notice.read_text())
            self.assertFalse(started.exists())

        with self.subTest('unexpected shortcut arguments'):
            check_failure('Open Record With Steam without adding a game.', 'a-game.exe')

        with self.subTest('wrong desktop account'):
            user_helper = fakebin / 'id'
            original_id = user_helper.read_text()
            user_helper.write_text(original_id.replace('echo limen', 'echo someone-else'))
            check_failure('Open Record With Steam from the Limen desktop.')
            user_helper.write_text(original_id)

        with self.subTest("missing settings"):
            config.unlink()
            check_failure("Recording settings are missing")
            self.assertFalse(records.exists())
            config.write_bytes(original_config)

        with self.subTest("cannot create log directory"):
            records.write_text("blocked by a file\n")
            check_failure("Limen couldn’t save the recording log")
            records.unlink()

        with self.subTest("cannot append launcher log"):
            records.mkdir()
            (records / "launcher.log").mkdir()
            check_failure("Limen couldn’t save the recording log")
            shutil.rmtree(records)

        with self.subTest("missing Steam launcher"):
            (fakebin / "steam").unlink()
            check_failure("Steam is unavailable")

        with self.subTest("executable exists but exec fails"):
            # An executable with an absent interpreter passes test -x, but the
            # kernel rejects exec. The parent's dialog must still be reached.
            (fakebin / "steam").write_text(f"#!{fakebin}/absent-interpreter\n")
            (fakebin / "steam").chmod(0o755)
            check_failure("Steam couldn’t start")

    def test_actual_log_validator_rejects_duplicate_route_and_empty_output(self):
        output = self.configure()
        route_path = output / "route.json"
        receipt = json.loads(route_path.read_text())
        prefix = receipt["selected_environment"]["STEAM_FOSSILIZE_DUMP_PATH"]
        log = self.root / "proton.log"
        line = ('[Vulkan Loader] INFO | LAYER:   Inserted device layer '
                '"VK_LAYER_VALVE_steam_fossilize_1" '
                '(' + TOOL.GUEST_SETTINGS + '/libVkLayer_steam_fossilize.so)\n')
        target = 'Fossilize INFO: Overriding serialization path: "' + prefix + '".\n'
        chain = ('[Vulkan Loader] DRIVER: vkCreateDevice layer callstack setup to:\n'
                 '[Vulkan Loader] LAYER: VK_LAYER_VALVE_steam_fossilize_1\n'
                 '[Vulkan Loader] DRIVER: <Device>\n')
        log.write_text(line + chain + target)
        with self.assertRaisesRegex(ValueError, "nonempty"):
            TOOL.validate(route_path, log, output)
        (output / "fossilize/pipelines.fixture.foz").write_bytes(b"fixture payload; format not validated")
        result = TOOL.validate(route_path, log, output)
        self.assertEqual(result["status"], "PASS-routing-and-nonempty-output")
        self.assertFalse(result["pipeline_database_parse_verified"])
        log.write_text(line + target + line.replace("steam_fossilize_1", "steam_fossilize_arm64")
                       .replace(TOOL.GUEST_SETTINGS, "/Steam/steamrtarm64"))
        with self.assertRaisesRegex(ValueError, "exactly"):
            TOOL.validate(route_path, log, output)
        log.write_text(line + chain + target.replace(prefix, "/Steam/steamapps/shadercache/230410/old"))
        with self.assertRaisesRegex(ValueError, "escaped"):
            TOOL.validate(route_path, log, output)
        log.write_text(line + chain.replace('[Vulkan Loader] DRIVER: <Device>',
            '[Vulkan Loader] LAYER: VK_LAYER_VALVE_steam_fossilize_1\n'
            '[Vulkan Loader] DRIVER: <Device>') + target)
        with self.assertRaisesRegex(ValueError, "call chains"):
            TOOL.validate(route_path, log, output)

    def test_real_limen_adapter_applies_capture_after_fake_valve_overwrite(self):
        valve = self.root / "valve"
        valve.mkdir()
        fixture = r'''import json,os,subprocess,sys
from pathlib import Path
class Proton:
 def __init__(self,path): self.wineserver_bin="wineserver"
 def cleanup_legacy_dist(self): pass
 def do_steampipe_fixups(self): pass
 def missing_default_prefix(self): return False
class CompatData:
 def __init__(self,path): self.prefix_dir=path+"/pfx/"
class Session:
 def __init__(self): self.env=dict(os.environ); self.compat_config=set()
 def init_wine(self): pass
 def init_session(self,update):
  self.env["STEAM_FOSSILIZE_DUMP_PATH"]=os.environ["FIXTURE_STEAM_OUTPUT"]
  self.env["VK_LOADER_LAYERS_ENABLE"]="VK_LAYER_VALVE_steam_fossilize_arm64"
  self.env["VK_LOADER_LAYERS_ALLOW"]="*steam*"
 def run(self):
  script = "import os,json,pathlib; keys=('STEAM_FOSSILIZE_DUMP_PATH','VK_LOADER_LAYERS_ENABLE','VK_LOADER_LAYERS_DISABLE','VN_LIMEN_HOST_LANE','LIMEN_MSC_DEVICE_CAPTURE_DIR'); value={k:os.environ.get(k) for k in keys}; pathlib.Path(os.environ['FIXTURE_RESULT']).write_text(json.dumps(value)); p=pathlib.Path(value['STEAM_FOSSILIZE_DUMP_PATH']+'.fixture.foz'); p.parent.mkdir(parents=True,exist_ok=True); p.write_bytes(b'account-free boundary fixture, not Vulkan output')"
  return subprocess.call([sys.executable,"-c",script],env=self.env)
def setup_game_dir_drive(): pass
def setup_steam_dir_drive(): pass
'''
        (valve / "proton").write_text(fixture)
        tool = self.root / "tool"
        tool.mkdir()
        helper = (ROOT / "guest/runtime/limen-game-diagnostics").read_text()
        helper = (helper.replace("/mnt/mac/Shared/LimenSettings/msc-capture", str(self.output))
                  .replace("/mnt/mac/Shared/LimenLogs", str(self.share))
                  .replace("os.path.ismount(SHARE.parent)", "True"))
        (tool / "limen-game-diagnostics").write_text(helper)
        adapter = (ROOT / "guest/runtime/limen-proton-steam").read_text()
        (tool / "limen-proton-steam").write_text(adapter.replace(
            "/opt/limen/proton/proton", str(valve / "proton")))
        result_path = self.root / "effective-child.json"
        env = dict(self.env, PATH=os.environ["PATH"], HOME=str(self.root),
                   STEAM_COMPAT_DATA_PATH=str(self.root / "prefix"),
                   LIMEN_STEAM_TOOL_ROOT=str(tool),
                   FIXTURE_RESULT=str(result_path),
                   FIXTURE_STEAM_OUTPUT=str(self.root / "steam-managed/pipelines"))
        completed = subprocess.run(
            [sys.executable, "-I", str(tool / "limen-proton-steam"), "run", "/fixture-game.exe"],
            env=env, capture_output=True, text=True)
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        effective = json.loads(result_path.read_text())
        prefix = Path(effective["STEAM_FOSSILIZE_DUMP_PATH"])
        self.assertTrue(prefix.is_relative_to(self.share / "msc-capture/future-warframe-01/230410"))
        self.assertTrue(prefix.with_name(prefix.name + ".fixture.foz").is_file())
        self.assertFalse((self.root / "steam-managed").exists())
        self.assertEqual(effective["VK_LOADER_LAYERS_ENABLE"],
                         "VK_LAYER_LIMEN_msc_device_capture,VK_LAYER_VALVE_steam_fossilize_1")
        self.assertEqual(effective["VN_LIMEN_HOST_LANE"], "kosmickrisp")
        self.assertIn("LIMEN_MSC_GAME_CAPTURE:", completed.stderr)


if __name__ == "__main__":
    unittest.main()
