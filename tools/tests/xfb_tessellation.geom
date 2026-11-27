#version 450
#ifndef INPUT
#define INPUT triangles
#define OUTPUT triangle_strip
#define VERTICES 3
#endif
layout(INPUT) in;
layout(OUTPUT, max_vertices=VERTICES) out;
layout(location=0) in vec3 POSITION[];
layout(location=1) in vec3 NORMAL[];
#ifdef NO_XFB
layout(location=0) out vec3 position;
layout(location=1) out vec3 normal;
#else
layout(location=0, xfb_buffer=0, xfb_stride=24, xfb_offset=0) out vec3 position;
layout(location=1, xfb_buffer=0, xfb_stride=24, xfb_offset=12) out vec3 normal;
#endif
void main() {
    for (int i=0; i<VERTICES; ++i) {
        position = POSITION[i]; normal = NORMAL[i];
        gl_Position = gl_in[i].gl_Position;
        EmitVertex();
    }
    EndPrimitive();
}
