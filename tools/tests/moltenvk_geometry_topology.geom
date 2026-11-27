#version 450
layout(triangles) in;
layout(triangle_strip, max_vertices = 3) out;
layout(location = 0) in vec2 in_uv[];
layout(location = 0) out vec2 uv;
layout(location = 1) flat out int primitive;
void main() {
    for (int i = 0; i < 3; ++i) {
        gl_Position = gl_in[i].gl_Position;
        uv = in_uv[i];
        primitive = gl_PrimitiveIDIn;
        EmitVertex();
    }
    EndPrimitive();
}
