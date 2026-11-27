"""Compare the generated OM binding encoder's bytes with its size function.

The patch carries full method context, so the regression runs without fetching
Mesa. The builder also supplies its actual patched source for an exact match.
No command-sized allocation is made: KEEP's original 32 GiB count is inspected
while the real extracted encoder writes into a fixed 1 KiB buffer.
"""
import argparse
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
PATCH = ROOT / "patches/neptune/0009-nullable-binding-command-sizing.patch"
HEADER = Path("src/virtio/neptune/neptune-protocol/npt_protocol_guest_id3d11devicecontext.h")
METHOD = "ID3D11DeviceContext_OMSetRenderTargetsAndUnorderedAccessViews"
SOURCE_DIR = None


def patch_source(added):
    hunk = PATCH.read_text().split("@@", 2)[2].splitlines()[1:]
    return "\n".join(line[1:] for line in hunk if line.startswith((" ", "+" if added else "-")))


def function(source, name):
    start = source.index(name + "(")
    brace = source.index("{", start)
    depth = 1
    end = brace + 1
    while depth:
        depth += (source[end] == "{") - (source[end] == "}")
        end += 1
    result_type = "size_t" if name.startswith("npt_sizeof_") else "void"
    return "static " + result_type + "\n" + source[start:end] + "\n"


PRELUDE = r'''
#include <stdint.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>
#include <assert.h>
typedef uint32_t UINT;
typedef void ID3D11RenderTargetView;
typedef void ID3D11DepthStencilView;
typedef void ID3D11UnorderedAccessView;
typedef uint64_t npt_object_id;
struct npt_command_header {uint32_t cmd_type,cmd_flags; uint64_t object_id; uint32_t cmd_size,reserved;};
_Static_assert(sizeof(struct npt_command_header)==24, "wire-v1 header");
struct npt_cs_encoder {unsigned char bytes[1024];size_t used;};
static void npt_cs_encoder_write(struct npt_cs_encoder *e,size_t wire,const void *p,size_t bytes) {
    assert(bytes<=wire && wire<=sizeof(e->bytes)-e->used);
    memcpy(e->bytes+e->used,p,bytes);e->used+=wire;
}
static size_t npt_sizeof_UINT(const UINT *p,int m) {(void)p;(void)m;return 4;}
static size_t npt_sizeof_array_count(uint64_t n) {(void)n;return 8;}
static size_t npt_sizeof_UINT_array(const UINT *p,uint32_t n) {(void)p;return (size_t)n*4;}
static void npt_encode_UINT(struct npt_cs_encoder *e,const UINT *p) {npt_cs_encoder_write(e,4,p,4);}
static void npt_encode_array_count(struct npt_cs_encoder *e,uint64_t n) {npt_cs_encoder_write(e,8,&n,8);}
static void npt_encode_com_handle(struct npt_cs_encoder *e,uint64_t n) {npt_cs_encoder_write(e,8,&n,8);}
static uint64_t npt_object_get_id(const void *p) {return (uintptr_t)p;}
static void npt_encode_UINT_array(struct npt_cs_encoder *e,const UINT *p,uint32_t n) {npt_cs_encoder_write(e,(size_t)n*4,p,(size_t)n*4);}
#define NPT_CMD_TYPE(a,b,c) 0xff004c1bu
'''
MAIN = r'''
int main(void) {
    void *views[3]={(void*)1,(void*)2,(void*)3}; UINT counts[3]={4,5,6};
    struct {const char *name;UINT rtvs,uavs;int rptr,uptr,counts;size_t expected;} cases[]={
        {"zero",0,0,0,0,0,68}, {"normal",2,3,1,1,1,120},
        {"null-normal",8,8,0,0,0,68}, {"nonnull-empty",0,0,1,1,1,68},
        {"keep-rtv",UINT32_MAX,0,0,0,0,68},
        {"keep-uav",0,UINT32_MAX,0,0,0,68},
        {"keep-both",UINT32_MAX,UINT32_MAX,0,0,0,68},
        {"keep-rtv-bind-uav",UINT32_MAX,2,0,1,1,92},
        {"bind-rtv-keep-uav",2,UINT32_MAX,1,0,0,84}
    };
    int failures=0;
    for(size_t i=0;i<sizeof(cases)/sizeof(*cases);i++) {
        struct npt_cs_encoder e={0};
        void **r=cases[i].rptr?views:NULL, **u=cases[i].uptr?views:NULL;
        const UINT *c=cases[i].counts?counts:NULL;
        size_t size=SIZE_FN(cases[i].rtvs,r,NULL,0,cases[i].uavs,u,c);
        ENCODE_FN(&e,0,17,cases[i].rtvs,r,NULL,0,cases[i].uavs,u,c);
        struct npt_command_header h;memcpy(&h,e.bytes,sizeof(h));
        assert(e.used==cases[i].expected);
        printf("%s sizeof=%zu encoded=%zu header=%u\n",cases[i].name,size,e.used,h.cmd_size);
        if(size!=e.used || h.cmd_size!=e.used || h.cmd_type!=0xff004c1bu) failures++;
    }
    return failures?1:0;
}
'''


class NullableCommandSizeTests(unittest.TestCase):
    def compile_and_run(self, source):
        compiler = shutil.which("cc")
        if not compiler:
            self.skipTest("a native C compiler is required")
        code = PRELUDE + function(source, "npt_sizeof_" + METHOD)
        code += function(source, "npt_encode_" + METHOD)
        code += MAIN.replace("SIZE_FN", "npt_sizeof_" + METHOD).replace("ENCODE_FN", "npt_encode_" + METHOD)
        with tempfile.TemporaryDirectory() as temporary:
            c_file = Path(temporary) / "size.c"
            binary = Path(temporary) / "size"
            c_file.write_text(code)
            subprocess.run([compiler, "-std=c11", "-Wall", "-Wextra", "-Werror",
                            "-Wno-unused-parameter", str(c_file), "-o", str(binary)], check=True)
            return subprocess.run([str(binary)], capture_output=True, text=True, timeout=5)

    def test_original_encoder_exposes_keep_size_and_header_overflow(self):
        result = self.compile_and_run(patch_source(False))
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("keep-rtv sizeof=34359738428 encoded=68 header=60", result.stdout)
        self.assertIn("normal sizeof=120 encoded=120 header=120", result.stdout)

    def test_backport_sizes_match_actual_encoded_bytes(self):
        result = self.compile_and_run(patch_source(True))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(len(result.stdout.splitlines()), 9)

    def test_actual_build_source_matches_backported_methods(self):
        if SOURCE_DIR is None:
            self.skipTest("builder --source-dir checks the actual pinned worktree")
        actual = (SOURCE_DIR / HEADER).read_text()
        for prefix in ("npt_sizeof_", "npt_encode_"):
            self.assertEqual(function(actual, prefix + METHOD), function(patch_source(True), prefix + METHOD))
        result = self.compile_and_run(actual)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--source-dir", type=Path)
    args, remaining = parser.parse_known_args()
    SOURCE_DIR = args.source_dir
    unittest.main(argv=[__file__, *remaining])
