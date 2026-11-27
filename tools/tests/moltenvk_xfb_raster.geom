#version 450
layout(triangles) in;
layout(triangle_strip, max_vertices = 3) out;
layout(location = 0) in vec2 in_uv[];
layout(location = 0, xfb_buffer = 0, xfb_stride = 8, xfb_offset = 0) out vec2 uv;
void main() {
    for (int i = 0; i < 3; ++i) {
        gl_Position = gl_in[i].gl_Position;
        uv = in_uv[i];
        EmitVertex();
    }
    EndPrimitive();
}
