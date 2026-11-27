#version 450
layout(points) in;
layout(points, max_vertices = 1) out;
layout(location = 0) in vec3 POSITION[];
layout(location = 1) in vec3 NORMAL[];
layout(location = 0, xfb_buffer = 0, xfb_stride = 24) out Capture {
    layout(xfb_offset = 0) vec3 position;
    layout(xfb_offset = 12) vec3 normal;
} captured;
layout(location = 2, xfb_buffer = 1, xfb_stride = 8, xfb_offset = 4) out float second;
layout(location = 3, xfb_buffer = 2, xfb_stride = 12, xfb_offset = 8) out float third;
layout(location = 4, xfb_buffer = 3, xfb_stride = 16, xfb_offset = 12) out float fourth;
void main() {
    captured.position = POSITION[0]; captured.normal = NORMAL[0];
    second = POSITION[0].x + 10; third = POSITION[0].y + 20; fourth = POSITION[0].z + 30;
    gl_Position = gl_in[0].gl_Position;
    EmitVertex(); EndPrimitive();
}
