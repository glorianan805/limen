#version 450
layout(points) in;
layout(points, max_vertices = 1) out;
layout(location = 0) in vec3 POSITION[];
layout(location = 1) in vec3 NORMAL[];
#if TEST_NESTED_STRUCT
struct Value { vec3 vector; };
struct Record { Value values[2]; };
#elif TEST_NESTED_MATRIX
struct Record { mat2x3 values; };
#else
struct Record { vec3 values[2]; };
#endif
layout(location = 0, xfb_buffer = 0, xfb_stride = 24) out Capture {
    layout(xfb_offset = 0) Record record;
} captured;
layout(location = 2, xfb_buffer = 1, xfb_stride = 8, xfb_offset = 4) out float second;
layout(location = 3, xfb_buffer = 2, xfb_stride = 12, xfb_offset = 8) out float third;
layout(location = 4, xfb_buffer = 3, xfb_stride = 16, xfb_offset = 12) out float fourth;
void main() {
#if TEST_NESTED_STRUCT
    captured.record.values[0].vector = POSITION[0];
    captured.record.values[1].vector = NORMAL[0];
#else
    captured.record.values[0] = POSITION[0];
    captured.record.values[1] = NORMAL[0];
#endif
    second = POSITION[0].x + 10;
    third = POSITION[0].y + 20;
    fourth = POSITION[0].z + 30;
    gl_Position = gl_in[0].gl_Position;
    EmitVertex(); EndPrimitive();
}
