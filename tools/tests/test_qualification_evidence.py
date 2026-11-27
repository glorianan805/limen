from pathlib import Path
import json
import sys
import tempfile
import unittest
from unittest import mock

TOOLS = Path(__file__).resolve().parents[1]
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

from qualification_evidence import (  # noqa: E402
    build_game_evidence,
    build_validation_evidence,
    capability_report,
    fsck_evidence,
    input_stage_evidence,
    interaction_trace_summary,
)


class QualificationEvidenceAdapterTests(unittest.TestCase):
    @staticmethod
    def game_state(backend: str = "dxmt") -> dict[str, object]:
        return {
            "launcher_backend": backend,
            "configuration_hash": "a" * 64,
            "backend_resolution": {
                "graphics_profile": backend,
                "host_artifacts": {},
                "guest_artifacts": {},
            },
            "resolved_configuration": {
                "backend": backend,
                "display": {
                    "width": 1280,
                    "height": 720,
                    "retina_scale": "retina",
                    "fullscreen": False,
                    "refresh_hz": 60,
                    "resize_policy": "fixed",
                },
                "execution": {"drawable_count": 3},
                "fex_cache_mode": "disabled",
            },
        }

    @staticmethod
    def clean_fsck(directory: str) -> Path:
        path = Path(directory) / "fsck.log"
        from ext4_image import VERDICT_CONTRACT
        path.write_text("\n".join(VERDICT_CONTRACT["passes"]) +
                        "\nfixture: 12/8192 files (0.0% non-contiguous), 6970/32768 blocks\n")
        path.with_suffix(".log.verdict.json").write_text(json.dumps({"clean": True, "raw_exit_status": 0}))
        return path

    @staticmethod
    def gameplay_trace(directory: str, sustained_ms: int = 12_000) -> Path:
        path = Path(directory) / "trace.jsonl"
        actions = [
            (
                "wait-visual-state",
                {
                    "checkpoint": "configuration",
                    "sha256": "a" * 64,
                    "qualification_role": "configuration-completed",
                },
            ),
            (
                "wait-visual-state",
                {
                    "checkpoint": "gameplay",
                    "sha256": "b" * 64,
                    "qualification_role": "gameplay-scene",
                },
            ),
            ("key-press", {}),
            ("key-release", {}),
            (
                "wait-visual-transition",
                {
                    "checkpoint": "gameplay",
                    "changed_milli": 120,
                    "qualification_role": "gameplay-input-response",
                },
            ),
            (
                "observe-visual-activity",
                {
                    "duration_ms": sustained_ms,
                    "observed_ms": sustained_ms,
                    "samples": 20,
                    "active_samples": 10,
                },
            ),
            (
                "wait-visual-state",
                {
                    "checkpoint": "sustained-gameplay",
                    "sha256": "c" * 64,
                    "qualification_role": "rendering-correct",
                },
            ),
        ]
        records = []
        for sequence, (action, detail) in enumerate(actions):
            records.append(
                {
                    "sequence": sequence,
                    "action": action,
                    "status": "started",
                    "detail": {},
                }
            )
            records.append(
                {
                    "sequence": sequence,
                    "action": action,
                    "status": "completed",
                    "detail": detail,
                }
            )
        path.write_text("\n".join(json.dumps(record) for record in records) + "\n")
        return path

    @staticmethod
    def ksl_guest(extra: str = "") -> str:
        return "\n".join(
            [
                "LIMEN_GRAPHICS_PROFILE:dxmt",
                "LIMEN_PROTON_DXMT_SHA256:" + "b" * 64,
                "LIMEN_PROTON_WORKLOAD_ABI:x86_64",
                "LIMEN_PROTON_LAUNCH:/game.exe",
                extra,
                "LIMEN_PROTON_GAME_CONTROLLED_SHUTDOWN",
                "LIMEN_PROTON_STALL_X11_TREE_BEGIN",
                '  0x100001 "KSl Beta": ("steam_app_480" "steam_app_480")  1280x720+0+0  +0+0',
                "LIMEN_PROTON_STALL_X11_TREE_END",
                "LIMEN_PROTON_GAME_FAILED:125",
                "LIMEN_RUNTIME_ROOT_READONLY",
                "completion: control protocol completed and guest powered off",
            ]
        )

    def test_hashes_exact_capability_payload(self):
        text = 'prefix\nLIMEN_CAPABILITIES_REPORT:{"runtime_bundle":"runtime-a"}\n'
        report = capability_report(text)
        self.assertIsNotNone(report)
        document, digest = report
        self.assertEqual(document["runtime_bundle"], "runtime-a")
        self.assertEqual(len(digest), 64)

    def test_input_stages_combine_native_trace_and_visual_transition(self):
        host = "\n".join(
            [
                "LIMEN_INPUT_STAGE:appkit-accepted:event=KeyDown:key_code=36",
                "LIMEN_INPUT_STAGE:limen-translated:events=1",
                "LIMEN_INPUT_STAGE:virtio-input-queued:device=Limen Keyboard",
                "LIMEN_INPUT_STAGE:virtio-input-delivered:device=Limen Keyboard:type=1:code=28:value=1",
            ]
        )
        with tempfile.TemporaryDirectory() as temporary:
            trace = Path(temporary) / "trace.jsonl"
            trace.write_text(
                '{"sequence":0,"action":"capture","status":"started"}\n'
                '{"sequence":0,"action":"capture","status":"completed","detail":{"checkpoint":"before","sha256":"' + "a" * 64 + '"}}\n'
                '{"sequence":1,"action":"key-press","status":"started"}\n'
                '{"sequence":1,"action":"key-press","status":"completed"}\n'
                '{"sequence":2,"action":"wait-visual-transition","status":"started"}\n'
                '{"sequence":2,"action":"wait-visual-transition","status":"completed","detail":{"checkpoint":"before","changed_milli":250}}\n'
            )
            summary = interaction_trace_summary(trace)
            stages = input_stage_evidence(host, trace)
        self.assertEqual(summary["attempted"], 3)
        self.assertEqual(summary["completed"], 3)
        self.assertEqual(
            stages,
            [
                "app-kit-accepted",
                "application-state-changed",
                "guest-consumed",
                "host-event-generated",
                "limen-translated",
                "virtio-input-queued",
            ],
        )

    def test_visual_transition_before_input_does_not_claim_application_response(self):
        with tempfile.TemporaryDirectory() as temporary:
            trace = Path(temporary) / "trace.jsonl"
            trace.write_text(
                '{"sequence":-1,"action":"wait-game-launch","status":"started"}\n'
                '{"sequence":-1,"action":"wait-game-launch","status":"completed"}\n'
                '{"sequence":0,"action":"capture","status":"started"}\n'
                '{"sequence":0,"action":"capture","status":"completed","detail":{"checkpoint":"launch","sha256":"' + "a" * 64 + '"}}\n'
                '{"sequence":1,"action":"wait-visual-transition","status":"started"}\n'
                '{"sequence":1,"action":"wait-visual-transition","status":"completed","detail":{"checkpoint":"launch","changed_milli":500}}\n'
                '{"sequence":2,"action":"pointer-click","status":"started"}\n'
                '{"sequence":2,"action":"pointer-click","status":"completed"}\n'
            )
            summary = interaction_trace_summary(trace)
        self.assertEqual(summary["attempted"], 3)
        self.assertEqual(summary["completed"], 3)
        self.assertFalse(summary["application_state_changed"])

    def test_trace_collects_multiple_roles_from_one_semantic_visual_checkpoint(self):
        with tempfile.TemporaryDirectory() as temporary:
            trace = Path(temporary) / "trace.jsonl"
            trace.write_text(
                '{"sequence":0,"action":"wait-visual-state","status":"started"}\n'
                '{"sequence":0,"action":"wait-visual-state","status":"completed","detail":'
                '{"checkpoint":"gameplay","sha256":"' + "a" * 64 + '",'
                '"qualification_roles":["gameplay-scene","rendering-correct"]}}\n'
            )
            summary = interaction_trace_summary(trace)
        self.assertEqual(
            summary["qualification_roles"],
            ["gameplay-scene", "rendering-correct"],
        )

    def test_guest_cursor_feedback_proves_guest_input_consumption_without_app_transition(self):
        host = "\n".join(
            [
                "LIMEN_INPUT_STAGE:appkit-accepted:event=NSEventType(5)",
                "LIMEN_INPUT_STAGE:limen-translated:events=1",
                "LIMEN_INPUT_STAGE:virtio-input-queued:device=Limen Relative Pointer",
            ]
        )
        with tempfile.TemporaryDirectory() as temporary:
            trace = Path(temporary) / "trace.jsonl"
            trace.write_text(
                '{"sequence":0,"action":"pointer-move-guest","status":"started"}\n'
                '{"sequence":0,"action":"pointer-move-guest","status":"completed","detail":{"cursor_x":733,"cursor_y":548,"guest_cursor_feedback":true}}\n'
            )
            stages = input_stage_evidence(host, trace)
        self.assertIn("host-event-generated", stages)
        self.assertIn("guest-consumed", stages)
        self.assertNotIn("application-state-changed", stages)

    def test_appkit_housekeeping_event_is_not_input_evidence(self):
        host = "LIMEN_INPUT_STAGE:appkit-accepted:event=NSEventType(13)"
        self.assertEqual(input_stage_evidence(host), [])

    def test_incidental_native_events_do_not_count_without_scripted_input(self):
        host = "\n".join(
            [
                "LIMEN_INPUT_STAGE:appkit-accepted:event=NSEventType(12):key_code=59",
                "LIMEN_INPUT_STAGE:limen-translated:events=1",
                "LIMEN_INPUT_STAGE:virtio-input-queued:device=Limen Keyboard",
            ]
        )
        with tempfile.TemporaryDirectory() as temporary:
            trace = Path(temporary) / "trace.jsonl"
            trace.write_text(
                '{"sequence":0,"action":"capture","status":"started"}\n'
                '{"sequence":0,"action":"capture","status":"completed","detail":{"checkpoint":"launch","sha256":"' + "a" * 64 + '"}}\n'
            )
            self.assertEqual(input_stage_evidence(host, trace), [])

    def test_fsck_failure_is_not_reported_as_clean(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "fsck.log"
            path.write_text("e2fsck 1.47\nUNEXPECTED INCONSISTENCY; RUN fsck MANUALLY.\n")
            self.assertEqual(fsck_evidence(path)["result"], "failed")
            self.clean_fsck(temporary)
            self.assertEqual(fsck_evidence(path)["result"], "passed")

    def test_legacy_window_evidence_preserves_bitness_and_synthetic_scope(self):
        with tempfile.TemporaryDirectory() as temporary:
            fsck = self.clean_fsck(temporary)
            metadata = {
                "backend": "wined3d-gl",
                "graphics_profile": "wined3d-gl",
                "guest_runtime_variant": "baseline",
                "workload_api": "d3d9",
                "workload_abi": "x86_64",
                "helper_bitness": ["x86"],
                "installer_bitness": ["x86"],
                "legacy_fixture": True,
                "mode": "window",
                "configuration_id": "sha256-" + "c" * 64,
                "artifacts": {
                    "build/runtime/legacy-compat/d3d9-window-x86_64.exe": "d" * 64,
                },
                "display_width": 1280,
                "display_height": 720,
                "display_scale_milli": 2000,
                "fex_cache_mode": "disabled",
                "drawable_count": 3,
                "window_benchmark": False,
            }
            guest = "\n".join(
                [
                    "LIMEN_GRAPHICS_PROFILE:wined3d-gl",
                    "LIMEN_PROTON_LAUNCH:/opt/limen/workloads/d3d9-window-x86_64.exe",
                    "LIMEN_D3D9_CREATE_DEVICE_BEGIN",
                    "LIMEN_D3D9_WINDOW_OK:frames=180 keys=1 resizes=2 arch=x86-64 texture=green",
                    "LIMEN_MIXED_BITNESS_OK:parent=x86-64 child=x86",
                    "LIMEN_INSTALLER_PATTERN_OK:bootstrap=x86-64 helper=x86 child_window=1",
                    "LIMEN_PROTON_LEGACY_OK",
                    "LIMEN_RUNTIME_ROOT_READONLY",
                    "completion: workload completed and guest powered off",
                ]
            )
            evidence = build_validation_evidence(
                metadata=metadata,
                guest_text=guest,
                host_text="",
                fsck_path=fsck,
                cache_label="warm",
                status=0,
            )
        self.assertEqual(evidence["api"], "d3d9")
        self.assertEqual(evidence["main_bitness"], "x86-64")
        self.assertEqual(evidence["helper_bitness"], ["x86"])
        self.assertEqual(evidence["installer_bitness"], ["x86"])
        self.assertEqual(evidence["scope"], "window-smoke")
        self.assertEqual(evidence["level"], "smoke-tested")
        self.assertTrue(evidence["rendering_correct"])
        self.assertTrue(evidence["lifecycle"]["window_mapped"])
        self.assertTrue(evidence["lifecycle"]["restart_completed"])
        self.assertIn("resize-fullscreen", evidence["compatibility"])
        self.assertIn("installers-helpers", evidence["compatibility"])
        # The fixture's Win32 SendInput check is application-local synthetic
        # input. Do not mislabel it as the native host/AppKit/virtio chain.
        self.assertNotIn("input", evidence["compatibility"])
        self.assertEqual(evidence["input"]["stages"], [])
        self.assertNotEqual(evidence["level"], "gameplay-qualified")

    def test_failed_legacy_device_creation_stays_launchable_not_smoke_tested(self):
        with tempfile.TemporaryDirectory() as temporary:
            metadata = {
                "backend": "wined3d-gl",
                "graphics_profile": "wined3d-gl",
                "guest_runtime_variant": "baseline",
                "workload_api": "d3d10",
                "workload_abi": "x86_64",
                "helper_bitness": [],
                "installer_bitness": [],
                "legacy_fixture": True,
                "mode": "window",
                "configuration_id": "sha256-" + "e" * 64,
                "artifacts": {
                    "build/runtime/legacy-compat/d3d10-window-x86_64.exe": "f" * 64,
                },
                "display_width": 1280,
                "display_height": 720,
                "display_scale_milli": 2000,
                "fex_cache_mode": "disabled",
                "drawable_count": 3,
                "window_benchmark": False,
            }
            guest = "\n".join(
                [
                    "LIMEN_GRAPHICS_PROFILE:wined3d-gl",
                    "LIMEN_PROTON_LAUNCH:/opt/limen/workloads/d3d10-window-x86_64.exe",
                    "LIMEN_D3D10_CREATE_DEVICE_BEGIN",
                    "LIMEN_LEGACY_FAILED:d3d10:D3D10CreateDeviceAndSwapChain:0x80004005",
                    "LIMEN_PROTON_LEGACY_FAILED:1",
                    "LIMEN_RUNTIME_ROOT_READONLY",
                    "completion: workload completed and guest powered off",
                ]
            )
            evidence = build_validation_evidence(
                metadata=metadata,
                guest_text=guest,
                host_text="",
                fsck_path=self.clean_fsck(temporary),
                cache_label="cold",
                status=1,
            )
        self.assertEqual(evidence["api"], "d3d10")
        self.assertEqual(evidence["outcome"], "failed")
        self.assertEqual(evidence["level"], "launchable")
        self.assertEqual(evidence["scope"], "window-smoke")
        self.assertFalse(evidence["rendering_correct"])
        self.assertFalse(evidence["stable"])
        self.assertNotIn("rendering", evidence["compatibility"])
        self.assertEqual(evidence["shutdown"]["result"], "passed")
        self.assertTrue(evidence["shutdown"]["guest_powered_off"])
        self.assertTrue(evidence["lifecycle"]["controlled_exit"])

    def test_game_requested_actual_mismatch_is_failed_evidence(self):
        with tempfile.TemporaryDirectory() as temporary:
            evidence = build_game_evidence(
                state=self.game_state("dxmt"),
                title_id="game",
                game_build="build-a",
                api="d3d11",
                guest_text="\n".join(
                    [
                        "LIMEN_GRAPHICS_PROFILE:dxvk-moltenvk",
                        "LIMEN_PROTON_WORKLOAD_ABI:x86_64",
                        "completion: control protocol completed and guest powered off",
                        "LIMEN_RUNTIME_ROOT_READONLY",
                    ]
                ),
                host_text="",
                fsck_path=self.clean_fsck(temporary),
                status=0,
            )
        self.assertEqual(evidence["outcome"], "failed")
        self.assertEqual(evidence["requested_stack_id"], "dxmt")
        self.assertEqual(evidence["actual_stack_id"], "unknown")

    def test_clean_vm_shutdown_does_not_hide_game_failure_marker(self):
        host = "npt: loaded D3D11 library: /tmp/libdxmt-native.dylib"
        guest = "\n".join(
            [
                "LIMEN_GRAPHICS_PROFILE:dxmt",
                "LIMEN_PROTON_DXMT_SHA256:" + "b" * 64,
                "LIMEN_PROTON_WORKLOAD_ABI:x86_64",
                "LIMEN_PROTON_LAUNCH:/game.exe",
                "LIMEN_PROTON_GAME_FAILED:125",
                "LIMEN_RUNTIME_ROOT_READONLY",
                "completion: control protocol completed and guest powered off",
            ]
        )
        with tempfile.TemporaryDirectory() as temporary:
            evidence = build_game_evidence(
                state=self.game_state("dxmt"),
                title_id="game",
                game_build="build-a",
                api="d3d11",
                guest_text=guest,
                host_text=host,
                fsck_path=self.clean_fsck(temporary),
                status=0,
            )
        self.assertEqual(evidence["outcome"], "failed")
        self.assertEqual(evidence["shutdown"]["result"], "passed")

    def test_controlled_interaction_stop_does_not_turn_status_125_into_app_failure(self):
        host = "npt: loaded D3D11 library: /tmp/libdxmt-native.dylib"
        guest = "\n".join(
            [
                "LIMEN_GRAPHICS_PROFILE:dxmt",
                "LIMEN_PROTON_DXMT_SHA256:" + "b" * 64,
                "LIMEN_PROTON_WORKLOAD_ABI:x86_64",
                "LIMEN_PROTON_LAUNCH:/game.exe",
                "LIMEN_PROTON_GAME_CONTROLLED_SHUTDOWN",
                '  0x100001 "Game": ("steam_app_480" "steam_app_480")  640x480+0+0  +0+0',
                "LIMEN_PROTON_STALL_X11_TREE_BEGIN",
                '  0x100001 "Game": ("steam_app_480" "steam_app_480")  640x480+0+0  +0+0',
                "LIMEN_PROTON_STALL_X11_TREE_END",
                "LIMEN_PROTON_GAME_FAILED:125",
                "LIMEN_RUNTIME_ROOT_READONLY",
                "completion: control protocol completed and guest powered off",
            ]
        )
        with tempfile.TemporaryDirectory() as temporary:
            trace = Path(temporary) / "trace.jsonl"
            trace.write_text(
                '{"sequence":0,"action":"pointer-click","status":"started"}\n'
                '{"sequence":0,"action":"pointer-click","status":"completed"}\n'
            )
            evidence = build_game_evidence(
                state=self.game_state("dxmt"),
                title_id="game",
                game_build="build-a",
                api="d3d11",
                guest_text=guest,
                host_text=host,
                fsck_path=self.clean_fsck(temporary),
                status=0,
                interaction_trace=trace,
            )
        self.assertEqual(evidence["outcome"], "passed")
        self.assertTrue(evidence["lifecycle"]["window_mapped"])
        self.assertFalse(evidence["rendering_correct"])

    def test_clean_reuse_is_recorded_as_restart_only_after_successful_completion(self):
        host = "npt: loaded D3D11 library: /tmp/libdxmt-native.dylib"
        guest = "\n".join(
            [
                "LIMEN_GRAPHICS_PROFILE:dxmt",
                "LIMEN_PROTON_DXMT_SHA256:" + "b" * 64,
                "LIMEN_PROTON_WORKLOAD_ABI:x86_64",
                "LIMEN_PROTON_LAUNCH:/game.exe",
                "LIMEN_PROTON_GAME_CONTROLLED_SHUTDOWN",
                "LIMEN_RUNTIME_ROOT_READONLY",
                "completion: control protocol completed and guest powered off",
            ]
        )
        with tempfile.TemporaryDirectory() as temporary:
            trace = Path(temporary) / "trace.jsonl"
            trace.write_text(
                '{"sequence":0,"action":"pointer-click","status":"started"}\n'
                '{"sequence":0,"action":"pointer-click","status":"completed"}\n'
            )
            evidence = build_game_evidence(
                state=self.game_state("dxmt"),
                title_id="game",
                game_build="build-a",
                api="d3d11",
                guest_text=guest,
                host_text=host,
                fsck_path=self.clean_fsck(temporary),
                status=0,
                interaction_trace=trace,
                restarted_existing_state=True,
            )
        self.assertTrue(evidence["lifecycle"]["restart_completed"])

    def test_game_capture_does_not_infer_correct_rendering_or_gameplay(self):
        host = "\n".join(
            [
                'LIMEN_CAPABILITIES_REPORT:{"runtime_bundle":"runtime-a","backends":{"neptune-dxmt":{"implementation_version":"neptune-a"}}}',
                "npt: loaded D3D11 library: /tmp/libdxmt-native.dylib",
            ]
        )
        guest = "\n".join(
            [
                "LIMEN_GRAPHICS_PROFILE:dxmt",
                "LIMEN_PROTON_DXMT_SHA256:" + "b" * 64,
                "LIMEN_PROTON_WORKLOAD_ABI:x86_64",
                "LIMEN_PROTON_LAUNCH:/game.exe",
                "completion: control protocol completed and guest powered off",
                "LIMEN_RUNTIME_ROOT_READONLY",
            ]
        )
        with tempfile.TemporaryDirectory() as temporary:
            trace = Path(temporary) / "trace.jsonl"
            trace.write_text(
                '{"sequence":0,"action":"capture","status":"started"}\n'
                '{"sequence":0,"action":"capture","status":"completed","detail":{"checkpoint":"dialog","sha256":"' + "c" * 64 + '"}}\n'
            )
            evidence = build_game_evidence(
                state=self.game_state("dxmt"),
                title_id="game",
                game_build="build-a",
                api="d3d11",
                guest_text=guest,
                host_text=host,
                fsck_path=self.clean_fsck(temporary),
                status=0,
                interaction_trace=trace,
                scope="gameplay",
            )
        self.assertEqual(evidence["runtime_manifest_id"], "runtime-a")
        self.assertEqual(evidence["main_bitness"], "x86-64")
        self.assertFalse(evidence["rendering_correct"])
        self.assertFalse(evidence["stable"])
        self.assertEqual(evidence["level"], "launchable")
        self.assertTrue(evidence["shutdown"]["guest_powered_off"])

    def test_early_failed_game_run_is_storable_without_guest_abi_marker(self):
        state = self.game_state("dxmt")
        state["source_exe"] = "/tmp/game.exe"
        with tempfile.TemporaryDirectory() as temporary, mock.patch(
            "qualification_evidence._source_game_bitness", return_value="x86-64"
        ):
            evidence = build_game_evidence(
                state=state,
                title_id="game",
                game_build="build-a",
                api="d3d11",
                guest_text="",
                host_text="fatal runtime error",
                fsck_path=Path(temporary) / "missing-fsck.log",
                status=1,
            )
        self.assertEqual(evidence["main_bitness"], "x86-64")
        self.assertEqual(evidence["outcome"], "failed")
        self.assertEqual(evidence["level"], "buildable")
        self.assertFalse(evidence["lifecycle"]["process_started"])

    def test_gameplay_level_requires_explicit_gameplay_milestones(self):
        host = "\n".join(
            [
                'LIMEN_CAPABILITIES_REPORT:{"runtime_bundle":"runtime-a","backends":{"neptune-dxmt":{"implementation_version":"neptune-a"}}}',
                "npt: loaded D3D11 library: /tmp/libdxmt-native.dylib",
                "LIMEN_INPUT_STAGE:appkit-accepted:event=KeyDown:key_code=13",
                "LIMEN_INPUT_STAGE:limen-translated:events=1",
                "LIMEN_INPUT_STAGE:virtio-input-queued:device=Limen Keyboard",
                "LIMEN_INPUT_STAGE:virtio-input-delivered:device=Limen Keyboard:type=1:code=17:value=1",
            ]
        )
        guest = "\n".join(
            [
                "LIMEN_GRAPHICS_PROFILE:dxmt",
                "LIMEN_PROTON_DXMT_SHA256:" + "b" * 64,
                "LIMEN_PROTON_WORKLOAD_ABI:x86_64",
                "LIMEN_PROTON_LAUNCH:/game.exe",
                "completion: control protocol completed and guest powered off",
                "LIMEN_RUNTIME_ROOT_READONLY",
            ]
        )
        with tempfile.TemporaryDirectory() as temporary:
            trace = Path(temporary) / "trace.jsonl"
            trace.write_text(
                '{"sequence":0,"action":"capture","status":"started"}\n'
                '{"sequence":0,"action":"capture","status":"completed","detail":{"checkpoint":"before","sha256":"' + "a" * 64 + '"}}\n'
                '{"sequence":1,"action":"key-press","status":"started"}\n'
                '{"sequence":1,"action":"key-press","status":"completed"}\n'
                '{"sequence":2,"action":"wait-visual-transition","status":"started"}\n'
                '{"sequence":2,"action":"wait-visual-transition","status":"completed","detail":{"checkpoint":"before","changed_milli":250}}\n'
            )
            evidence = build_game_evidence(
                state=self.game_state("dxmt"),
                title_id="game",
                game_build="build-a",
                api="d3d11",
                guest_text=guest,
                host_text=host,
                fsck_path=self.clean_fsck(temporary),
                status=0,
                interaction_trace=trace,
                scope="gameplay",
                sustained_presentation_ms=90_000,
                known_rendering_correct=True,
                known_state_transition=True,
                known_gameplay_scene_reached=True,
            )
        self.assertEqual(evidence["level"], "gameplay-qualified")

    def test_verified_trace_roles_can_supply_gameplay_milestones(self):
        host = "\n".join(
            [
                'LIMEN_CAPABILITIES_REPORT:{"runtime_bundle":"runtime-a","backends":{"neptune-dxmt":{"implementation_version":"neptune-a"}}}',
                "npt: loaded D3D11 library: /tmp/libdxmt-native.dylib",
                "LIMEN_INPUT_STAGE:appkit-accepted:event=KeyDown:key_code=13",
                "LIMEN_INPUT_STAGE:limen-translated:events=1",
                "LIMEN_INPUT_STAGE:virtio-input-queued:device=Limen Keyboard",
                "LIMEN_INPUT_STAGE:virtio-input-delivered:device=Limen Keyboard:type=1:code=17:value=1",
            ]
        )
        with tempfile.TemporaryDirectory() as temporary:
            evidence = build_game_evidence(
                state=self.game_state("dxmt"),
                title_id="ksl-beta",
                game_build="build-a",
                api="d3d11",
                guest_text=self.ksl_guest(),
                host_text=host,
                fsck_path=self.clean_fsck(temporary),
                status=0,
                interaction_trace=self.gameplay_trace(temporary, 12_000),
                scope="gameplay",
            )
        self.assertEqual(evidence["level"], "gameplay-qualified")
        self.assertTrue(evidence["rendering_correct"])
        self.assertTrue(evidence["lifecycle"]["configuration_completed"])
        self.assertTrue(evidence["lifecycle"]["gameplay_scene_reached"])
        self.assertTrue(evidence["lifecycle"]["state_transition_observed"])
        self.assertGreaterEqual(
            evidence["lifecycle"]["sustained_presentation_ms"],
            10_000,
        )

    def test_gameplay_promotion_requires_at_least_ten_seconds_sustained_activity(self):
        host = "\n".join(
            [
                "npt: loaded D3D11 library: /tmp/libdxmt-native.dylib",
                "LIMEN_INPUT_STAGE:appkit-accepted:event=KeyDown:key_code=13",
                "LIMEN_INPUT_STAGE:limen-translated:events=1",
                "LIMEN_INPUT_STAGE:virtio-input-queued:device=Limen Keyboard",
            ]
        )
        with tempfile.TemporaryDirectory() as temporary:
            evidence = build_game_evidence(
                state=self.game_state("dxmt"),
                title_id="ksl-beta",
                game_build="build-a",
                api="d3d11",
                guest_text=self.ksl_guest(),
                host_text=host,
                fsck_path=self.clean_fsck(temporary),
                status=0,
                interaction_trace=self.gameplay_trace(temporary, 9_999),
                scope="gameplay",
            )
        self.assertNotEqual(evidence["level"], "gameplay-qualified")
        self.assertEqual(evidence["lifecycle"]["sustained_presentation_ms"], 9_999)

    def test_exact_ksl_mono_exception_needs_handler_and_liveness_evidence(self):
        host = "\n".join(
            [
                "npt: loaded D3D11 library: /tmp/libdxmt-native.dylib",
                "LIMEN_INPUT_STAGE:appkit-accepted:event=KeyDown:key_code=13",
                "LIMEN_INPUT_STAGE:limen-translated:events=1",
                "LIMEN_INPUT_STAGE:virtio-input-queued:device=Limen Keyboard",
            ]
        )
        handled = "\n".join(
            [
                "tid=569 comm=KSl Beta.exe",
                "trace:seh:dispatch_exception code=c0000005 (EXCEPTION_ACCESS_VIOLATION) flags=0 addr=0000000009D7E50C",
                "trace:seh:call_vectored_handlers calling handler at 00006FFFF917EB80 code=c0000005 flags=0",
                "trace:seh:call_vectored_handlers handler at 00006FFFF917EB80 returned ffffffff",
            ]
        )
        unproven = handled.replace("returned ffffffff", "returned 00000000")
        with tempfile.TemporaryDirectory() as temporary:
            fsck = self.clean_fsck(temporary)
            trace = self.gameplay_trace(temporary, 12_000)
            accepted = build_game_evidence(
                state=self.game_state("dxmt"),
                title_id="ksl-beta",
                game_build="build-a",
                api="d3d11",
                guest_text=self.ksl_guest(handled),
                host_text=host,
                fsck_path=fsck,
                status=0,
                interaction_trace=trace,
                scope="gameplay",
            )
            rejected = build_game_evidence(
                state=self.game_state("dxmt"),
                title_id="ksl-beta",
                game_build="build-a",
                api="d3d11",
                guest_text=self.ksl_guest(unproven),
                host_text=host,
                fsck_path=fsck,
                status=0,
                interaction_trace=trace,
                scope="gameplay",
            )
        self.assertEqual(accepted["outcome"], "passed")
        self.assertEqual(rejected["outcome"], "failed")
        self.assertNotEqual(rejected["level"], "gameplay-qualified")


if __name__ == "__main__":
    unittest.main()
