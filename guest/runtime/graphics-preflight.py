#!/usr/bin/env python3
"""Reject diagnostic graphics profiles that the running guest cannot prove.

This runs inside the guest after Xorg is ready.  It deliberately checks the
resolved Mesa renderer and Vulkan device instead of trusting an installed
package or a host-side Vulkan version string.
"""

from __future__ import annotations

import argparse
import ctypes as c
import glob
import os
import pathlib
import subprocess
import sys


DRI_DIRECTORY = pathlib.Path("/usr/lib/aarch64-linux-gnu/dri")
PINNED_ZINK_DRI_DIRECTORY = pathlib.Path("/opt/limen/zink/lib/aarch64-linux-gnu/dri")
VIRTIO_ICD = pathlib.Path("/usr/share/vulkan/icd.d/virtio_icd.json")
LAVAPIPE_ICD = pathlib.Path("/usr/share/vulkan/icd.d/lvp_icd.json")
WINE_D3D = "/opt/limen/proton/files/lib/wine/*-windows/wined3d.dll"

PROFILE_REQUIREMENTS = {
    "wined3d-gl": ("virtio_gpu_dri.so", "wined3d.dll"),
    "wined3d-llvmpipe": ("swrast_dri.so", "wined3d.dll"),
    "wined3d-zink-kosmickrisp": ("zink_dri.so", "virtio_icd.json", "wined3d.dll"),
    "opengl-virgl": ("virtio_gpu_dri.so",),
    "opengl-software": ("swrast_dri.so",),
    "vulkan-software": ("lvp_icd.json",),
    "opengl-zink-moltenvk": ("zink_dri.so", "virtio_icd.json"),
    "opengl-zink-kosmickrisp": ("zink_dri.so", "virtio_icd.json"),
    "wined3d-zink-kosmickrisp": ("zink_dri.so", "virtio_icd.json", "wined3d.dll"),
}


def fail(reason: str) -> None:
    print(f"LIMEN_GRAPHICS_PREFLIGHT_REJECTED:{reason}")
    raise SystemExit(1)


def require_static(profile: str, qualified_lane: str | None) -> None:
    missing: list[str] = []
    for requirement in PROFILE_REQUIREMENTS[profile]:
        if requirement == "wined3d.dll":
            if not glob.glob(WINE_D3D):
                missing.append(requirement)
        elif requirement == "lvp_icd.json":
            if not LAVAPIPE_ICD.is_file():
                missing.append(requirement)
        elif requirement == "virtio_icd.json":
            if not VIRTIO_ICD.is_file():
                missing.append(requirement)
        elif requirement == "zink_dri.so":
            if not (PINNED_ZINK_DRI_DIRECTORY / requirement).is_file():
                missing.append(requirement)
        elif not (DRI_DIRECTORY / requirement).is_file():
            missing.append(requirement)
    if missing:
        fail(f"{profile}:missing:" + ",".join(missing))

    if profile.startswith(("opengl-zink-", "wined3d-zink-")):
        expected_lane = profile.rsplit("-", 1)[-1]
        if qualified_lane != expected_lane:
            fail(f"{profile}:vulkan-lane-unqualified")


class XVisualInfo(c.Structure):
    _fields_ = [
        ("visual", c.c_void_p),
        ("visualid", c.c_ulong),
        ("screen", c.c_int),
        ("depth", c.c_int),
        ("class_", c.c_int),
        ("red_mask", c.c_ulong),
        ("green_mask", c.c_ulong),
        ("blue_mask", c.c_ulong),
        ("colormap_size", c.c_int),
        ("bits_per_rgb", c.c_int),
    ]


class XSetWindowAttributes(c.Structure):
    _fields_ = [
        ("background_pixmap", c.c_ulong),
        ("background_pixel", c.c_ulong),
        ("border_pixmap", c.c_ulong),
        ("border_pixel", c.c_ulong),
        ("bit_gravity", c.c_int),
        ("win_gravity", c.c_int),
        ("backing_store", c.c_int),
        ("backing_planes", c.c_ulong),
        ("backing_pixel", c.c_ulong),
        ("save_under", c.c_int),
        ("event_mask", c.c_long),
        ("do_not_propagate_mask", c.c_long),
        ("override_redirect", c.c_int),
        ("colormap", c.c_ulong),
        ("cursor", c.c_ulong),
    ]


def gl_string(lib_gl: c.CDLL, token: int) -> str:
    lib_gl.glGetString.argtypes = [c.c_uint]
    lib_gl.glGetString.restype = c.c_char_p
    value = lib_gl.glGetString(token)
    if not value:
        return ""
    return value.decode("utf-8", errors="replace")


def gl_integer(lib_gl: c.CDLL, token: int) -> int:
    value = c.c_int()
    lib_gl.glGetIntegerv.argtypes = [c.c_uint, c.POINTER(c.c_int)]
    lib_gl.glGetIntegerv(token, c.byref(value))
    return value.value


def query_gl() -> dict[str, str]:
    """Create a tiny GLX window and report the complete guest-visible GL path.

    The preflight checks more than a renderer string: it records the GL/GLSL
    level, profile and framebuffer properties, verifies a clear by reading one
    pixel back from the real default framebuffer, and completes one double-
    buffered GLX swap. A later host capture is still required for external
    presentation qualification; this only proves the in-guest GLX path.
    """
    lib_x11 = c.CDLL("libX11.so.6")
    lib_gl = c.CDLL("libGL.so.1")
    lib_x11.XOpenDisplay.argtypes = [c.c_char_p]
    lib_x11.XOpenDisplay.restype = c.c_void_p
    display = lib_x11.XOpenDisplay(None)
    if not display:
        raise RuntimeError("cannot open DISPLAY")

    visual = window = context = None
    try:
        lib_x11.XDefaultScreen.argtypes = [c.c_void_p]
        lib_x11.XDefaultScreen.restype = c.c_int
        screen = lib_x11.XDefaultScreen(display)
        # GLX_RGBA, GLX_DOUBLEBUFFER, None. Requiring a double-buffered visual
        # keeps this probe on the same basic presentation contract as a real
        # desktop GL application instead of accepting an offscreen-only path.
        attributes = (c.c_int * 3)(4, 5, 0)
        lib_gl.glXChooseVisual.argtypes = [c.c_void_p, c.c_int, c.POINTER(c.c_int)]
        lib_gl.glXChooseVisual.restype = c.POINTER(XVisualInfo)
        visual = lib_gl.glXChooseVisual(display, screen, attributes)
        if not visual:
            raise RuntimeError("glXChooseVisual failed")

        lib_x11.XRootWindow.argtypes = [c.c_void_p, c.c_int]
        lib_x11.XRootWindow.restype = c.c_ulong
        root = lib_x11.XRootWindow(display, screen)
        lib_x11.XCreateColormap.argtypes = [c.c_void_p, c.c_ulong, c.c_void_p, c.c_int]
        lib_x11.XCreateColormap.restype = c.c_ulong
        colormap = lib_x11.XCreateColormap(display, root, visual.contents.visual, 0)
        window_attributes = XSetWindowAttributes(colormap=colormap)
        lib_x11.XCreateWindow.argtypes = [
            c.c_void_p, c.c_ulong, c.c_int, c.c_int, c.c_uint, c.c_uint, c.c_uint,
            c.c_int, c.c_uint, c.c_void_p, c.c_ulong, c.POINTER(XSetWindowAttributes),
        ]
        lib_x11.XCreateWindow.restype = c.c_ulong
        window = lib_x11.XCreateWindow(
            display, root, 0, 0, 16, 16, 0, visual.contents.depth, 1,
            visual.contents.visual, 1 << 13, c.byref(window_attributes),
        )
        if not window:
            raise RuntimeError("XCreateWindow failed")
        lib_x11.XMapWindow.argtypes = [c.c_void_p, c.c_ulong]
        lib_x11.XMapWindow.restype = c.c_int
        lib_x11.XMapWindow(display, window)
        lib_x11.XSync.argtypes = [c.c_void_p, c.c_int]
        lib_x11.XSync.restype = c.c_int
        lib_x11.XSync(display, False)

        lib_gl.glXCreateContext.argtypes = [c.c_void_p, c.POINTER(XVisualInfo), c.c_void_p, c.c_int]
        lib_gl.glXCreateContext.restype = c.c_void_p
        context = lib_gl.glXCreateContext(display, visual, None, True)
        if not context:
            raise RuntimeError("glXCreateContext failed")
        lib_gl.glXMakeCurrent.argtypes = [c.c_void_p, c.c_ulong, c.c_void_p]
        lib_gl.glXMakeCurrent.restype = c.c_int
        if not lib_gl.glXMakeCurrent(display, window, context):
            raise RuntimeError("glXMakeCurrent failed")

        lib_gl.glClearColor.argtypes = [c.c_float, c.c_float, c.c_float, c.c_float]
        lib_gl.glClear.argtypes = [c.c_uint]
        lib_gl.glFinish.argtypes = []
        lib_gl.glReadPixels.argtypes = [
            c.c_int,
            c.c_int,
            c.c_int,
            c.c_int,
            c.c_uint,
            c.c_uint,
            c.c_void_p,
        ]
        lib_gl.glClearColor(0.1, 0.2, 0.3, 1.0)
        lib_gl.glClear(0x00004000)  # GL_COLOR_BUFFER_BIT
        lib_gl.glFinish()
        pixel = (c.c_ubyte * 4)()
        lib_gl.glReadPixels(0, 0, 1, 1, 0x1908, 0x1401, c.byref(pixel))
        expected = (26, 51, 77, 255)
        if any(abs(int(observed) - wanted) > 2 for observed, wanted in zip(pixel, expected)):
            raise RuntimeError(f"default framebuffer readback mismatch:{tuple(pixel)}")

        lib_gl.glXSwapBuffers.argtypes = [c.c_void_p, c.c_ulong]
        lib_gl.glXSwapBuffers(display, window)
        lib_gl.glFinish()

        profile_mask = gl_integer(lib_gl, 0x9126)  # GL_CONTEXT_PROFILE_MASK
        profiles: list[str] = []
        if profile_mask & 0x00000001:
            profiles.append("core")
        if profile_mask & 0x00000002:
            profiles.append("compatibility")
        if not profiles:
            profiles.append("legacy/unspecified")
        framebuffer = "/".join(
            str(gl_integer(lib_gl, token))
            for token in (0x0D52, 0x0D53, 0x0D54, 0x0D55)
        )
        return {
            "vendor": gl_string(lib_gl, 0x1F00),
            "renderer": gl_string(lib_gl, 0x1F01),
            "version": gl_string(lib_gl, 0x1F02),
            "glsl_version": gl_string(lib_gl, 0x8B8C),
            "profile": ",".join(profiles),
            "framebuffer_rgba_bits": framebuffer,
            "depth_bits": str(gl_integer(lib_gl, 0x0D56)),
            "stencil_bits": str(gl_integer(lib_gl, 0x0D57)),
            "readback_rgba8": ",".join(str(value) for value in pixel),
            "present": "double-buffer-swap-ok",
            "extensions": gl_string(lib_gl, 0x1F03),
        }
    finally:
        if context:
            lib_gl.glXMakeCurrent(display, 0, None)
            lib_gl.glXDestroyContext.argtypes = [c.c_void_p, c.c_void_p]
            lib_gl.glXDestroyContext(display, context)
        if window:
            lib_x11.XDestroyWindow.argtypes = [c.c_void_p, c.c_ulong]
            lib_x11.XDestroyWindow(display, window)
        if visual:
            lib_x11.XFree.argtypes = [c.c_void_p]
            lib_x11.XFree(visual)
        lib_x11.XCloseDisplay.argtypes = [c.c_void_p]
        lib_x11.XCloseDisplay(display)


def expected_renderer(profile: str) -> str | None:
    if profile in {"wined3d-gl", "opengl-virgl"}:
        return "virgl"
    if profile in {"opengl-software", "wined3d-llvmpipe"}:
        return "llvmpipe"
    if profile.startswith(("opengl-zink-", "wined3d-zink-")):
        return "zink"
    return None


def query_lavapipe() -> None:
    result = subprocess.run(
        ("vulkaninfo", "--summary"),
        check=False,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        timeout=15,
    )
    if result.returncode:
        fail(f"vulkan-software:vulkaninfo:{result.returncode}")
    summary = result.stdout
    device_lines = [line.strip() for line in summary.splitlines() if "GPU" in line]
    for line in device_lines:
        print(f"LIMEN_VULKAN_SOFTWARE_DEVICE:{line}")
    if "llvmpipe" not in summary.lower() or "cpu" not in summary.lower():
        fail("vulkan-software:unexpected-device")


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--profile", required=True, choices=PROFILE_REQUIREMENTS)
    parser.add_argument(
        "--qualified-vulkan-lane",
        choices=("moltenvk", "kosmickrisp"),
        help="host-selected lane that has independently passed its guest capability gate",
    )
    parser.add_argument(
        "--check-gl",
        action="store_true",
        help="create a guest GLX context and verify the selected renderer",
    )
    args = parser.parse_args()

    require_static(args.profile, args.qualified_vulkan_lane)
    if args.profile == "vulkan-software":
        query_lavapipe()
    renderer = expected_renderer(args.profile)
    if args.check_gl and renderer:
        try:
            observed = query_gl()
        except OSError as error:
            fail(f"{args.profile}:gl-loader:{error}")
        except RuntimeError as error:
            fail(f"{args.profile}:gl-context:{error}")
        print(f"LIMEN_GL_VENDOR:{observed['vendor']}")
        print(f"LIMEN_GL_RENDERER:{observed['renderer']}")
        print(f"LIMEN_GL_VERSION:{observed['version']}")
        print(f"LIMEN_GLSL_VERSION:{observed['glsl_version']}")
        print(f"LIMEN_GL_PROFILE:{observed['profile']}")
        print(f"LIMEN_GL_FRAMEBUFFER_RGBA_BITS:{observed['framebuffer_rgba_bits']}")
        print(f"LIMEN_GL_DEPTH_BITS:{observed['depth_bits']}")
        print(f"LIMEN_GL_STENCIL_BITS:{observed['stencil_bits']}")
        print(f"LIMEN_GL_READBACK_RGBA8:{observed['readback_rgba8']}")
        print(f"LIMEN_GL_PRESENT:{observed['present']}")
        print(f"LIMEN_GL_EXTENSIONS:{observed['extensions']}")
        if renderer not in observed["renderer"].lower():
            fail(f"{args.profile}:unexpected-renderer:{observed['renderer']}")
    print(f"LIMEN_GRAPHICS_PREFLIGHT_OK:{args.profile}")


if __name__ == "__main__":
    main()
