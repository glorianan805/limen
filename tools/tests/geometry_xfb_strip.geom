#version 450
layout(triangles) in;
layout(triangle_strip, max_vertices = 4) out;
layout(location = 0) in vec3 POSITION[];
layout(location = 1) in vec3 NORMAL[];
layout(location = 0, xfb_buffer = 0, xfb_stride = 24, xfb_offset = 0) out vec3 position;
layout(location = 1, xfb_buffer = 0, xfb_stride = 24, xfb_offset = 12) out vec3 normal;
layout(location = 2, xfb_buffer = 1, xfb_stride = 8, xfb_offset = 4) out float second;
layout(location = 3, xfb_buffer = 2, xfb_stride = 12, xfb_offset = 8) out float third;
layout(location = 4, xfb_buffer = 3, xfb_stride = 16, xfb_offset = 12) out float fourth;
void main() {
    for (int v = 0; v < 4; ++v) {
        int i = v % 3;
        position = POSITION[i]; normal = NORMAL[i];
        second = position.x + 10; third = position.y + 20; fourth = position.z + 30;
        gl_Position = gl_in[i].gl_Position;
        EmitVertex();
    }
    EndPrimitive();
}
