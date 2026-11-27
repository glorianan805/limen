#version 450
#ifndef SPARSE_PRIMITIVE
#define SPARSE_PRIMITIVE 1024
#endif
layout(points) in;
layout(points, max_vertices = 1) out;
layout(location = 0) in vec3 POSITION[];
layout(location = 1) in vec3 NORMAL[];
layout(location = 0, xfb_buffer = 0, xfb_stride = 24, xfb_offset = 0) out vec3 position;
layout(location = 1, xfb_buffer = 0, xfb_stride = 24, xfb_offset = 12) out vec3 normal;
void main() {
    // Output capacity holds one record. The first 1,024 empty invocations
    // must not consume that capacity or stop later input execution.
#ifdef DENSE_CAPTURE
    {
#else
    if (gl_PrimitiveIDIn == SPARSE_PRIMITIVE) {
#endif
        position = POSITION[0]; normal = NORMAL[0];
        gl_Position = vec4(0, 0, 0, 1);
        EmitVertex(); EndPrimitive();
    }
}
