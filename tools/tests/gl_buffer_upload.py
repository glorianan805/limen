#!/usr/bin/env python3
"""Guest-only buffer upload correctness probe; no host input or timing score."""
import ctypes as c
import importlib.util
import json
import struct
from pathlib import Path


def main():
    spec = importlib.util.spec_from_file_location(
        'glx_probe', Path('/usr/local/bin/glx-capability-probe.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    probe = module.Probe()
    gl = probe.gl
    attrs = (c.c_int * 7)(module.GLX_CONTEXT_MAJOR_VERSION_ARB, 3,
                         module.GLX_CONTEXT_MINOR_VERSION_ARB, 2,
                         module.GLX_CONTEXT_PROFILE_MASK_ARB,
                         module.GLX_CONTEXT_CORE_PROFILE_BIT_ARB, 0)
    ctx = probe.create_context(probe.display, probe.config, None, True, attrs)
    assert ctx and gl.glXMakeCurrent(probe.display, probe.window, ctx)
    gl.glGenBuffers.argtypes = [c.c_int, c.POINTER(c.c_uint)]
    gl.glBindBuffer.argtypes = [c.c_uint, c.c_uint]
    gl.glBufferData.argtypes = [c.c_uint, c.c_ssize_t, c.c_void_p, c.c_uint]
    gl.glBufferSubData.argtypes = [c.c_uint, c.c_ssize_t, c.c_ssize_t, c.c_void_p]
    gl.glGetBufferSubData.argtypes = [c.c_uint, c.c_ssize_t, c.c_ssize_t, c.c_void_p]
    gl.glDeleteBuffers.argtypes = [c.c_int, c.POINTER(c.c_uint)]
    print(json.dumps({'renderer': module.gl_string(gl, module.GL_RENDERER),
                      'version': module.gl_string(gl, module.GL_VERSION)}), flush=True)
    for iteration in range(128):
        size = (65537, 1048577, 8388609, 257)[iteration % 4]
        value = iteration % 251
        data = c.create_string_buffer(bytes([value]) * size, size)
        buffer = c.c_uint()
        gl.glGenBuffers(1, c.byref(buffer))
        gl.glBindBuffer(0x8892, buffer.value)
        gl.glBufferData(0x8892, size, data, 0x88E0)
        assert gl.glGetError() == 0, ('BufferData', iteration)
        offset = size // 3
        update = c.create_string_buffer(bytes([255 - value]) * (size - offset), size - offset)
        gl.glBufferSubData(0x8892, offset, size - offset, update)
        assert gl.glGetError() == 0, ('BufferSubData', iteration)
        read = c.create_string_buffer(size)
        gl.glGetBufferSubData(0x8892, 0, size, read)
        assert gl.glGetError() == 0, ('read', iteration)
        assert read.raw == data.raw[:offset] + update.raw, ('contents', iteration)
        gl.glDeleteBuffers(1, c.byref(buffer))
        if iteration % 16 == 0:
            print('UPLOAD_PROGRESS', iteration, flush=True)
    print('UPLOAD_PASS 128', flush=True)
    # Keep draws using previous storage in flight while orphaning the same
    # buffer, as WebRender does. Read back only after this sequence.
    signatures = {
        'glCreateShader': ([c.c_uint], c.c_uint),
        'glShaderSource': ([c.c_uint, c.c_int, c.POINTER(c.c_char_p), c.c_void_p], None),
        'glCompileShader': ([c.c_uint], None),
        'glGetShaderiv': ([c.c_uint, c.c_uint, c.POINTER(c.c_int)], None),
        'glCreateProgram': ([], c.c_uint),
        'glAttachShader': ([c.c_uint, c.c_uint], None),
        'glLinkProgram': ([c.c_uint], None),
        'glGetProgramiv': ([c.c_uint, c.c_uint, c.POINTER(c.c_int)], None),
        'glUseProgram': ([c.c_uint], None),
        'glGenVertexArrays': ([c.c_int, c.POINTER(c.c_uint)], None),
        'glBindVertexArray': ([c.c_uint], None),
        'glGetAttribLocation': ([c.c_uint, c.c_char_p], c.c_int),
        'glEnableVertexAttribArray': ([c.c_uint], None),
        'glVertexAttribPointer': ([c.c_uint, c.c_int, c.c_uint, c.c_ubyte, c.c_int, c.c_void_p], None),
        'glDrawArraysInstanced': ([c.c_uint, c.c_int, c.c_int, c.c_int], None),
        'glReadPixels': ([c.c_int, c.c_int, c.c_int, c.c_int, c.c_uint, c.c_uint, c.c_void_p], None),
    }
    for name, (arguments, result) in signatures.items():
        function = getattr(gl, name)
        function.argtypes, function.restype = arguments, result
    shaders = []
    for stage, text in [(0x8B31, b'#version 150\nin vec2 position; void main(){gl_Position=vec4(position,0,1);}'),
                        (0x8B30, b'#version 150\nout vec4 color; void main(){color=vec4(1,0,0,1);}')]:
        shader = gl.glCreateShader(stage)
        source = c.c_char_p(text)
        gl.glShaderSource(shader, 1, c.byref(source), None)
        gl.glCompileShader(shader)
        status = c.c_int()
        gl.glGetShaderiv(shader, 0x8B81, c.byref(status))
        assert status.value, ('shader compilation', stage)
        shaders.append(shader)
    program = gl.glCreateProgram()
    for shader in shaders:
        gl.glAttachShader(program, shader)
    gl.glLinkProgram(program)
    gl.glGetProgramiv(program, 0x8B82, c.byref(status))
    assert status.value, 'program link'
    gl.glUseProgram(program)
    vao = c.c_uint()
    gl.glGenVertexArrays(1, c.byref(vao))
    gl.glBindVertexArray(vao.value)
    gl.glGenBuffers(1, c.byref(buffer))
    gl.glBindBuffer(0x8892, buffer.value)
    attribute = gl.glGetAttribLocation(program, b'position')
    assert attribute >= 0
    gl.glEnableVertexAttribArray(attribute)
    gl.glVertexAttribPointer(attribute, 2, 0x1406, False, 8, None)
    triangle = struct.pack('6f', -1, -1, 3, -1, -1, 3)
    for iteration in range(512):
        size = (65537, 1048577, 2097153)[iteration % 3]
        data = c.create_string_buffer(triangle + bytes(size - len(triangle)), size)
        gl.glBufferData(0x8892, size, data, 0x88E0)
        gl.glBufferSubData(0x8892, 0, len(triangle), c.c_char_p(triangle))
        gl.glDrawArraysInstanced(4, 0, 3, 4)
        if iteration % 8 == 0:
            gl.glFlush()
        assert gl.glGetError() == 0, ('in-flight upload', iteration)
    gl.glFinish()
    pixel = (c.c_ubyte * 4)()
    gl.glReadPixels(0, 0, 1, 1, 0x1908, 0x1401, pixel)
    assert list(pixel)[:3] == [255, 0, 0], ('final raster', list(pixel))
    assert gl.glGetError() == 0
    print('INFLIGHT_UPLOAD_PASS 512; final raster red', flush=True)


if __name__ == '__main__':
    main()
