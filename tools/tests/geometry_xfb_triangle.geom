#version 450
layout(triangles) in;
layout(triangle_strip, max_vertices = 3) out;
layout(location = 0) in vec3 POSITION[];
layout(location = 1) in vec3 NORMAL[];
layout(location = 0, component = 0, xfb_buffer = 0, xfb_stride = 24, xfb_offset = 0) out float x;
layout(location = 0, component = 1, xfb_buffer = 0, xfb_stride = 24, xfb_offset = 4) out float y;
layout(location = 0, component = 2, xfb_buffer = 0, xfb_stride = 24, xfb_offset = 8) out float z;
layout(location = 0, component = 3, xfb_buffer = 0, xfb_stride = 24, xfb_offset = 12) out float nx;
layout(location = 1, component = 0, xfb_buffer = 0, xfb_stride = 24, xfb_offset = 16) out float ny;
layout(location = 1, component = 1, xfb_buffer = 0, xfb_stride = 24, xfb_offset = 20) out float nz;
void main() {
    for (int vertex = 0; vertex < 3; ++vertex) {
        x = POSITION[vertex].x; y = POSITION[vertex].y; z = POSITION[vertex].z;
        nx = NORMAL[vertex].x; ny = NORMAL[vertex].y; nz = NORMAL[vertex].z;
        EmitVertex();
    }
    EndPrimitive();
}
