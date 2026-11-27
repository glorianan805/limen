#!/usr/bin/env python3
"""Offscreen runtime-operand fp64 ties/subnormal regression through guest GL.

No timing. uint buffer inputs prevent the GLSL frontend folding the arithmetic.
"""
import ctypes as c
import importlib.util
import json
from pathlib import Path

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
prototypes = {
    "glCreateShader": ([c.c_uint], c.c_uint),
    "glShaderSource": ([c.c_uint, c.c_int, c.POINTER(c.c_char_p), c.POINTER(c.c_int)], None),
    "glCompileShader": ([c.c_uint], None),
    "glGetShaderiv": ([c.c_uint, c.c_uint, c.POINTER(c.c_int)], None),
    "glGetShaderInfoLog": ([c.c_uint, c.c_int, c.POINTER(c.c_int), c.c_void_p], None),
    "glCreateProgram": ([], c.c_uint), "glAttachShader": ([c.c_uint, c.c_uint], None),
    "glLinkProgram": ([c.c_uint], None),
    "glGetProgramiv": ([c.c_uint, c.c_uint, c.POINTER(c.c_int)], None),
    "glGetProgramInfoLog": ([c.c_uint, c.c_int, c.POINTER(c.c_int), c.c_void_p], None),
    "glUseProgram": ([c.c_uint], None),
    "glGenBuffers": ([c.c_int, c.POINTER(c.c_uint)], None),
    "glBindBuffer": ([c.c_uint, c.c_uint], None),
    "glBufferData": ([c.c_uint, c.c_ssize_t, c.c_void_p, c.c_uint], None),
    "glBindBufferBase": ([c.c_uint, c.c_uint, c.c_uint], None),
    "glDispatchCompute": ([c.c_uint, c.c_uint, c.c_uint], None),
    "glMemoryBarrier": ([c.c_uint], None),
    "glGetBufferSubData": ([c.c_uint, c.c_ssize_t, c.c_ssize_t, c.c_void_p], None),
}
for name, (args, result) in prototypes.items():
    getattr(gl, name).argtypes, getattr(gl, name).restype = args, result
source = c.c_char_p(b'''#version 430
layout(local_size_x=1) in;
layout(std430,binding=0) readonly buffer Inputs { uint words[]; } input_data;
layout(std430,binding=1) writeonly buffer Outputs { uint words[]; } output_data;
void main() {
    uint i=gl_GlobalInvocationID.x, b=i*5u;
    double a=packDouble2x32(uvec2(input_data.words[b],input_data.words[b+1u]));
    double v=packDouble2x32(uvec2(input_data.words[b+2u],input_data.words[b+3u]));
    double r=input_data.words[b+4u]==0u ? a+v : a*v;
    uvec2 bits=unpackDouble2x32(r);
    output_data.words[i*2u]=bits.x; output_data.words[i*2u+1u]=bits.y;
}''')
shader = gl.glCreateShader(0x91B9)
gl.glShaderSource(shader, 1, c.byref(source), None)
gl.glCompileShader(shader)
status = c.c_int()
gl.glGetShaderiv(shader, 0x8B81, c.byref(status))
log = c.create_string_buffer(16384)
gl.glGetShaderInfoLog(shader, len(log), None, log)
assert status.value, log.value.decode()
program = gl.glCreateProgram()
gl.glAttachShader(program, shader)
gl.glLinkProgram(program)
gl.glGetProgramiv(program, 0x8B82, c.byref(status))
gl.glGetProgramInfoLog(program, len(log), None, log)
assert status.value, log.value.decode()
cases = [
    ("halfway-even", 0x3ff0000000000000, 0x3ca0000000000000, 0, 0x3ff0000000000000),
    ("subnormal-halfway-odd", 0x0010000000000000, 0x3fe0000000000003, 1, 0x0008000000000002),
]
words = [word for _, a, b, op, _ in cases for word in (a & 0xffffffff, a >> 32, b & 0xffffffff, b >> 32, op)]
inputs = (c.c_uint * len(words))(*words)
output = (c.c_uint * (len(cases)*2))()
buffers = (c.c_uint * 2)()
gl.glGenBuffers(2, buffers)
for binding, data in enumerate((inputs, output)):
    gl.glBindBuffer(0x90D2, buffers[binding])
    gl.glBufferData(0x90D2, c.sizeof(data), data, 0x88E8)
    gl.glBindBufferBase(0x90D2, binding, buffers[binding])
gl.glUseProgram(program)
gl.glDispatchCompute(len(cases), 1, 1)
gl.glMemoryBarrier(0x2000 | 0x200)
gl.glBindBuffer(0x90D2, buffers[1])
gl.glGetBufferSubData(0x90D2, 0, c.sizeof(output), output)
errors = module.drain_errors(gl)
results = []
for i, (name, _, _, _, expected) in enumerate(cases):
    actual = int(output[i*2]) | int(output[i*2+1]) << 32
    results.append({"case": name, "actual": f"{actual:016x}", "expected": f"{expected:016x}", "pass": actual == expected})
print(json.dumps({"renderer": module.gl_string(gl, module.GL_RENDERER), "gl_errors": errors, "results": results}, indent=2), flush=True)
gl.glXMakeCurrent(probe.display, 0, None)
gl.glXDestroyContext(probe.display, context)
raise SystemExit(bool(errors or any(not item["pass"] for item in results)))
