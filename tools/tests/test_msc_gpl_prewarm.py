#!/usr/bin/env python3
"""Fail-closed CPU controls for the C1 prewarm/pixel acceptance gate.

No Metal, converter, compiler subprocess or GPU work. Assisted-by: LLM.
"""
import copy
import json
import unittest

from check_msc_gpl_prewarm import (
    PHASES, REUSE, acceptance_result, analyze, phase_passed,
)

HIT = "LIMEN_METAL_CACHE:kind=render:archive-hit=1:pipeline-compile-required=0\n"
MISS = "LIMEN_METAL_CACHE:kind=render:archive-hit=0:pipeline-compile-required=1\n"
STAGE_HIT = "LIMEN_KK_MSC_CACHE kind=air result=hit key=abc\n" * 2
STAGE_MISS = ("LIMEN_KK_MSC_CACHE kind=air result=miss key=abc\n"
              "LIMEN_KK_MSC_CACHE kind=dxil result=miss key=def\n") * 2
NATIVE = "LIMEN_KK_MSC linked-stages=2 dxil-converts=0 source-compiles=0\n"
ARCHIVE = [dict(path="device/test.metalarc", bytes=1024, sha256="a" * 64),
           dict(path="device/test.metalarc.pipeline-keys.json", bytes=68, sha256="b" * 64)]


def transcript(phase="reuse", profile="valid", mode="msc"):
    cold = phase in ("prewarm", "changed-identity")
    stage = STAGE_MISS if cold else STAGE_HIT
    backend = MISS if cold or phase in ("archive-missing", "msl-reference") else HIT
    shader = NATIVE if mode == "msc" else "LIMEN_GPL:linked-bodies=2:body-source-requests=0\n"
    robust, null = int(profile == "range"), int(profile == "null")
    text = (
        "LIMEN_TEST_COLD_SOURCE:tag=nonce:class=MTLCompiler\n"
        f"MSC_VERTEX_PROFILE robustBufferAccess={robust} robustBufferAccess2={robust} "
        f"nullDescriptor={null} pipelineRobustness=0 graphicsPipelineLibrary=1 no_input=0\n")
    for part, flags in enumerate((1, 2, 4, 8)):
        text += f"MSC_VERTEX_GPL_LIBRARY_BEGIN part={part} flags={flags}\n"
        if part == 1:
            text += stage
        text += f"MSC_VERTEX_GPL_LIBRARY_END part={part} result=0 ns=100\n"
    text += ("MSC_VERTEX_GPL_LINK_BEGIN repeat=0\n" + backend + shader +
             "MSC_VERTEX_GPL_LINK_END repeat=0 result=0 ns=1234\n")
    result = dict(profile=profile, gpl=True, no_input=False, pixels_checked=1024,
                  channel_mismatches=0, robust_override_result=0,
                  enabled_features=dict(graphicsPipelineLibrary=1))
    if phase == "prewarm":
        result = dict(mode="create-only", output_verified=False, profile=profile,
                      gpl=True, separate_libraries=True, link_repeats=1)
    return result, text


def row(phase="reuse", profile="valid", mode=None, modify=None, code=0, loaded=True):
    mode = mode or ("msl" if phase == "msl-reference" else "msc")
    result, text = transcript(phase, profile, mode)
    if modify:
        result, text = modify(result, text)
    parsed = analyze(json.dumps(result), text, code, mode, profile, phase,
                     dict(verified=loaded), "nonce")
    parsed.update(
        pid=100 + PHASES.index(phase),
        archive_before=[] if phase in ("prewarm", "archive-missing", "msl-reference")
        else copy.deepcopy(ARCHIVE),
        archive_after=copy.deepcopy(ARCHIVE))
    return parsed


class PrewarmAcceptanceTest(unittest.TestCase):
    def test_complete_matrix_passes_without_claiming_game_or_fast_link(self):
        result = acceptance_result([row(p) for p in PHASES], ["valid"])
        self.assertTrue(result["passed"])
        self.assertTrue(result["output_verified"])
        self.assertFalse(result["game_acceptance"])
        self.assertFalse(result["fast_linking_qualified"])
        self.assertFalse(result["performance_qualified"])

    def test_each_native_reuse_requires_pixels_and_all_cache_layers(self):
        for phase in REUSE:
            with self.subTest(phase=phase):
                self.assertTrue(phase_passed(row(phase)))
                self.assertTrue(row(phase)["native_reuse"])

    def test_compile_outside_final_join_is_still_failure(self):
        for request in (
            "LIMEN_METAL_SOURCE_REQUEST:phase=begin:worker=1\n",
            "LIMEN_KK_MSC_CACHE kind=dxil result=miss key=x\n",
            "LIMEN_KK_MSC_CACHE kind=air result=miss key=x\n",
            "LIMEN_METAL_CACHE:kind=binary-function:archive-hit=0:binary-compile-required=1\n",
            MISS,
            "LIMEN_METAL_CACHE:kind=compute:archive-hit=0:pipeline-compile-required=1\n",
        ):
            for position in ("before", "after"):
                with self.subTest(request=request, position=position):
                    parsed = row(modify=lambda out, text: (
                        out, text.replace("MSC_VERTEX_GPL_LIBRARY_BEGIN part=0",
                                          request + "MSC_VERTEX_GPL_LIBRARY_BEGIN part=0")
                        if position == "before" else text + request))
                    self.assertTrue(parsed["complete"])
                    self.assertFalse(phase_passed(parsed))

    def test_initialization_is_counted_and_does_not_become_a_global_pass(self):
        initialization = ("LIMEN_METAL_SOURCE_REQUEST:phase=begin:worker=1\n"
                          "LIMEN_METAL_CACHE:kind=compute:archive-hit=1:pipeline-compile-required=0\n") * 24
        rows = [row(phase, modify=lambda out, text: (out, initialization + text))
                for phase in PHASES]
        for parsed in rows:
            self.assertEqual(parsed["requests"]["source"], 24)
            self.assertEqual(parsed["initialization_requests"]["source"], 24)
            self.assertEqual(parsed["pipeline_requests"]["source"], 0)
        result = acceptance_result(rows, ["valid"])
        self.assertTrue(result["passed"])
        self.assertFalse(result["whole_process_zero_compilation"])
        self.assertFalse(rows[1]["whole_process_reuse"])

    def test_missing_backend_logging_cannot_pass(self):
        parsed = row(modify=lambda out, text: (out, text.replace(HIT, "")))
        self.assertFalse(parsed["complete"])
        self.assertFalse(phase_passed(parsed))

    def test_missing_stage_hit_logging_cannot_pass(self):
        parsed = row(modify=lambda out, text: (out, text.replace(STAGE_HIT, "")))
        self.assertTrue(parsed["complete"])
        self.assertFalse(phase_passed(parsed))

    def test_msl_fallback_cannot_pass_native_reuse(self):
        parsed = row(modify=lambda out, text: (
            out, text + "LIMEN_KK_SHADER_COMPILER path=msl reason=fallback\n"))
        self.assertFalse(phase_passed(parsed))

    def test_combined_library_cannot_replace_four_separate_parts(self):
        parsed = row(modify=lambda out, text: (
            out, text.replace("part=0 flags=1", "part=0 flags=15")))
        self.assertFalse(phase_passed(parsed))

    def test_duplicate_or_incomplete_link_markers_fail(self):
        for extra in (
            "MSC_VERTEX_GPL_LINK_BEGIN repeat=1\n",
            "MSC_VERTEX_GPL_LINK_END repeat=1 result=0 ns=1\n",
        ):
            self.assertFalse(phase_passed(row(modify=lambda out, text: (out, text + extra))))
        parsed = row(modify=lambda out, text: (out, text.replace(
            "MSC_VERTEX_GPL_LINK_END repeat=0", "MSC_VERTEX_GPL_LINK_END repeat=1")))
        self.assertFalse(phase_passed(parsed))

    def test_wrong_or_duplicate_device_profile_cannot_pass(self):
        for modify in (
            lambda out, text: (out, text.replace("nullDescriptor=0", "nullDescriptor=1")),
            lambda out, text: (out, text + text.splitlines()[1] + "\n"),
        ):
            self.assertFalse(phase_passed(row(modify=modify)))
        self.assertTrue(phase_passed(row(profile="range")))
        self.assertTrue(phase_passed(row(profile="null")))

    def test_creation_or_record_only_is_not_pixel_validation(self):
        for mode in ("create-only", "record-only"):
            parsed = row(modify=lambda out, text: (dict(out, mode=mode), text))
            self.assertFalse(parsed["output_verified"])
            self.assertFalse(phase_passed(parsed))

    def test_wrong_pixels_incomplete_pixels_and_missing_check_are_failures(self):
        for key, value in (("pixels_checked", 1000), ("channel_mismatches", 1),
                           ("robust_override_result", -1), ("no_input", True)):
            with self.subTest(key=key):
                parsed = row(modify=lambda out, text: (dict(out, **{key: value}), text))
                self.assertFalse(phase_passed(parsed))
        parsed = row(modify=lambda out, text: (
            {key: value for key, value in out.items() if key != "channel_mismatches"}, text))
        self.assertFalse(phase_passed(parsed))

    def test_process_failure_or_unverified_loader_fails(self):
        for code in (1, 77, "timeout"):
            self.assertFalse(phase_passed(row(code=code)))
        self.assertFalse(phase_passed(row(loaded=False)))

    def test_missing_nonce_proof_fails(self):
        parsed = row(modify=lambda out, text: (out, text.replace("tag=nonce:", "tag=other:")))
        self.assertFalse(phase_passed(parsed))

    def test_archive_metadata_alone_is_not_persisted_binary(self):
        parsed = row()
        parsed["archive_before"] = parsed["archive_before"][1:]
        self.assertFalse(phase_passed(parsed))
        parsed = row("prewarm")
        parsed["archive_after"] = []
        self.assertFalse(phase_passed(parsed))

    def test_missing_archive_control_must_recompile_backend_but_reuse_stages(self):
        self.assertTrue(phase_passed(row("archive-missing")))
        for change in (
            lambda out, text: (out, text.replace(MISS, HIT)),
            lambda out, text: (out, text.replace(STAGE_HIT, STAGE_MISS)),
        ):
            self.assertFalse(phase_passed(row("archive-missing", modify=change)))

    def test_changed_identity_control_must_miss_the_old_pair(self):
        self.assertTrue(phase_passed(row("changed-identity")))
        parsed = row("changed-identity", modify=lambda out, text: (out, text.replace(MISS, HIT)))
        self.assertFalse(phase_passed(parsed))

    def test_duplicate_missing_phase_or_reused_process_id_fails(self):
        good = [row(p) for p in PHASES]
        for rows in (good[:-1], good + [good[-1]], good[1:] + [good[1]]):
            self.assertFalse(acceptance_result(rows, ["valid"])["passed"])
        good[-1]["pid"] = good[0]["pid"]
        self.assertFalse(acceptance_result(good, ["valid"])["passed"])

    def test_bad_or_nonobject_json_fails_closed(self):
        _, text = transcript()
        for output in ("", "{", "[]", "null"):
            parsed = analyze(output, text, 0, "msc", "valid", "reuse",
                             dict(verified=True), "nonce")
            self.assertFalse(parsed["complete"])


if __name__ == "__main__":
    unittest.main()
