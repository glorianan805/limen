#!/usr/bin/env python3
"""Fixed-frame GLX presentation diagnostic; no input or performance score."""
import ctypes as c
import importlib.util
import json
import os
import pathlib
import time

spec = importlib.util.spec_from_file_location("glx_probe", pathlib.Path(__file__).with_name("glx-capability-probe.py"))
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
probe = module.Probe()
gl = probe.gl
attrs = (c.c_int * 7)(module.GLX_CONTEXT_MAJOR_VERSION_ARB, 3,
                       module.GLX_CONTEXT_MINOR_VERSION_ARB, 2,
                       module.GLX_CONTEXT_PROFILE_MASK_ARB,
                       module.GLX_CONTEXT_CORE_PROFILE_BIT_ARB, 0)
context = probe.create_context(probe.display, probe.config, None, True, attrs)
assert context and gl.glXMakeCurrent(probe.display, probe.window, context)
probe.x11.XQueryExtension.argtypes = [c.c_void_p, c.c_char_p, c.POINTER(c.c_int), c.POINTER(c.c_int), c.POINTER(c.c_int)]
extensions = {}
for name in (b"DRI3", b"GLX", b"Present"):
    opcode, event, error = c.c_int(), c.c_int(), c.c_int()
    extensions[name.decode()] = bool(probe.x11.XQueryExtension(
        probe.display, name, c.byref(opcode), c.byref(event), c.byref(error)))
assert all(extensions.values()), extensions
gl.glXIsDirect.argtypes = [c.c_void_p, c.c_void_p]
gl.glXIsDirect.restype = c.c_int
probe.x11.XResizeWindow.argtypes = [c.c_void_p, c.c_ulong, c.c_uint, c.c_uint]
probe.x11.XResizeWindow(probe.display, probe.window, 640, 480)
probe.x11.XSync(probe.display, False)
gl.glClearColor.argtypes = [c.c_float] * 4
gl.glClear.argtypes = [c.c_uint]
gl.glReadPixels.argtypes = [c.c_int, c.c_int, c.c_int, c.c_int, c.c_uint, c.c_uint, c.c_void_p]
gl.glScissor.argtypes = [c.c_int] * 4
gl.glEnable.argtypes = [c.c_uint]
gl.glDisable.argtypes = [c.c_uint]
renderer = module.gl_string(gl, module.GL_RENDERER)
assert "zink" in renderer and "MESA_KOSMICKRISP" in renderer, renderer
print(json.dumps({"version": module.gl_string(gl, module.GL_VERSION),
                  "renderer": renderer,
                  "server_extensions": extensions,
                  "direct": bool(gl.glXIsDirect(probe.display, context))}), flush=True)
out = pathlib.Path.home() / "build/limen/log"
for name in ("labwc", "Xwayland"):
    for entry in pathlib.Path("/proc").glob("[0-9]*/comm"):
        try:
            if entry.read_text().strip().lower() == name.lower():
                (out / (name + ".maps")).write_text(entry.with_name("maps").read_text())
                (out / (name + ".cmdline")).write_bytes(entry.with_name("cmdline").read_bytes())
        except (OSError, PermissionError):
            pass
for frame in range(120):
    if os.environ.get("LIMEN_GLX_RESIZE_CHECK") == "1" and frame in (20, 40, 60, 80, 100):
        width, height = [(320, 240), (384, 256), (640, 360), (257, 193), (640, 480)][frame // 20 - 1]
        probe.x11.XResizeWindow(probe.display, probe.window, width, height)
        probe.x11.XSync(probe.display, False)
        time.sleep(0.2)  # Allow the guest compositor to process ConfigureNotify.
        probe.x11.XGetGeometry.argtypes = [c.c_void_p, c.c_ulong, c.POINTER(c.c_ulong),
                                          c.POINTER(c.c_int), c.POINTER(c.c_int),
                                          *([c.POINTER(c.c_uint)] * 4)]
        root, x, y = c.c_ulong(), c.c_int(), c.c_int()
        actual_width, actual_height, border, depth = (c.c_uint() for _ in range(4))
        assert probe.x11.XGetGeometry(probe.display, probe.window, c.byref(root),
                                     c.byref(x), c.byref(y), c.byref(actual_width),
                                     c.byref(actual_height), c.byref(border), c.byref(depth))
        assert (actual_width.value, actual_height.value) == (width, height)
        print(json.dumps({"resize_frame": frame, "actual": [actual_width.value, actual_height.value]}), flush=True)
    colour = (17, 91, 203) if frame < 60 else (203, 91, 17)
    gl.glDisable(0x0C11)
    gl.glClearColor(*(v / 255 for v in colour), 1.0)
    gl.glClear(module.GL_COLOR_BUFFER_BIT)
    gl.glEnable(0x0C11)
    gl.glScissor((frame * 5) % 560, 200, 80, 80)
    gl.glClearColor(1, 1, 1, 1)
    gl.glClear(module.GL_COLOR_BUFFER_BIT)
    pixel = (c.c_ubyte * 4)()
    gl.glReadPixels(10, 10, 1, 1, module.GL_RGBA, module.GL_UNSIGNED_BYTE, pixel)
    errors = module.drain_errors(gl)
    assert list(pixel) == [*colour, 255] and not errors, (frame, list(pixel), errors)
    gl.glXSwapBuffers(probe.display, probe.window)
    if frame in (0, 59, 60, 119):
        print(json.dumps({"frame": frame, "rgba": list(pixel)}), flush=True)
    if frame == 0:
        (out / "gl-app.maps").write_text(pathlib.Path("/proc/self/maps").read_text())
    time.sleep(0.1)
gl.glXMakeCurrent(probe.display, 0, None)
gl.glXDestroyContext(probe.display, context)
if os.environ.get("LIMEN_GLX_RESIZE_CHECK") == "1":
    # Destroy the drawable as well as the context to exercise a killed
    # swapchain, rather than only asking an existing window to resize.
    probe.x11.XDestroyWindow.argtypes = [c.c_void_p, c.c_ulong]
    probe.x11.XDestroyWindow(probe.display, probe.window)
    probe.x11.XSync(probe.display, False)
    for cycle in range(3):
        fresh = module.Probe()
        ctx = fresh.create_context(fresh.display, fresh.config, None, True, attrs)
        assert ctx and gl.glXMakeCurrent(fresh.display, fresh.window, ctx)
        gl.glDisable(0x0C11)
        gl.glClearColor(17 / 255, 91 / 255, 203 / 255, 1)
        gl.glClear(module.GL_COLOR_BUFFER_BIT)
        pixel = (c.c_ubyte * 4)()
        gl.glReadPixels(10, 10, 1, 1, module.GL_RGBA, module.GL_UNSIGNED_BYTE, pixel)
        assert list(pixel) == [17, 91, 203, 255] and not module.drain_errors(gl)
        gl.glXSwapBuffers(fresh.display, fresh.window)
        fresh.x11.XSync(fresh.display, False)
        gl.glXMakeCurrent(fresh.display, 0, None)
        gl.glXDestroyContext(fresh.display, ctx)
        fresh.x11.XDestroyWindow.argtypes = [c.c_void_p, c.c_ulong]
        fresh.x11.XDestroyWindow(fresh.display, fresh.window)
        fresh.x11.XSync(fresh.display, False)
        print(json.dumps({"recreated_drawable": cycle, "rgba": list(pixel)}), flush=True)
    print("LIMEN_GLX_RESIZE_RECREATE_OK", flush=True)
(out / "xwayland-frames.done").write_text("120 verified frames\n")
print("LIMEN_XWAYLAND_FRAMES_OK", flush=True)
