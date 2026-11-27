"""Compile actual pipeline dispatch bodies against deterministic driver results.

Requires the reproducible builders' source checkouts. BEFORE=1 omits our patches
so the same assertions can show the regression before changing the driver.
"""

try:
    from tools.guest_test_env import protect_guest_tests
except ModuleNotFoundError:
    import sys as _test_sys
    from pathlib import Path as _TestPath
    _test_sys.path.insert(0, str(_TestPath(__file__).resolve().parents[1]))
    from guest_test_env import protect_guest_tests

protect_guest_tests()

import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


def source(checkout, file, patch):
    text = subprocess.check_output(["git", "-C", str(checkout), "show", "HEAD:" + file], text=True)
    if os.environ.get("BEFORE") == "1":
        return text
    with tempfile.TemporaryDirectory() as directory:
        target = Path(directory) / file
        target.parent.mkdir(parents=True)
        target.write_text(text)
        subprocess.run(["git", "apply", "--unsafe-paths", str(ROOT / patch)], cwd=directory, check=True)
        return target.read_text()


def function(text, name):
    start = text.index("static void\n" + name + "(")
    end = text.index("\n}\n", start) + 3
    return text[start:end]


class PipelineErrors(unittest.TestCase):
    def test_partial_success_and_compile_required(self):
        text = source(ROOT / "build/upstream/virglrenderer", "src/venus/vkr_pipeline.c",
                      "patches/virglrenderer/0021-pipeline-creation-errors.patch")
        for kind, command in [("graphics", "vkCreateGraphicsPipelines"),
                              ("compute", "vkCreateComputePipelines"),
                              ("ray_tracing", "vkCreateRayTracingPipelinesKHR")]:
            with self.subTest(command=command), tempfile.TemporaryDirectory() as directory:
                body = function(text, "vkr_dispatch_" + command)
                code = r"""
#include <assert.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#define TRACE_FUNC() ((void)0)
#define VK_SUCCESS 0
#define VK_NULL_HANDLE 0
#define vkr_log(...) ((void)0)
typedef uint64_t VkPipeline;
struct vkr_context { int unused; };
struct vkr_device { int unused; };
struct vkr_object { uint64_t id; };
struct vn_dispatch_context { void *data; };
struct object_array { uint32_t count; void **objects; void *handle_storage; };
struct vn_command_COMMAND { void *device; int ret; VkPipeline *pPipelines; unsigned createInfoCount; };
static int result, allocation_error, registered, all_null;
static VkPipeline handles[2];
static struct vkr_device *vkr_device_from_handle(void *p) { return p; }
static int vkr_KIND_pipeline_init_array(struct vkr_context *ctx,
 struct vn_command_COMMAND *args, struct object_array *arr) {
 (void)ctx;
 if (allocation_error) return args->ret = -1;
 static struct vkr_object objects[2] = {{41},{42}};
 static void *ptrs[2]; ptrs[0]=&objects[0];ptrs[1]=&objects[1];
 *arr=(struct object_array){2,ptrs,handles};return args->ret=0;
}
static int vkr_KIND_pipeline_create_driver_handles(struct vkr_context *ctx,
 struct vn_command_COMMAND *args, struct object_array *arr) {
 (void)ctx;(void)arr;handles[0]=all_null ? 0 : 101;handles[1]=0;return args->ret=result;
}
static int vkr_KIND_pipeline_create_array(struct vkr_context *ctx,
 struct vn_command_COMMAND *args, struct object_array *arr) {
 if(vkr_KIND_pipeline_init_array(ctx,args,arr))return args->ret;
 vkr_KIND_pipeline_create_driver_handles(ctx,args,arr);
 if(args->ret<0) memset(args->pPipelines,0,2*sizeof(VkPipeline));
 return args->ret;
}
static void vkr_pipeline_add_array(struct vkr_context *ctx,struct vkr_device *dev,
 struct object_array *arr,VkPipeline *out) {
 (void)ctx;(void)dev;(void)arr;registered++;
 if(!handles[0])out[0]=0;if(!handles[1])out[1]=0;
}
""".replace("COMMAND", command).replace("KIND", kind)
                code += body + r"""
int main(void) {
 struct vkr_context ctx={0};struct vkr_device dev={0};
 struct vn_dispatch_context dispatch={&ctx};VkPipeline out[2];
 struct vn_command_COMMAND args={&dev,0,out,2};
 int results[]={0,-3,1000297000};
 for(unsigned i=0;i<3;i++) {
  result=results[i];registered=0;out[0]=41;out[1]=42;
  vkr_dispatch_COMMAND(&dispatch,&args);
  assert(args.ret==result);assert(registered==1);assert(out[0]==41);assert(out[1]==0);
 }
 all_null=1;result=-3;registered=0;out[0]=41;out[1]=42;
 vkr_dispatch_COMMAND(&dispatch,&args);
 assert(args.ret==-3);assert(registered==1);assert(out[0]==0);assert(out[1]==0);
 allocation_error=1;registered=0;
 vkr_dispatch_COMMAND(&dispatch,&args);assert(args.ret==-1);assert(registered==0);assert(out[0]==0);assert(out[1]==0);
 return 0;
}
""".replace("COMMAND", command)
                # Both versions leave one of the creation helpers unused.
                path = Path(directory) / "fixture.c"
                path.write_text(code)
                binary = Path(directory) / "fixture"
                subprocess.run(["cc", "-Wno-unused-function", str(path), "-o", str(binary)], check=True)
                subprocess.run([str(binary)], check=True)

    def test_guest_waits_for_host_result(self):
        text = source(ROOT / "build/upstream/mesa-venus-guest-26.2.3",
                      "src/virtio/vulkan/vn_pipeline.c",
                      "patches/mesa/0013-venus-pipeline-creation-errors.patch")
        for name in ("vn_CreateGraphicsPipelines", "vn_CreateComputePipelines"):
            body = text.split(name + "(", 1)[1].split("\n}\n", 1)[0]
            # Execute the actual policy initializer and synchronous branch with
            # primary-ring semantics. A failed second handle must reach cleanup.
            initializer = re.search(r"bool want_sync = (?:true|false);", body).group()
            branch = body[body.index("   if (want_sync ||"):]
            branch = branch[:branch.index("\n   }\n") + 6]
            call = re.search(r"vn_call_vkCreate\w+", branch).group()
            async_call = re.search(r"vn_async_vkCreate\w+", branch).group()
            code = r"""
#include <assert.h>
#include <stdbool.h>
#define VK_SUCCESS 0
#define VN_TRACE_SCOPE(x) ((void)0)
static int sync_calls,async_calls,cleaned;
#define CALL(...) (++sync_calls, -3)
#define ASYNC(...) (++async_calls)
#define vn_destroy_failed_pipeline_handles(...) (++cleaned)
int main(void) {
 struct {void *primary_ring;} device_struct={0}, *dev=&device_struct;
 void *target_ring=0;int result=0;
 INITIALIZER
 BRANCH
 assert(result==-3);assert(sync_calls==1);assert(async_calls==0);assert(cleaned==1);
 return 0;
}
""".replace("INITIALIZER", initializer).replace("BRANCH", branch).replace("CALL", call).replace("ASYNC", async_call)
            with tempfile.TemporaryDirectory() as directory:
                path=Path(directory)/"guest.c";path.write_text(code)
                binary=Path(directory)/"guest"
                subprocess.run(["cc",str(path),"-o",str(binary)],check=True)
                subprocess.run([str(binary)],check=True)


if __name__ == "__main__":
    unittest.main()
