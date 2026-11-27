"""Check SHM resource fd ownership in the patched Venus renderer.

Uses the builder's checkout (build/upstream/virglrenderer) at the revision
pinned in scripts/build-venus-host, applies every series patch that touches
src/venus/vkr_context.c in build order, and compiles the real resource
functions against small stubs. 0052 backports upstream e18f8c00 (the import
path leaked the guest's shm fd); 0015 also routes the create paths through
the same helper, so the fd those paths return must stay open. BEFORE=1 omits
0052 so the same fixture shows the leak.
"""

import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
CHECKOUT = Path(os.environ.get("LIMEN_VENUS_HOST_SOURCE_DIR", ROOT / "build/upstream/virglrenderer"))
PATCHES = ROOT / "patches/virglrenderer"
SOURCE = "src/venus/vkr_context.c"
FIX = "0052-upstream-vkr-close-imported-shm-fd.patch"
# Every series patch touching SOURCE, in scripts/build-venus-host order.
SERIES = [
    "0015-import-shm-memory-resources.patch",
    "0022-per-context-vulkan-lane.patch",
    "0039-frame-timeline.patch",
    FIX,
]
FUNCTIONS = [
    "vkr_context_import_resource_internal",
    "vkr_context_import_resource_from_shm",
    "vkr_context_create_resource_from_shm",
    "vkr_context_import_resource",
]

PRELUDE = r"""
#define _GNU_SOURCE
#define _DARWIN_C_SOURCE
#include <assert.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <unistd.h>

enum virgl_resource_fd_type {
   VIRGL_RESOURCE_FD_DMABUF,
   VIRGL_RESOURCE_FD_OPAQUE,
   VIRGL_RESOURCE_FD_SHM,
   VIRGL_RESOURCE_FD_INVALID = -1,
};
#define VIRGL_RENDERER_MAP_CACHE_CACHED 1
struct virgl_context_blob {
   enum virgl_resource_fd_type type;
   union { int fd; } u;
   uint32_t map_info;
};
struct vkr_resource {
   uint32_t res_id;
   enum virgl_resource_fd_type fd_type;
   union { int fd; void *data; } u;
   size_t size;
   int shm_fd;
};
struct vkr_context { struct vkr_resource *resources[4]; };

static struct vkr_resource *
vkr_context_get_resource(struct vkr_context *ctx, uint32_t res_id)
{
   return res_id < 4 ? ctx->resources[res_id] : NULL;
}

static bool
vkr_context_add_resource(struct vkr_context *ctx, struct vkr_resource *res)
{
   ctx->resources[res->res_id] = res;
   return true;
}

static int
os_dupfd_cloexec(int fd)
{
   return fcntl(fd, F_DUPFD_CLOEXEC, 0);
}

static int
os_create_anonymous_file(size_t size, const char *name)
{
   (void)name;
   char path[] = "/tmp/limen-vkr-shm-XXXXXX";
   int fd = mkstemp(path);
   if (fd < 0)
      return -1;
   unlink(path);
   if (ftruncate(fd, (off_t)size) < 0) {
      close(fd);
      return -1;
   }
   return fd;
}
"""

MAIN = r"""
static bool
is_open(int fd)
{
   return fd >= 0 && fcntl(fd, F_GETFD) != -1;
}

int
main(void)
{
   const size_t size = (size_t)getpagesize();
   struct vkr_context ctx = { 0 };

   /* Opaque/dma-buf import: the resource keeps the fd it was given. */
   int opaque_fd = os_create_anonymous_file(size, "guest-opaque");
   assert(opaque_fd >= 0);
   if (!vkr_context_import_resource(&ctx, 3, VIRGL_RESOURCE_FD_OPAQUE, opaque_fd, size))
      return 30;
   if (ctx.resources[3]->u.fd != opaque_fd || !is_open(opaque_fd)) {
      fprintf(stderr, "imported opaque fd %d was closed\n", opaque_fd);
      return 31;
   }

   /* Guest import: the server hands over the fd on success. */
   int guest_fd = os_create_anonymous_file(size, "guest-shm");
   assert(guest_fd >= 0);
   if (!vkr_context_import_resource(&ctx, 1, VIRGL_RESOURCE_FD_SHM, guest_fd, size))
      return 10;
   if (!is_open(ctx.resources[1]->shm_fd))
      return 11;
   if (is_open(guest_fd)) {
      fprintf(stderr, "imported shm fd %d is still open\n", guest_fd);
      return 12;
   }

   /* Host create: the fd returned in the blob belongs to the caller. */
   struct virgl_context_blob blob = { .type = VIRGL_RESOURCE_FD_INVALID, .u.fd = -1 };
   if (!vkr_context_create_resource_from_shm(&ctx, 2, size, &blob))
      return 20;
   if (blob.type != VIRGL_RESOURCE_FD_SHM || !is_open(blob.u.fd)) {
      fprintf(stderr, "created shm blob fd %d is closed\n", blob.u.fd);
      return 21;
   }
   if (!is_open(ctx.resources[2]->shm_fd) || ctx.resources[2]->shm_fd == blob.u.fd)
      return 22;
   return 0;
}
"""


def pinned_revision():
    text = (ROOT / "scripts/build-venus-host").read_text()
    return re.search(r"^revision=([0-9a-f]{40})$", text, re.M).group(1)


def have_checkout():
    if not shutil.which("cc") or not (CHECKOUT / ".git").exists():
        return False
    return subprocess.run(["git", "-C", str(CHECKOUT), "cat-file", "-e", pinned_revision() + "^{commit}"],
                          capture_output=True).returncode == 0


def function(text, name):
    """Return one top-level C definition whose return type is on the line above."""
    match = re.search(r"^[^\n]+\n" + re.escape(name) + r"\(", text, re.M)
    if not match:
        raise AssertionError(name + " not found")
    end = text.index("\n}\n", match.start())
    return text[match.start():end + 3]


class ShmImportFd(unittest.TestCase):
    def test_build_order_is_complete(self):
        touching = sorted(p.name for p in PATCHES.glob("*.patch")
                          if "+++ b/" + SOURCE + "\n" in p.read_text())
        self.assertEqual(sorted(SERIES), touching)

    @unittest.skipUnless(have_checkout(), "needs cc and the pinned virglrenderer checkout")
    def test_import_closes_and_create_keeps_fd(self):
        with tempfile.TemporaryDirectory() as directory:
            work = Path(directory)
            path = work / SOURCE
            path.parent.mkdir(parents=True)
            path.write_bytes(subprocess.check_output(
                ["git", "-C", str(CHECKOUT), "show", pinned_revision() + ":" + SOURCE]))
            for patch in SERIES:
                if patch == FIX and os.environ.get("BEFORE") == "1":
                    continue
                subprocess.run(["git", "apply", "--include=" + SOURCE, str(PATCHES / patch)],
                               cwd=work, check=True)
            text = path.read_text()
            body = "\n".join(function(text, name) for name in FUNCTIONS)
            test = work / "shm_import.c"
            test.write_text(PRELUDE + "\nbool\nvkr_context_import_resource(struct vkr_context *, uint32_t,"
                            " enum virgl_resource_fd_type, int, uint64_t);\n" + body + MAIN)
            binary = work / "shm_import"
            subprocess.run(["cc", "-std=gnu11", "-Wall", "-Wno-unused-function", str(test), "-o", str(binary)],
                           check=True)
            result = subprocess.run([str(binary)], capture_output=True, text=True, timeout=20)
            self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main()
