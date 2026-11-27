#version 450
layout(points) in;
layout(points, max_vertices = 2) out;
layout(location = 0) in vec3 POSITION[];
layout(location = 1) in vec3 NORMAL[];
layout(location = 0, xfb_buffer = 0, xfb_stride = 24, xfb_offset = 0) out vec3 position;
layout(location = 1, xfb_buffer = 0, xfb_stride = 24, xfb_offset = 12) out vec3 normal;
void main() {
    int count = POSITION[0].x < 2 ? 2 : POSITION[0].x < 8 ? 0 : 1;
    for (int i = 0; i < count; ++i) {
        position = POSITION[0]; normal = NORMAL[0];
        gl_Position = gl_in[0].gl_Position;
        EmitVertex();
    }
    EndPrimitive();
}
