#!/usr/bin/env python3
"""Acceptance checks for GPL compiler-free joins; no GPU or compiler execution.

Assisted-by: LLM.
"""
import copy
import unittest

from bench_msc_gpl_link import acceptance_result, parse_links


ARCHIVE_HIT = "LIMEN_METAL_CACHE:kind=render:archive-hit=1:pipeline-compile-required=0\n"
RENDER_COMPILE = "LIMEN_METAL_CACHE:kind=render:archive-hit=0:pipeline-compile-required=1\n"
PREPARED = "LIMEN_GPL:executable=1:prepared-reuse=1:body-source-requests=0\n"


def link(body):
    return parse_links("MSC_VERTEX_GPL_LINK_BEGIN repeat=0\n" + body +
                       "MSC_VERTEX_GPL_LINK_END repeat=0 result=0 ns=1234\n")[0]


def row(phase, body=ARCHIVE_HIT):
    parsed = link(body)
    return dict(mode="msc", repetition=1, phase=phase, creation_complete=True,
                links=[parsed], no_link_compilation=parsed["no_compilation"])


class LinkAcceptanceTest(unittest.TestCase):
    def test_cold_backend_request_is_failure_despite_no_source_requests(self):
        parsed = link(RENDER_COMPILE)
        self.assertEqual(parsed["source_requests"], 0)
        self.assertTrue(parsed["compilation_path_observed"])
        self.assertFalse(parsed["no_compilation"])
        self.assertFalse(acceptance_result([row("cold", RENDER_COMPILE), row("warm")], 1, True)["passed"])

    def test_archive_and_prepared_reuse_are_observed(self):
        for body in (ARCHIVE_HIT, PREPARED):
            with self.subTest(body=body):
                self.assertTrue(link(body)["no_compilation"])

    def test_missing_compilation_logging_cannot_pass(self):
        parsed = link("LIMEN_KK_MSC linked-stages=2 dxil-converts=0 source-compiles=0\n")
        self.assertFalse(parsed["compilation_path_observed"])
        self.assertFalse(parsed["no_compilation"])

    def test_source_stage_and_binary_requests_fail_even_on_render_hit(self):
        requests = (
            "LIMEN_METAL_SOURCE_REQUEST:phase=begin:worker=1\n",
            "LIMEN_KK_MSC_CACHE kind=air result=miss\n",
            "LIMEN_KK_MSC_CACHE kind=dxil result=miss\n",
            "LIMEN_METAL_CACHE:kind=binary-function:archive-hit=0:binary-compile-required=1\n",
        )
        for request in requests:
            with self.subTest(request=request):
                self.assertFalse(link(ARCHIVE_HIT + request)["no_compilation"])

    def test_cold_and_warm_matrix_must_be_complete_and_unique(self):
        cold, warm = row("cold"), row("warm")
        for rows in ([cold], [warm], [warm, warm], [cold, warm, warm]):
            with self.subTest(phases=[r["phase"] for r in rows]):
                self.assertFalse(acceptance_result(rows, 1, True)["passed"])
        self.assertTrue(acceptance_result([cold, warm], 1, True)["passed"])

    def test_combined_library_is_never_the_separate_library_gate(self):
        result = acceptance_result([row("cold", PREPARED), row("warm", PREPARED)], 1, False)
        self.assertTrue(result["matrix_complete"])
        self.assertFalse(result["passed"])

    def test_failed_creation_cannot_pass(self):
        cold = copy.deepcopy(row("cold"))
        cold["creation_complete"] = False
        cold["no_link_compilation"] = False
        self.assertFalse(acceptance_result([cold, row("warm")], 1, True)["passed"])


if __name__ == "__main__":
    unittest.main()
