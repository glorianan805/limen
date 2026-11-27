#!/usr/bin/env python3
"""Compile supplied per-stage GLSL and preserve each compiler's actual log.

Input is a JSON object with CTS-style cs/vs/tc/te/gs/fs_body keys. This is
an autonomous guest diagnostic, not host input or a performance measurement.
"""
import ctypes as c
import importlib.util
import json
from pathlib import Path
import sys

spec = importlib.util.spec_from_file_location("glx_probe", Path(__file__).with_name("glx-capability-probe.py"))
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
probe = module.Probe()
gl = probe.gl
attributes = (c.c_int * 7)(module.GLX_CONTEXT_MAJOR_VERSION_ARB, 4,
                          module.GLX_CONTEXT_MINOR_VERSION_ARB, 5,
                          module.GLX_CONTEXT_PROFILE_MASK_ARB, module.GLX_CONTEXT_CORE_PROFILE_BIT_ARB, 0)
context = probe.create_context(probe.display, probe.config, None, True, attributes)
assert context and gl.glXMakeCurrent(probe.display, probe.window, context)
gl.glCreateShader.argtypes = [c.c_uint]
gl.glCreateShader.restype = c.c_uint
gl.glShaderSource.argtypes = [c.c_uint, c.c_int, c.POINTER(c.c_char_p), c.POINTER(c.c_int)]
gl.glCompileShader.argtypes = [c.c_uint]
gl.glGetShaderiv.argtypes = [c.c_uint, c.c_uint, c.POINTER(c.c_int)]
gl.glGetShaderInfoLog.argtypes = [c.c_uint, c.c_int, c.POINTER(c.c_int), c.c_void_p]
gl.glDeleteShader.argtypes = [c.c_uint]
stages = {"cs_body": 0x91B9, "vs_body": 0x8B31, "tc_body": 0x8E88,
          "te_body": 0x8E87, "gs_body": 0x8DD9, "fs_body": 0x8B30}
results = []
for name, source in json.loads(Path(sys.argv[1]).read_text()).items():
    shader = gl.glCreateShader(stages[name])
    text = c.c_char_p(source.encode())
    gl.glShaderSource(shader, 1, c.byref(text), None)
    gl.glCompileShader(shader)
    status, length = c.c_int(), c.c_int()
    gl.glGetShaderiv(shader, 0x8B81, c.byref(status))
    gl.glGetShaderiv(shader, 0x8B84, c.byref(length))
    log = c.create_string_buffer(max(1, length.value))
    gl.glGetShaderInfoLog(shader, len(log), None, log)
    results.append({"stage": name, "compiled": bool(status.value), "log": log.value.decode(),
                    "gl_errors": module.drain_errors(gl)})
    gl.glDeleteShader(shader)
print(json.dumps({"renderer": module.gl_string(gl, module.GL_RENDERER), "results": results}, indent=2), flush=True)
gl.glXMakeCurrent(probe.display, 0, None)
gl.glXDestroyContext(probe.display, context)
