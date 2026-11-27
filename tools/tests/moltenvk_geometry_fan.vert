#version 450
layout(location = 0) out vec2 uv;
void main() {
    const vec2 positions[4] = vec2[4](vec2(-1, -1), vec2(1, -1),
                                    vec2(1, 1), vec2(-1, 1));
    int index = gl_VertexIndex - 5;
    vec2 position = index >= 0 && index < 4 ? positions[index] : vec2(10, 10);
    gl_Position = vec4(position, 0, 1);
    uv = position * 0.5 + 0.5;
}
