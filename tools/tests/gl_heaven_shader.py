#!/usr/bin/env python3
"""Reduce Heaven's mid-source extension failure; run in a disposable guest."""
import ctypes as c
import importlib.util
import json

spec = importlib.util.spec_from_file_location('probe', '/usr/local/bin/glx-capability-probe.py')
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
gl.glCreateShader.argtypes = [c.c_uint]
gl.glCreateShader.restype = c.c_uint
gl.glShaderSource.argtypes = [c.c_uint, c.c_int, c.POINTER(c.c_char_p), c.c_void_p]
gl.glCompileShader.argtypes = [c.c_uint]
gl.glGetShaderiv.argtypes = [c.c_uint, c.c_uint, c.POINTER(c.c_int)]
gl.glGetShaderInfoLog.argtypes = [c.c_uint, c.c_int, c.c_void_p, c.c_char_p]
shader = gl.glCreateShader(0x8B31)
source = c.c_char_p(b'#version 150\nvoid helper() {}\n'
                      b'#extension GL_ARB_shader_bit_encoding : enable\n'
                      b'void main() { gl_Position = vec4(0.0); }\n')
gl.glShaderSource(shader, 1, c.byref(source), None)
gl.glCompileShader(shader)
status = c.c_int()
gl.glGetShaderiv(shader, 0x8B81, c.byref(status))
log = c.create_string_buffer(2048)
gl.glGetShaderInfoLog(shader, len(log), None, log)
print(json.dumps({'compiled': bool(status.value), 'log': log.value.decode(),
                  'renderer': module.gl_string(gl, module.GL_RENDERER)}))
