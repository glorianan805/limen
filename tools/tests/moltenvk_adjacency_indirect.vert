#version 450
layout(location = 0) out vec2 uv;
void main() {
    const vec2 positions[3] = vec2[3](vec2(-1, -1), vec2(3, -1), vec2(-1, 3));
    int index = gl_VertexIndex - 5;
    // Neighbours must never rasterize. Wrong assembly moves them outside the
    // viewport and fails the all-blue pixel comparison in the shared fixture.
    vec2 position = index >= 0 && index < 3 ? positions[index] : vec2(10, 10);
    gl_Position = vec4(position, 0, 1);
    uv = position * 0.5 + 0.5;
}
