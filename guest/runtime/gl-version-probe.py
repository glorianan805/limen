#!/usr/bin/env python3
"""Probe explicit desktop GL context requests on the selected guest GLX path."""

from __future__ import annotations

import argparse
import ctypes as c
import hashlib
import re


GLX_X_RENDERABLE = 0x8012
GLX_DRAWABLE_TYPE = 0x8010
GLX_WINDOW_BIT = 0x00000001
GLX_RENDER_TYPE = 0x8011
GLX_RGBA_BIT = 0x00000001
GLX_DOUBLEBUFFER = 5
GLX_RED_SIZE = 8
GLX_GREEN_SIZE = 9
GLX_BLUE_SIZE = 10
GLX_ALPHA_SIZE = 11
GLX_CONTEXT_MAJOR_VERSION_ARB = 0x2091
GLX_CONTEXT_MINOR_VERSION_ARB = 0x2092
GLX_CONTEXT_PROFILE_MASK_ARB = 0x9126
GLX_CONTEXT_CORE_PROFILE_BIT_ARB = 0x00000001
GLX_CONTEXT_COMPATIBILITY_PROFILE_BIT_ARB = 0x00000002

GL_VENDOR = 0x1F00
GL_RENDERER = 0x1F01
GL_VERSION = 0x1F02
GL_EXTENSIONS = 0x1F03
GL_SHADING_LANGUAGE_VERSION = 0x8B8C
GL_CONTEXT_PROFILE_MASK = 0x9126
GL_NUM_EXTENSIONS = 0x821D
GL_RED_BITS = 0x0D52
GL_GREEN_BITS = 0x0D53
GL_BLUE_BITS = 0x0D54
GL_ALPHA_BITS = 0x0D55
GL_DEPTH_BITS = 0x0D56
GL_STENCIL_BITS = 0x0D57
GL_COLOR_BUFFER_BIT = 0x00004000
GL_RGBA = 0x1908
GL_UNSIGNED_BYTE = 0x1401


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
    return value.decode("utf-8", errors="replace") if value else ""


def gl_integer(lib_gl: c.CDLL, token: int) -> int:
    value = c.c_int()
    lib_gl.glGetIntegerv.argtypes = [c.c_uint, c.POINTER(c.c_int)]
    lib_gl.glGetIntegerv(token, c.byref(value))
    return value.value


def profile_name(lib_gl: c.CDLL, version: str) -> str:
    match = re.match(r"(\d+)\.(\d+)", version)
    if not match or (int(match.group(1)), int(match.group(2))) < (3, 2):
        return "legacy/unspecified"
    mask = gl_integer(lib_gl, GL_CONTEXT_PROFILE_MASK)
    names: list[str] = []
    if mask & GLX_CONTEXT_CORE_PROFILE_BIT_ARB:
        names.append("core")
    if mask & GLX_CONTEXT_COMPATIBILITY_PROFILE_BIT_ARB:
        names.append("compatibility")
    return ",".join(names) if names else "unspecified"


def extension_identity(lib_gl: c.CDLL) -> tuple[int, str]:
    extensions = gl_string(lib_gl, GL_EXTENSIONS)
    if extensions:
        values = sorted(set(extensions.split()))
    else:
        values = []
        count = gl_integer(lib_gl, GL_NUM_EXTENSIONS)
        get_string_i = getattr(lib_gl, "glGetStringi", None)
        if get_string_i is not None and count > 0:
            get_string_i.argtypes = [c.c_uint, c.c_uint]
            get_string_i.restype = c.c_char_p
            for index in range(count):
                value = get_string_i(GL_EXTENSIONS, index)
                if value:
                    values.append(value.decode("utf-8", errors="replace"))
            values = sorted(set(values))
    payload = "\n".join(values).encode()
    return len(values), hashlib.sha256(payload).hexdigest()


class GLXProbe:
    def __init__(self) -> None:
        self.x11 = c.CDLL("libX11.so.6")
        self.gl = c.CDLL("libGL.so.1")
        self.x11.XOpenDisplay.argtypes = [c.c_char_p]
        self.x11.XOpenDisplay.restype = c.c_void_p
        self.display = self.x11.XOpenDisplay(None)
        if not self.display:
            raise RuntimeError("cannot-open-display")

        self.x11.XDefaultScreen.argtypes = [c.c_void_p]
        self.x11.XDefaultScreen.restype = c.c_int
        self.screen = self.x11.XDefaultScreen(self.display)

        attrs = (c.c_int * 17)(
            GLX_X_RENDERABLE, 1,
            GLX_DRAWABLE_TYPE, GLX_WINDOW_BIT,
            GLX_RENDER_TYPE, GLX_RGBA_BIT,
            GLX_DOUBLEBUFFER, 1,
            GLX_RED_SIZE, 8,
            GLX_GREEN_SIZE, 8,
            GLX_BLUE_SIZE, 8,
            GLX_ALPHA_SIZE, 8,
            0,
        )
        count = c.c_int()
        self.gl.glXChooseFBConfig.argtypes = [
            c.c_void_p, c.c_int, c.POINTER(c.c_int), c.POINTER(c.c_int)
        ]
        self.gl.glXChooseFBConfig.restype = c.POINTER(c.c_void_p)
        self.configs = self.gl.glXChooseFBConfig(
            self.display, self.screen, attrs, c.byref(count)
        )
        if not self.configs or count.value < 1:
            raise RuntimeError("no-double-buffered-rgba-fbconfig")
        self.config = self.configs[0]

        self.gl.glXGetVisualFromFBConfig.argtypes = [c.c_void_p, c.c_void_p]
        self.gl.glXGetVisualFromFBConfig.restype = c.POINTER(XVisualInfo)
        self.visual = self.gl.glXGetVisualFromFBConfig(self.display, self.config)
        if not self.visual:
            raise RuntimeError("fbconfig-has-no-visual")

        self.x11.XRootWindow.argtypes = [c.c_void_p, c.c_int]
        self.x11.XRootWindow.restype = c.c_ulong
        root = self.x11.XRootWindow(self.display, self.screen)
        self.x11.XCreateColormap.argtypes = [
            c.c_void_p, c.c_ulong, c.c_void_p, c.c_int
        ]
        self.x11.XCreateColormap.restype = c.c_ulong
        self.colormap = self.x11.XCreateColormap(
            self.display, root, self.visual.contents.visual, 0
        )
        wattrs = XSetWindowAttributes(colormap=self.colormap)
        self.x11.XCreateWindow.argtypes = [
            c.c_void_p, c.c_ulong, c.c_int, c.c_int, c.c_uint, c.c_uint,
            c.c_uint, c.c_int, c.c_uint, c.c_void_p, c.c_ulong,
            c.POINTER(XSetWindowAttributes),
        ]
        self.x11.XCreateWindow.restype = c.c_ulong
        self.window = self.x11.XCreateWindow(
            self.display, root, 0, 0, 32, 32, 0, self.visual.contents.depth, 1,
            self.visual.contents.visual, 1 << 13, c.byref(wattrs),
        )
        if not self.window:
            raise RuntimeError("window-create-failed")
        self.x11.XMapWindow.argtypes = [c.c_void_p, c.c_ulong]
        self.x11.XMapWindow.restype = c.c_int
        self.x11.XMapWindow(self.display, self.window)

        self.x11.XSync.argtypes = [c.c_void_p, c.c_int]
        self.x11.XSync.restype = c.c_int
        self.x_error = 0
        handler_type = c.CFUNCTYPE(c.c_int, c.c_void_p, c.c_void_p)

        @handler_type
        def ignore_error(_display: c.c_void_p, _event: c.c_void_p) -> int:
            self.x_error += 1
            return 0

        self._error_handler = ignore_error
        self.x11.XSetErrorHandler.argtypes = [handler_type]
        self.x11.XSetErrorHandler.restype = c.c_void_p
        self.x11.XSetErrorHandler(ignore_error)
        self.x11.XSync(self.display, False)

        self.gl.glXGetProcAddressARB.argtypes = [c.c_char_p]
        self.gl.glXGetProcAddressARB.restype = c.c_void_p
        address = self.gl.glXGetProcAddressARB(b"glXCreateContextAttribsARB")
        if not address:
            raise RuntimeError("GLX_ARB_create_context-unavailable")
        creator_type = c.CFUNCTYPE(
            c.c_void_p,
            c.c_void_p,
            c.c_void_p,
            c.c_void_p,
            c.c_int,
            c.POINTER(c.c_int),
        )
        self.create_context = creator_type(address)

        self.gl.glXMakeCurrent.argtypes = [c.c_void_p, c.c_ulong, c.c_void_p]
        self.gl.glXMakeCurrent.restype = c.c_int
        self.gl.glXDestroyContext.argtypes = [c.c_void_p, c.c_void_p]
        self.gl.glXSwapBuffers.argtypes = [c.c_void_p, c.c_ulong]

    def request(self, major: int, minor: int, profile: str) -> dict[str, str]:
        values = [
            GLX_CONTEXT_MAJOR_VERSION_ARB, major,
            GLX_CONTEXT_MINOR_VERSION_ARB, minor,
        ]
        if (major, minor) >= (3, 2):
            values.extend(
                [
                    GLX_CONTEXT_PROFILE_MASK_ARB,
                    (
                        GLX_CONTEXT_CORE_PROFILE_BIT_ARB
                        if profile == "core"
                        else GLX_CONTEXT_COMPATIBILITY_PROFILE_BIT_ARB
                    ),
                ]
            )
        values.append(0)
        attrs = (c.c_int * len(values))(*values)
        before_errors = self.x_error
        context = self.create_context(
            self.display, self.config, None, True, attrs
        )
        self.x11.XSync(self.display, False)
        errors = self.x_error - before_errors
        if not context:
            return {"status": "unsupported", "x_errors": str(errors)}
        try:
            if not self.gl.glXMakeCurrent(self.display, self.window, context):
                return {"status": "make-current-failed", "x_errors": str(errors)}

            self.gl.glClearColor.argtypes = [c.c_float, c.c_float, c.c_float, c.c_float]
            self.gl.glClear.argtypes = [c.c_uint]
            self.gl.glFinish.argtypes = []
            self.gl.glReadPixels.argtypes = [
                c.c_int, c.c_int, c.c_int, c.c_int,
                c.c_uint, c.c_uint, c.c_void_p,
            ]
            self.gl.glClearColor(0.1, 0.2, 0.3, 1.0)
            self.gl.glClear(GL_COLOR_BUFFER_BIT)
            self.gl.glFinish()
            pixel = (c.c_ubyte * 4)()
            self.gl.glReadPixels(
                0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, c.byref(pixel)
            )
            expected = (26, 51, 77, 255)
            readback_ok = all(
                abs(int(observed) - wanted) <= 2
                for observed, wanted in zip(pixel, expected)
            )
            self.gl.glXSwapBuffers(self.display, self.window)
            self.gl.glFinish()

            version = gl_string(self.gl, GL_VERSION)
            extension_count, extension_sha256 = extension_identity(self.gl)
            return {
                "status": "ok" if readback_ok else "readback-mismatch",
                "actual": version,
                "glsl": gl_string(self.gl, GL_SHADING_LANGUAGE_VERSION),
                "profile": profile_name(self.gl, version),
                "renderer": gl_string(self.gl, GL_RENDERER),
                "vendor": gl_string(self.gl, GL_VENDOR),
                "framebuffer": "/".join(
                    str(gl_integer(self.gl, token))
                    for token in (
                        GL_RED_BITS, GL_GREEN_BITS, GL_BLUE_BITS, GL_ALPHA_BITS
                    )
                ),
                "depth": str(gl_integer(self.gl, GL_DEPTH_BITS)),
                "stencil": str(gl_integer(self.gl, GL_STENCIL_BITS)),
                "readback": ",".join(str(value) for value in pixel),
                "present": "double-buffer-swap-ok",
                "extensions_count": str(extension_count),
                "extensions_sha256": extension_sha256,
                "x_errors": str(errors),
            }
        finally:
            self.gl.glXMakeCurrent(self.display, 0, None)
            self.gl.glXDestroyContext(self.display, context)

    def close(self) -> None:
        if getattr(self, "window", 0):
            self.x11.XDestroyWindow.argtypes = [c.c_void_p, c.c_ulong]
            self.x11.XDestroyWindow(self.display, self.window)
        if getattr(self, "visual", None):
            self.x11.XFree.argtypes = [c.c_void_p]
            self.x11.XFree(self.visual)
        if getattr(self, "configs", None):
            self.x11.XFree(self.configs)
        if getattr(self, "display", None):
            self.x11.XCloseDisplay.argtypes = [c.c_void_p]
            self.x11.XCloseDisplay(self.display)


def emit(requested: str, requested_profile: str, result: dict[str, str]) -> None:
    fields = [
        f"requested={requested}",
        f"requested_profile={requested_profile}",
    ]
    fields.extend(f"{key}={value}" for key, value in result.items())
    print("LIMEN_GL_REQUEST_RESULT:" + " ".join(fields))


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--profile", required=True)
    args = parser.parse_args()
    print(f"LIMEN_GL_REQUEST_MATRIX_BEGIN:{args.profile}")
    probe = GLXProbe()
    try:
        for major, minor, profile in (
            (1, 0, "legacy"),
            (2, 0, "legacy"),
            (2, 1, "legacy"),
            (3, 0, "legacy"),
            (3, 2, "compatibility"),
            (3, 3, "compatibility"),
            (4, 1, "compatibility"),
            (4, 6, "compatibility"),
            (3, 2, "core"),
            (3, 3, "core"),
            (4, 1, "core"),
            (4, 6, "core"),
        ):
            result = probe.request(major, minor, profile)
            emit(f"{major}.{minor}", profile, result)
    finally:
        probe.close()
    print(f"LIMEN_GL_REQUEST_MATRIX_END:{args.profile}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
