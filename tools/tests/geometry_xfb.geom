#version 450
layout(points) in;
layout(points, max_vertices = 1) out;
layout(location = 0) in vec3 POSITION[];
layout(location = 1) in vec3 NORMAL[];
layout(location = 0, component = 0, xfb_buffer = 0, xfb_stride = 24, xfb_offset = 0) out float x;
layout(location = 0, component = 1, xfb_buffer = 0, xfb_stride = 24, xfb_offset = 4) out float y;
layout(location = 0, component = 2, xfb_buffer = 0, xfb_stride = 24, xfb_offset = 8) out float z;
layout(location = 0, component = 3, xfb_buffer = 0, xfb_stride = 24, xfb_offset = 12) out float nx;
layout(location = 1, component = 0, xfb_buffer = 0, xfb_stride = 24, xfb_offset = 16) out float ny;
layout(location = 1, component = 1, xfb_buffer = 0, xfb_stride = 24, xfb_offset = 20) out float nz;
void main() {
    x = POSITION[0].x; y = POSITION[0].y; z = POSITION[0].z;
    nx = NORMAL[0].x; ny = NORMAL[0].y; nz = NORMAL[0].z;
    EmitVertex();
}
