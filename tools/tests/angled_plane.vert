#version 450
layout(push_constant) uniform Test { float angle; int mode; } test;
layout(location=0) out vec2 uv;
void main() {
    const vec2 corners[6] = vec2[6](vec2(-1,-1), vec2(1,-1), vec2(1,1),
                                  vec2(-1,-1), vec2(1,1), vec2(-1,1));
    vec2 p = corners[gl_VertexIndex] * 3.0;
    float a = radians(test.angle);
    float w = 4.0 + p.y * sin(a);
    gl_Position = vec4(p.x * 2.2, p.y * cos(a) * 2.2, w * 0.5, w);
    uv = p * 8.0;
}
