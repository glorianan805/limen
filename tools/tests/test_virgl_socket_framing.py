"""Compile the pinned virglrenderer socket receive code against malformed records.

Uses the reproducible builder's checkout (build/upstream/virglrenderer) at the
revision pinned in scripts/build-venus-host, applies Limen's patches to the two
socket files in build order, and runs tools/tests/virgl_socket_framing.c.
BEFORE=1 omits 0040 so the same fixture shows the overflow, short-reply and fd
leak it fixes. The Darwin branch is selected through a stub header on Linux; on
macOS scripts/check-virgl-proxy-liveness runs the fixture with real build flags.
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
FIX = "0040-validate-stream-socket-framing.patch"
# Every series patch touching these files, in scripts/build-venus-host order.
SERIES = ["0005-detect-stream-proxy-eof.patch", "0006-request-proxy-readability.patch", FIX]
TARGETS = {
    "PROXY": ("src/proxy/proxy_socket.c", ["src/proxy/proxy_socket.h", "src/proxy/server/render_protocol.h"], "src"),
    "SERVER": ("server/render_socket.c", ["server/render_socket.h"], "server"),
}


def pinned_revision():
    text = (ROOT / "scripts/build-venus-host").read_text()
    return re.search(r"^revision=([0-9a-f]{40})$", text, re.M).group(1)


def have_checkout():
    if not shutil.which("cc") or not (CHECKOUT / ".git").exists():
        return False
    return subprocess.run(["git", "-C", str(CHECKOUT), "cat-file", "-e", pinned_revision() + "^{commit}"],
                          capture_output=True).returncode == 0


@unittest.skipUnless(have_checkout(), "needs cc and the pinned virglrenderer checkout")
class SocketFraming(unittest.TestCase):
    def build_and_run(self, target):
        source, stubs, include = TARGETS[target]
        with tempfile.TemporaryDirectory() as directory:
            work = Path(directory)
            path = work / source
            path.parent.mkdir(parents=True)
            path.write_bytes(subprocess.check_output(
                ["git", "-C", str(CHECKOUT), "show", pinned_revision() + ":" + source]))
            for patch in SERIES:
                if patch == FIX and os.environ.get("BEFORE") == "1":
                    continue
                subprocess.run(["git", "apply", "--include=" + source, str(PATCHES / patch)],
                               cwd=work, check=True)
            for stub in stubs:
                (work / stub).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy(Path(__file__).with_name("virgl_socket_framing_stub.h"), work / stub)
            binary = work / "framing"
            subprocess.run(["cc", "-std=gnu11", "-D_GNU_SOURCE", "-DFRAMING_TARGET_" + target,
                            "-Wall", "-Wno-unused-function", "-I", str(work / include),
                            str(path), str(Path(__file__).with_name("virgl_socket_framing.c")),
                            "-o", str(binary)], check=True)
            return subprocess.run([str(binary)], capture_output=True, text=True, timeout=20)

    def test_proxy_rejects_oversized_short_and_cleans_fds(self):
        result = self.build_and_run("PROXY")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_server_rejects_oversized_and_cleans_fds(self):
        result = self.build_and_run("SERVER")
        self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main()
