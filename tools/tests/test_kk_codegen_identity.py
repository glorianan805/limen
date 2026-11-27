import unittest
from kk_codegen_identity import identity, builder_identity


class CodegenIdentity(unittest.TestCase):
    def test_packed_draw_candidate_has_a_separate_build_identity(self):
        path = "patches/kosmickrisp/candidates/packed-msc-draw-record.patch"
        normal = builder_identity()
        candidate = builder_identity(packed_draw_candidate=True)
        self.assertNotIn(path, dict(normal["inputs"]))
        self.assertIn(path, dict(candidate["inputs"]))
        self.assertNotEqual(normal["codegen_identity"], candidate["codegen_identity"])

    def test_builder_passes_identity_to_c_and_objc(self):
        from pathlib import Path
        builder = (Path(__file__).resolve().parents[2] / 'scripts/build-kosmickrisp-host').read_text()
        for flags in ('CFLAGS', 'OBJCFLAGS'):
            self.assertIn(f'{flags}="${flags} -DLIMEN_KK_CODEGEN_ID=$codegen_identity"', builder)

    def test_source_disk_reuse_keeps_game_codegen_identity(self):
        import subprocess
        from pathlib import Path
        from kk_codegen_identity import codegen_bytes, METAL_SOURCE_DISK_REPLACEMENTS
        root = Path(__file__).resolve().parents[2]
        name = 'tools/limen_metal4_cache.h'
        before = subprocess.check_output(['git', 'show', 'dc5cf24879a:' + name], cwd=root)
        now = (root / name).read_bytes()
        self.assertEqual(codegen_bytes(name, before), codegen_bytes(name, now))
        for new, _ in METAL_SOURCE_DISK_REPLACEMENTS:
            new = new.replace(b'source-libraries-v1', b'source-libraries-v2')
            self.assertEqual(now.count(new), 1)
        self.assertNotEqual(codegen_bytes(name, before), codegen_bytes(name, now.replace(
            b'limen_metal4_source_disk_report(self);', b'limen_metal4_source_disk_report(other);')))
        current = builder_identity()
        inputs = {r['path']: (root/r['path']).read_bytes() for r in current['records']
                  if r['path'] != 'patches/kosmickrisp/0183-msc-long-vertex-ssbo-loops.patch'}
        classes = {r['path']: r['classification'] for r in current['records']}
        # Patch 0201 changes emitted MSL and starts a new cache namespace.
        expected = '955aed64428cc0b2ab7b2d2b273c74c52ce1e67028356c4bc0bf18323b2f9445'
        self.assertEqual(identity(current['mesa_revision'], current['converter_sha256'],
                                  inputs, classes)['codegen_identity'], expected)
        self.assertEqual(current['codegen_identity'], expected)
        self.assertEqual(classes['patches/kosmickrisp/0183-msc-long-vertex-ssbo-loops.patch'], 'shader-local')

    def test_diagnostics_stay_stable_but_codegen_context_and_metadata_are_bound(self):
        original = {"code.patch": b"Subject: x\n--- a/code.c\n+++ b/code.c\n@@ -1 +1 @@\n context log a\n-old();\n+new();\n", "log.patch": b"+log(1);"}
        changed = {**original, "log.patch": b"+log(2);"}
        a = identity("mesa", "converter", original, {"log.patch": "diagnostic"})
        b = identity("mesa", "converter", changed, {"log.patch": "diagnostic"})
        self.assertEqual(a["codegen_identity"], b["codegen_identity"])
        self.assertNotEqual(a["records"], b["records"])
        for old,new in ((b'Subject: x',b'Subject: y'),(b'context log a',b'context log b'),(b'@@ -1 +1 @@',b'@@ -10 +10 @@')):
            context={**original,'code.patch':original['code.patch'].replace(old,new)}
            self.assertNotEqual(a['codegen_identity'],identity('mesa','converter',context,{'log.patch':'diagnostic'})['codegen_identity'])
        changed["code.patch"] += b"+different();\n"
        self.assertNotEqual(a["codegen_identity"], identity("mesa", "converter", changed, {"log.patch": "diagnostic"})["codegen_identity"])

    def test_new_patch_converter_revision_format_are_bound(self):
        a = identity("mesa", "converter", {}, {})["codegen_identity"]
        for revision, converter, inputs in [("mesa2", "converter", {}), ("mesa", "converter2", {}), ("mesa", "converter", {"new.patch": b"+code"})]:
            self.assertNotEqual(a, identity(revision, converter, inputs, {})["codegen_identity"])

    def test_real_builder_classifies_every_input_and_context_only_0149_change(self):
        import re
        from pathlib import Path
        root = Path(__file__).resolve().parents[2]
        source = (root / "scripts/build-kosmickrisp-host").read_text()
        classes = dict(re.findall(r'^# codegen-class: (\S+) (\S+)$', source, re.M))
        result = builder_identity()
        self.assertGreater(len(result["records"]), 100)
        self.assertTrue(all(r["path"] in classes for r in result["records"]))
        from kk_codegen_identity import codegen_bytes
        import subprocess
        before = subprocess.check_output(["git", "show", "f4fbd87346f^:patches/kosmickrisp/0149-msc-pipeline-futures.patch"], cwd=root)
        now = (root / "patches/kosmickrisp/0149-msc-pipeline-futures.patch").read_bytes()
        name='patches/kosmickrisp/0149-msc-pipeline-futures.patch'
        self.assertEqual(codegen_bytes(name,before), codegen_bytes(name,now))
        self.assertEqual(codegen_bytes(name,now),codegen_bytes(name,now.replace(b'char line[320]',b'char line[321]')))
        self.assertNotEqual(codegen_bytes(name,now),codegen_bytes(name,now.replace(b'vk_graphics_state.h',b'other_state.h')))

    def test_metal_async_serializer_guard_keeps_cache_identity(self):
        import subprocess
        from pathlib import Path
        from kk_codegen_identity import codegen_bytes, METAL_ASYNC_SERIALIZER_GUARD
        root = Path(__file__).resolve().parents[2]
        name = 'tools/limen_metal4_cache.h'
        before = subprocess.check_output(["git", "show", "cf2b6783457:" + name], cwd=root)
        now = (root / name).read_bytes()
        self.assertEqual(now.count(METAL_ASYNC_SERIALIZER_GUARD), 1)
        self.assertEqual(codegen_bytes(name, before), codegen_bytes(name, now))
        edited = now.replace(b'tasks->asynchronous = NO;', b'tasks->asynchronous = YES;')
        self.assertNotEqual(codegen_bytes(name, before), codegen_bytes(name, edited))
        self.assertNotEqual(codegen_bytes(name, before), codegen_bytes(name, now.replace(b'limen_metal4_source_key', b'limen_metal4_other_key')))


    def test_metal_capture_hooks_keep_cache_identity(self):
        import re
        import subprocess
        from pathlib import Path
        from kk_codegen_identity import codegen_bytes, METAL_CAPTURE_HOOKS, builder_identity
        root = Path(__file__).resolve().parents[2]
        name = 'tools/limen_metal4_cache.h'
        before = subprocess.check_output(["git", "show", "cf2b6783457:" + name], cwd=root)
        now = (root / name).read_bytes()
        for hook, count in METAL_CAPTURE_HOOKS:
            self.assertEqual(now.count(hook), count, hook)
        self.assertEqual(codegen_bytes(name, before), codegen_bytes(name, now))
        # A hook moved, duplicated or dropped keeps every hook in the identity.
        self.assertNotEqual(codegen_bytes(name, before), codegen_bytes(name, now.replace(
            b'   limen_metal4_capture_binary(cache, desc);\n', b'', 1)))
        self.assertNotEqual(codegen_bytes(name, before), codegen_bytes(name, now + METAL_CAPTURE_HOOKS[1][0]))
        records = {r['path']: r for r in builder_identity()['records']}
        self.assertEqual(records['tools/limen_metal4_capture.h']['classification'], 'diagnostic')
        builder = (root / 'scripts/build-kosmickrisp-host').read_text()
        pinned = re.search(r'^metal_capture_header_sha256=(\w+)$', builder, re.M)[1]
        self.assertEqual(pinned, records['tools/limen_metal4_capture.h']['sha256'])
        self.assertIn('bridge/limen_metal4_capture.h"', builder)


if __name__ == "__main__":
    unittest.main()
