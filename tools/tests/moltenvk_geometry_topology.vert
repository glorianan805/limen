#version 450
layout(location = 0) out vec2 uv;
void main() {
#if TEST_TOPOLOGY == 3
    const vec2 positions[6] = vec2[6](vec2(-1,-1),vec2(1,-1),vec2(-1,1),
                                    vec2(-1,1),vec2(1,-1),vec2(1,1));
#elif TEST_TOPOLOGY == 4
    const vec2 positions[4] = vec2[4](vec2(-1,-1),vec2(1,-1),vec2(-1,1),vec2(1,1));
#else
    const vec2 positions[4] = vec2[4](vec2(-1,-1),vec2(1,-1),vec2(1,1),vec2(-1,1));
#endif
    int index = gl_VertexIndex - 5;
    vec2 p = index >= 0 && index < positions.length() ? positions[index] : vec2(10,10);
    gl_Position = vec4(p, 0, 1);
    uv = p * 0.5 + 0.5;
}
