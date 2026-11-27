#version 450
// SLOW spins before writing, for the render pass that produces the texture.
// READ takes the value from the storage buffer in the fragment stage instead.
layout(push_constant) uniform P { uint value; uint spins; uint zero; } pc;
#ifdef READ
layout(set = 0, binding = 0) readonly buffer B { uint v[]; } b;
#endif
layout(location = 0) flat in uint value;
layout(location = 0) out vec4 color;
void main() {
    uint v = value;
#ifdef SLOW
    uint x = uint(gl_FragCoord.x);
#ifdef READ
    const uint spins = pc.spins >> 12; // this variant covers 64x64 pixels, not one
#else
    const uint spins = pc.spins;
#endif
    for (uint i = 0u; i < spins; i++)
        x = x * 1664525u + 1013904223u;
    v += x & pc.zero;
#endif
#ifdef READ
    // Read the buffer after spinning: a copy that overtakes this pass shows here.
    v = b.v[0] + (v & pc.zero);
#endif
    color = vec4(float(v & 255u) / 255.0, float((v >> 8) & 255u) / 255.0, 0.25, 1.0);
}
