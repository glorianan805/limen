#!/usr/bin/env python3
"""Qualify explicit desktop GL contexts on the isolated source Zink runtime."""

from __future__ import annotations

import argparse
import ctypes as c
import hashlib
import json
import pathlib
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
GL_COLOR_BUFFER_BIT = 0x00004000
GL_RGBA = 0x1908
GL_UNSIGNED_BYTE = 0x1401
GL_NO_ERROR = 0


def offscreen_clear_probe(gl) -> dict[str, object]:
    """Read a private FBO after the window probe, to separate GL from GLX WSI.

    This is a diagnostic readback, never evidence of visible presentation.
    Running it last avoids resolving a clear before the original window read.
    """
    texture = c.c_uint()
    framebuffer = c.c_uint()
    signatures = {
        "glGenTextures": [c.c_int, c.POINTER(c.c_uint)],
        "glBindTexture": [c.c_uint, c.c_uint],
        "glTexImage2D": [c.c_uint, c.c_int, c.c_int, c.c_int, c.c_int, c.c_int, c.c_uint, c.c_uint, c.c_void_p],
        "glGenFramebuffers": [c.c_int, c.POINTER(c.c_uint)],
        "glBindFramebuffer": [c.c_uint, c.c_uint],
        "glFramebufferTexture2D": [c.c_uint, c.c_uint, c.c_uint, c.c_uint, c.c_int],
        "glCheckFramebufferStatus": [c.c_uint],
        "glDeleteFramebuffers": [c.c_int, c.POINTER(c.c_uint)],
        "glDeleteTextures": [c.c_int, c.POINTER(c.c_uint)],
    }
    for name, arguments in signatures.items():
        getattr(gl, name).argtypes = arguments
    gl.glCheckFramebufferStatus.restype = c.c_uint
    gl.glGenTextures(1, c.byref(texture))
    gl.glBindTexture(0x0DE1, texture.value)  # GL_TEXTURE_2D
    gl.glTexImage2D(0x0DE1, 0, 0x8058, 64, 64, 0, GL_RGBA, GL_UNSIGNED_BYTE, None)
    gl.glGenFramebuffers(1, c.byref(framebuffer))
    try:
        gl.glBindFramebuffer(0x8D40, framebuffer.value)
        gl.glFramebufferTexture2D(0x8D40, 0x8CE0, 0x0DE1, texture.value, 0)
        status = gl.glCheckFramebufferStatus(0x8D40)
        pixel = (c.c_ubyte * 4)()
        if status == 0x8CD5:  # GL_FRAMEBUFFER_COMPLETE
            gl.glClearColor(17 / 255.0, 91 / 255.0, 203 / 255.0, 1.0)
            gl.glClear(GL_COLOR_BUFFER_BIT)
            gl.glFinish()
            gl.glReadPixels(31, 31, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, c.byref(pixel))
        return {"framebuffer_status": status, "readback_rgba8": list(pixel), "gl_errors": drain_errors(gl)}
    finally:
        gl.glBindFramebuffer(0x8D40, 0)
        gl.glDeleteFramebuffers(1, c.byref(framebuffer))
        gl.glDeleteTextures(1, c.byref(texture))

WINE_SM4_EXTENSIONS = (
    "GL_ARB_polygon_offset_clamp",
    "GL_ARB_sampler_objects",
    "GL_ARB_shader_bit_encoding",
    "GL_ARB_texture_swizzle",
    "GL_EXT_shader_integer_mix",
)

VERSION_LIMITS = {
    "GL_MAX_TEXTURE_SIZE": 0x0D33,
    "GL_MAX_RENDERBUFFER_SIZE": 0x84E8,
    "GL_MAX_CUBE_MAP_TEXTURE_SIZE": 0x851C,
    "GL_MAX_3D_TEXTURE_SIZE": 0x8073,
    "GL_MAX_ARRAY_TEXTURE_LAYERS": 0x88FF,
    "GL_MAX_VERTEX_UNIFORM_BLOCKS": 0x8A2B,
    "GL_MAX_VERTEX_ATTRIB_STRIDE": 0x82E5,
    "GL_MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS": 0x8C8B,
}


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


def version_tuple(value: str) -> tuple[int, int]:
    match = re.match(r"(\d+)\.(\d+)", value)
    return (int(match.group(1)), int(match.group(2))) if match else (0, 0)


def gl_string(gl: c.CDLL, token: int) -> str:
    gl.glGetString.argtypes = [c.c_uint]
    gl.glGetString.restype = c.c_char_p
    value = gl.glGetString(token)
    return value.decode(errors="replace") if value else ""


def gl_integer(gl: c.CDLL, token: int) -> int:
    value = c.c_int()
    gl.glGetIntegerv.argtypes = [c.c_uint, c.POINTER(c.c_int)]
    gl.glGetIntegerv(token, c.byref(value))
    return value.value


def drain_errors(gl: c.CDLL) -> list[str]:
    gl.glGetError.argtypes = []
    gl.glGetError.restype = c.c_uint
    values: list[str] = []
    for _ in range(32):
        value = int(gl.glGetError())
        if value == GL_NO_ERROR:
            break
        values.append(f"0x{value:04x}")
    return values


def extension_set(gl: c.CDLL, actual_version: str) -> list[str]:
    if version_tuple(actual_version) >= (3, 0):
        count = gl_integer(gl, GL_NUM_EXTENSIONS)
        address = gl.glXGetProcAddressARB(b"glGetStringi")
        if not address:
            raise RuntimeError("glGetStringi-unavailable")
        get_string_i = c.CFUNCTYPE(c.c_char_p, c.c_uint, c.c_uint)(address)
        values = []
        for index in range(count):
            value = get_string_i(GL_EXTENSIONS, index)
            if value:
                values.append(value.decode(errors="replace"))
        return sorted(set(values))
    return sorted(set(gl_string(gl, GL_EXTENSIONS).split()))


def loaded_graphics_maps() -> list[str]:
    paths = set()
    for line in pathlib.Path("/proc/self/maps").read_text(errors="replace").splitlines():
        fields = line.split()
        if not fields or not fields[-1].startswith("/"):
            continue
        path = fields[-1]
        lowered = path.casefold()
        if any(
            needle in lowered
            for needle in (
                "libgl",
                "gallium",
                "libvulkan",
                "virtio",
                "swrast",
                "llvmpipe",
                "lavapipe",
                "/dri/",
            )
        ):
            paths.add(path)
    return sorted(paths)


class Probe:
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
            GLX_X_RENDERABLE,
            1,
            GLX_DRAWABLE_TYPE,
            GLX_WINDOW_BIT,
            GLX_RENDER_TYPE,
            GLX_RGBA_BIT,
            GLX_DOUBLEBUFFER,
            1,
            GLX_RED_SIZE,
            8,
            GLX_GREEN_SIZE,
            8,
            GLX_BLUE_SIZE,
            8,
            GLX_ALPHA_SIZE,
            8,
            0,
        )
        count = c.c_int()
        self.gl.glXChooseFBConfig.argtypes = [
            c.c_void_p,
            c.c_int,
            c.POINTER(c.c_int),
            c.POINTER(c.c_int),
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
            c.c_void_p,
            c.c_ulong,
            c.c_void_p,
            c.c_int,
        ]
        self.x11.XCreateColormap.restype = c.c_ulong
        self.colormap = self.x11.XCreateColormap(
            self.display, root, self.visual.contents.visual, 0
        )
        wattrs = XSetWindowAttributes(colormap=self.colormap)
        self.x11.XCreateWindow.argtypes = [
            c.c_void_p,
            c.c_ulong,
            c.c_int,
            c.c_int,
            c.c_uint,
            c.c_uint,
            c.c_uint,
            c.c_int,
            c.c_uint,
            c.c_void_p,
            c.c_ulong,
            c.POINTER(XSetWindowAttributes),
        ]
        self.x11.XCreateWindow.restype = c.c_ulong
        self.window = self.x11.XCreateWindow(
            self.display,
            root,
            0,
            0,
            64,
            64,
            0,
            self.visual.contents.depth,
            1,
            self.visual.contents.visual,
            1 << 13,
            c.byref(wattrs),
        )
        if not self.window:
            raise RuntimeError("window-create-failed")
        self.x11.XMapWindow.argtypes = [c.c_void_p, c.c_ulong]
        self.x11.XMapWindow(self.display, self.window)
        self.x11.XSync.argtypes = [c.c_void_p, c.c_int]
        self.x11.XSync(self.display, False)

        self.x_error = 0
        handler_type = c.CFUNCTYPE(c.c_int, c.c_void_p, c.c_void_p)

        @handler_type
        def ignore_error(_display: c.c_void_p, _event: c.c_void_p) -> int:
            self.x_error += 1
            return 0

        self._error_handler = ignore_error
        self.x11.XSetErrorHandler.argtypes = [handler_type]
        self.x11.XSetErrorHandler(ignore_error)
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

    def request(self, major: int, minor: int, requested_profile: str) -> dict[str, object]:
        values = [
            GLX_CONTEXT_MAJOR_VERSION_ARB,
            major,
            GLX_CONTEXT_MINOR_VERSION_ARB,
            minor,
        ]
        if (major, minor) >= (3, 2):
            values.extend(
                [
                    GLX_CONTEXT_PROFILE_MASK_ARB,
                    GLX_CONTEXT_CORE_PROFILE_BIT_ARB
                    if requested_profile == "core"
                    else GLX_CONTEXT_COMPATIBILITY_PROFILE_BIT_ARB,
                ]
            )
        values.append(0)
        attrs = (c.c_int * len(values))(*values)
        before_x_errors = self.x_error
        context = self.create_context(self.display, self.config, None, True, attrs)
        self.x11.XSync(self.display, False)
        x_errors = self.x_error - before_x_errors
        if not context:
            return {
                "status": "unsupported",
                "requested": f"{major}.{minor}",
                "requested_profile": requested_profile,
                "x_errors": x_errors,
            }
        try:
            if not self.gl.glXMakeCurrent(self.display, self.window, context):
                return {
                    "status": "make-current-failed",
                    "requested": f"{major}.{minor}",
                    "requested_profile": requested_profile,
                    "x_errors": x_errors,
                }

            pre_errors = drain_errors(self.gl)
            actual = gl_string(self.gl, GL_VERSION)
            glsl = gl_string(self.gl, GL_SHADING_LANGUAGE_VERSION)
            vendor = gl_string(self.gl, GL_VENDOR)
            renderer = gl_string(self.gl, GL_RENDERER)
            extensions = extension_set(self.gl, actual)
            profile = "legacy/unspecified"
            if version_tuple(actual) >= (3, 2):
                mask = gl_integer(self.gl, GL_CONTEXT_PROFILE_MASK)
                names = []
                if mask & GLX_CONTEXT_CORE_PROFILE_BIT_ARB:
                    names.append("core")
                if mask & GLX_CONTEXT_COMPATIBILITY_PROFILE_BIT_ARB:
                    names.append("compatibility")
                profile = ",".join(names) or "unspecified"
            metadata_errors = drain_errors(self.gl)
            version_limits = {}
            if version_tuple(actual) >= (3, 3):
                for name, token in VERSION_LIMITS.items():
                    value = gl_integer(self.gl, token)
                    errors = drain_errors(self.gl)
                    version_limits[name] = {"value": value, "errors": errors}

            self.gl.glClearColor.argtypes = [
                c.c_float,
                c.c_float,
                c.c_float,
                c.c_float,
            ]
            self.gl.glClear.argtypes = [c.c_uint]
            self.gl.glFinish.argtypes = []
            self.gl.glReadPixels.argtypes = [
                c.c_int,
                c.c_int,
                c.c_int,
                c.c_int,
                c.c_uint,
                c.c_uint,
                c.c_void_p,
            ]
            self.gl.glClearColor(17 / 255.0, 91 / 255.0, 203 / 255.0, 1.0)
            drawable_state = {}
            for name, token in (("draw_buffer", 0x0C01), ("read_buffer", 0x0C02), ("framebuffer_binding", 0x8CA6)):
                drawable_state[name] = gl_integer(self.gl, token)
            self.gl.glClear(GL_COLOR_BUFFER_BIT)
            self.gl.glFinish()
            pixel = (c.c_ubyte * 4)()
            self.gl.glReadPixels(
                31, 31, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, c.byref(pixel)
            )
            render_errors = drain_errors(self.gl)
            # Preserve the original RGBA result before this diagnostic read.
            # BGRA can use the direct mapping path for X11 BGR drawables;
            # RGBA may require a format-converting blit. Comparing both
            # separates a broken conversion from a broken source image.
            bgra_pixel = (c.c_ubyte * 4)()
            self.gl.glReadPixels(31, 31, 1, 1, 0x80E1, GL_UNSIGNED_BYTE, c.byref(bgra_pixel))
            bgra_errors = drain_errors(self.gl)
            expected = (17, 91, 203, 255)
            readback_ok = all(
                abs(int(observed) - wanted) <= 2
                for observed, wanted in zip(pixel, expected)
            )
            self.gl.glXSwapBuffers(self.display, self.window)
            self.gl.glFinish()
            swap_errors = drain_errors(self.gl)
            extension_sha = hashlib.sha256(
                "\n".join(extensions).encode()
            ).hexdigest()
            wine_requirements = {
                name: name in extensions for name in WINE_SM4_EXTENSIONS
            }
            no_gl_errors = not (
                pre_errors or metadata_errors or render_errors or swap_errors
            )
            status = (
                "ok"
                if readback_ok and no_gl_errors and x_errors == 0
                else "failed"
            )
            return {
                "status": status,
                "requested": f"{major}.{minor}",
                "requested_profile": requested_profile,
                "actual": actual,
                "glsl": glsl,
                "profile": profile,
                "renderer": renderer,
                "vendor": vendor,
                "extensions": extensions,
                "extensions_count": len(extensions),
                "extensions_sha256": extension_sha,
                "version_limits": version_limits,
                "wine_sm4_extensions": wine_requirements,
                "readback_rgba8": list(pixel),
                "diagnostic_readback_bgra8": list(bgra_pixel),
                "diagnostic_bgra_errors": bgra_errors,
                "expected_rgba8": list(expected),
                "readback_ok": readback_ok,
                "drawable_state": drawable_state,
                "offscreen_clear": offscreen_clear_probe(self.gl) if version_tuple(actual) >= (3, 0) else None,
                "swap": "completed",
                "gl_errors": {
                    "pre": pre_errors,
                    "metadata": metadata_errors,
                    "render": render_errors,
                    "swap": swap_errors,
                },
                "x_errors": x_errors,
                "loaded_graphics_maps": loaded_graphics_maps(),
            }
        finally:
            self.gl.glXMakeCurrent(self.display, 0, None)
            self.gl.glXDestroyContext(self.display, context)

    def close(self) -> None:
        self.x11.XDestroyWindow.argtypes = [c.c_void_p, c.c_ulong]
        self.x11.XDestroyWindow(self.display, self.window)
        self.x11.XFree.argtypes = [c.c_void_p]
        self.x11.XFree(self.visual)
        self.x11.XFree(self.configs)
        self.x11.XCloseDisplay.argtypes = [c.c_void_p]
        self.x11.XCloseDisplay(self.display)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--output", type=pathlib.Path, required=True)
    args = parser.parse_args()
    requests = [
        (2, 1, "legacy"),
        (3, 0, "legacy"),
        (3, 2, "compatibility"),
        (3, 2, "core"),
        (3, 3, "compatibility"),
        (3, 3, "core"),
    ]
    requests.extend(
        (4, minor, profile)
        for minor in range(7)
        for profile in ("compatibility", "core")
    )
    probe = Probe()
    results = []
    try:
        for major, minor, profile in requests:
            result = probe.request(major, minor, profile)
            results.append(result)
            concise = {
                key: result.get(key)
                for key in (
                    "requested",
                    "requested_profile",
                    "status",
                    "actual",
                    "glsl",
                    "profile",
                    "renderer",
                    "vendor",
                    "readback_rgba8",
                    "swap",
                    "gl_errors",
                    "x_errors",
                )
            }
            print(
                "LIMEN_ZINK_GL_RESULT:"
                + json.dumps(concise, sort_keys=True)
            )
    finally:
        probe.close()
    document = {"schema_version": 1, "requests": results}
    args.output.write_text(json.dumps(document, indent=2, sort_keys=True) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
