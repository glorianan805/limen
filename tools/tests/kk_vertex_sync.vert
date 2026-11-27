#version 450
// MODE selects where the vertex stage reads its value from.
layout(set = 0, binding = 0) readonly buffer B { uint v[]; } b;
layout(set = 0, binding = 1) uniform sampler2D t;
layout(push_constant) uniform P { uint value; uint spins; uint zero; } pc;
#if MODE == 1
layout(location = 0) in uint a;
#elif MODE == 4
layout(location = 0) in vec2 p;
#endif
layout(location = 0) flat out uint value;
void main() {
#if MODE == 4
    gl_Position = vec4(p, 0.0, 1.0);
#else
    gl_Position = vec4(float((gl_VertexIndex << 1) & 2) * 2.0 - 1.0, float(gl_VertexIndex & 2) * 2.0 - 1.0, 0.0, 1.0);
#endif
#if MODE == 0
    value = b.v[0];
#elif MODE == 1
    value = a;
#elif MODE == 2
    value = uint(gl_InstanceIndex);
#elif MODE == 3
    vec4 c = texelFetch(t, ivec2(0), 0);
    value = uint(c.r * 255.0 + 0.5) | (uint(c.g * 255.0 + 0.5) << 8);
#else
    value = pc.value;
#endif
}
