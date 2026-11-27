"""Run the pinned writer's flush branch against real buffered files and a clock.

Continuous arrivals never time out: the old branch leaves all bytes buffered.
The patched branch must publish each 15-second batch, retaining the idle flush.
"""
from pathlib import Path
import os
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
REVISION = '212991fc2c266bc0d59f4c4ce8f80f7126508d71'


class Vkd3dCacheFlushTests(unittest.TestCase):
    def test_candidate_staging_applies_and_verifies_patches_inside_limen(self):
        original = subprocess.check_output([
            'git', '-C', str(ROOT / 'build/upstream/proton/vkd3d-proton'),
            'show', REVISION + ':libs/vkd3d/cache.c'], text=True)
        builder = (ROOT / 'scripts/build-vkd3d-proton-candidate').read_text()
        stage = builder[builder.index('rsync -a --exclude=.git'):builder.index('mkdir -p "$build_dir"')]
        with tempfile.TemporaryDirectory(dir=ROOT / 'build') as temporary:
            base = Path(temporary)
            source = base / 'source/libs/vkd3d/cache.c'
            source.parent.mkdir(parents=True)
            source.write_text(original)
            destination = base / 'staged'
            destination.mkdir()
            environment = dict(os.environ, source_dir=str(base / 'source'), stage_source=str(destination),
                               checkpoint_patch=str(ROOT / 'patches/proton/0013-vkd3d-time-bound-cache-flush.patch'),
                               overlap_patch='')
            subprocess.run(['sh', '-ec', stage], env=environment, check=True)
            self.assertNotEqual((destination / 'libs/vkd3d/cache.c').read_text(), original)
            scope = subprocess.check_output(['git', '-C', str(destination), 'rev-parse',
                                             '--show-toplevel'], text=True).strip()
            self.assertEqual(Path(scope).resolve(), destination.resolve())

    def test_continuous_work_and_idle_flush_before_after(self):
        original = subprocess.check_output([
            'git', '-C', str(ROOT / 'build/upstream/proton/vkd3d-proton'),
            'show', REVISION + ':libs/vkd3d/cache.c'], text=True)
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            source = directory / 'libs/vkd3d/cache.c'
            source.parent.mkdir(parents=True)
            source.write_text(original)
            subprocess.run(['git', 'apply', str(ROOT / 'patches/proton/0013-vkd3d-time-bound-cache-flush.patch')],
                           cwd=directory, check=True)
            for phase, text, expected in [('before', original, 1), ('after', source.read_text(), 0)]:
                start = text.index('        if (rc > 0', text.index('vkd3d_pipeline_library_disk_thread_main('))
                branch = text[start:text.index('        else if (rc < 0)', start)]
                prelude = r'''
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/stat.h>
#define INFO(...) ((void)0)
static uint64_t now;
static uint64_t vkd3d_get_current_time_ns(void) { return now; }
int main(void) {
 FILE *file = tmpfile(); if (!file) return 9;
 char buffer[8192]; setvbuf(file, buffer, _IOFBF, sizeof(buffer));
 struct { FILE *stream_archive_write_file; } storage = {file}, *cache = &storage;
 bool dirty = false; unsigned wakeup_counter = 0;
 uint64_t last_flush_ns = vkd3d_get_current_time_ns();
 for (int second=1; second<=31; second++) {
  now = (uint64_t)second * 1000000000ull;
  fputc('x', file); dirty=true; wakeup_counter++;
  int rc = second==31 ? 1 : 0;
'''
                control = r'''
  struct stat st; if (fstat(fileno(file), &st)) return 8;
  if (second < 15 && st.st_size != 0) return 2;
  if (second == 15 && st.st_size != 15) return 1;
  if (second == 29 && st.st_size != 15) return 3;
  if (second == 30 && st.st_size != 30) return 4;
  if (second == 31 && st.st_size != 31) return 5;
 }
 fclose(file); return 0;
}
'''
                code = directory / (phase + '.c')
                binary = directory / phase
                code.write_text(prelude + branch + control)
                subprocess.run(['cc', '-std=c11', '-D_POSIX_C_SOURCE=200809L', '-Wall', '-Wextra',
                                '-Wno-unused-variable', '-Wno-unused-but-set-variable', '-Werror',
                                str(code), '-o', str(binary)], check=True)
                self.assertEqual(subprocess.run([str(binary)], timeout=5).returncode, expected)
