#version 450
#ifndef LAST_PRIMITIVE
#define LAST_PRIMITIVE 0
#endif
layout(location = 0) out vec2 uv;
void main() {
    const vec2 positions[3] = vec2[3](vec2(-1, -1), vec2(3, -1), vec2(-1, 3));
    int index = gl_VertexIndex - 5 - LAST_PRIMITIVE;
    // Only the final primitive covers the target. With LAST_PRIMITIVE=131070
    // it lies beyond the fork's 128-Ki-vertex indirect conversion allocation.
    // All earlier primitives degenerate outside the viewport. No vertex buffer
    // bounds can be used to infer this GPU-produced draw's count.
    vec2 position = index >= 0 && index <= 4 && (index & 1) == 0
        ? positions[index / 2] : vec2(10, 10);
    gl_Position = vec4(position, 0, 1);
    uv = position * 0.5 + 0.5;
}
