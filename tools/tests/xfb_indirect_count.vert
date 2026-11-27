#version 450

layout(set = 0, binding = 0, std430) buffer SeenVertices {
    uint count;
} seen;

void main() {
    atomicAdd(seen.count, 1);
    gl_Position = vec4(0.0, 0.0, 0.0, 1.0);
}
