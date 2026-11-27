#version 450
layout(triangles) in;
layout(points, max_vertices = 1) out;
layout(set = 0, binding = 1, std140) uniform Transform {
    uint words[12];
} transforms[2];
void main() {
    gl_Position = gl_in[0].gl_Position;
    gl_Position.z = uintBitsToFloat(transforms[gl_PrimitiveIDIn % 2].words[0]);
    EmitVertex();
    EndPrimitive();
}
