"""Execute both exact cleanup hunks with poisoned freed memory, including controls."""
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


class WinedmoCleanupTests(unittest.TestCase):
    def test_wow64_destroy_passes_the_native_destroy_layout(self):
        compiler = shutil.which('clang')
        if not compiler:
            self.skipTest('clang required')
        patch = (Path(__file__).resolve().parents[2] /
                 'patches/proton/0021-upstream-winedmo-wow64-destroy-params.patch').read_text()
        # Native LP64 layout from the paired Wine unixlib.h. The outer WoW64
        # thunk converts its PTR32 fields before making this native call.
        source = r'''
#include <stdint.h>
#include <string.h>
struct handle { uint64_t value; };
struct demuxer_create_params {
    const char *url; void *context; struct handle demuxer;
    char mime_type[256]; uint32_t stream_count; int64_t duration;
};
struct demuxer_destroy_params { struct handle demuxer; void *context; };
static int destroy(void *arg) {
    struct demuxer_destroy_params *p = arg;
    if (p->demuxer.value != 0x12345678) return 1;
    p->context = (void *)(uintptr_t)0x76543210; return 0;
}
int main(void) {
    DECLARATION
    memset(&params, 0xa5, sizeof(params));
    params.demuxer.value = 0x12345678;
    return destroy(&params) || params.context != (void *)(uintptr_t)0x76543210;
}
'''
        with tempfile.TemporaryDirectory(prefix='winedmo-wow64-') as directory:
            root = Path(directory)
            for fixed, marker in ((False, '-'), (True, '+')):
                declaration = next(line[1:].strip() for line in patch.splitlines()
                                   if line.startswith(marker + '    struct demuxer_'))
                path = root / 'check.c'; path.write_text(source.replace('DECLARATION', declaration))
                binary = root / 'check'
                subprocess.run([compiler, '-Wall', '-Wextra', '-Werror', str(path), '-o', str(binary)], check=True)
                result = subprocess.run([str(binary)])
                with self.subTest(fixed=fixed):
                    self.assertEqual(result.returncode, 0 if fixed else 1)

    def test_both_cleanup_paths_release_filters_before_context(self):
        compiler = shutil.which('clang')
        if not compiler:
            self.skipTest('clang/AddressSanitizer required')
        patch = (Path(__file__).resolve().parents[2] /
                 'patches/proton/0020-winedmo-release-filters-before-context.patch').read_text()
        hunks = patch.split('\n@@ ')[1:]
        self.assertEqual(len(hunks), 2)
        declarations = r'''
#include <stdlib.h>
#define STATUS_SUCCESS 0
#define STATUS_UNSUCCESSFUL 1
#define TRACE(...) ((void)0)
struct context { void *pb; unsigned nb_streams; };
struct stream { void *filter; };
struct demuxer { struct context *ctx; struct stream *streams; void *stream_context; };
struct demuxer_destroy_params { void *context; };
static unsigned filters;
static void av_bsf_free(void **p) { ++filters; *p = NULL; }
static void avio_context_free(void **p) { *p = NULL; }
static void avformat_free_context(struct context *p) { free(p); }
static void mediaconv_demuxer_exit(void) {}
static struct demuxer *allocate(void) {
    struct demuxer *d = calloc(1, sizeof(*d));
    d->ctx = calloc(1, sizeof(*d->ctx)); d->ctx->nb_streams = 2;
    d->streams = calloc(2, sizeof(*d->streams)); return d;
}
'''
        with tempfile.TemporaryDirectory(prefix='winedmo-cleanup-') as directory:
            root = Path(directory)
            for number, hunk in enumerate(hunks):
                for fixed in (False, True):
                    body = '\n'.join(line[1:] for line in hunk.splitlines()[1:]
                                     if line.startswith(' ') or line.startswith('+' if fixed else '-'))
                    if number == 0:
                        function = ('static int cleanup(struct demuxer *demuxer) { int i; goto failed;\n' +
                                    body + '\nmediaconv_demuxer_exit(); return STATUS_UNSUCCESSFUL; }\n')
                    else:
                        function = ('static int cleanup(struct demuxer *demuxer) { int i;\n'
                                    'struct demuxer_destroy_params value = {0}, *params = &value;\n' +
                                    body + '\nreturn STATUS_SUCCESS; }\n')
                    source = root / 'check.c'
                    source.write_text(declarations + function +
                        '\nint main(void) { cleanup(allocate()); return filters != 2; }\n')
                    binary = root / 'check'
                    compiled = subprocess.run([compiler, '-O1', '-g', '-fsanitize=address', str(source), '-o', str(binary)],
                                              capture_output=True, text=True)
                    self.assertEqual(compiled.returncode, 0, compiled.stderr)
                    result = subprocess.run([str(binary)], capture_output=True, text=True)
                    with self.subTest(path=number, fixed=fixed):
                        if fixed:
                            self.assertEqual(result.returncode, 0, result.stderr)
                        else:
                            self.assertNotEqual(result.returncode, 0)
                            self.assertIn('heap-use-after-free', result.stderr)


if __name__ == '__main__':
    unittest.main()
