#version 450
#ifdef TEST_TRIANGLES
layout(triangles) in;
layout(triangle_strip, max_vertices = 3) out;
#else
layout(points) in;
layout(points, max_vertices = 1) out;
#endif
layout(location = 0) in vec3 POSITION[];
layout(location = 1) in vec3 NORMAL[];
layout(location = 0, xfb_buffer = 0, xfb_stride = 24, xfb_offset = 0) out vec3 position;
layout(location = 1, xfb_buffer = 0, xfb_stride = 24, xfb_offset = 12) out vec3 normal;
layout(location = 2, xfb_buffer = 1, xfb_stride = 8, xfb_offset = 4) out float second;
layout(location = 3, xfb_buffer = 2, xfb_stride = 12, xfb_offset = 8) out float third;
layout(location = 4, xfb_buffer = 3, xfb_stride = 16, xfb_offset = 12) out float fourth;
void main() {
#ifdef TEST_TRIANGLES
    for (int i = 0; i < 3; ++i) {
#else
    int i = 0;
    {
#endif
        position = POSITION[i]; normal = NORMAL[i];
        second = POSITION[i].x + 10; third = POSITION[i].y + 20; fourth = POSITION[i].z + 30;
        EmitVertex();
    }
    EndPrimitive();
}
