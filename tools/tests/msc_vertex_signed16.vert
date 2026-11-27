#version 450
// Assisted-by: LLM. Negative16-bit format components must sign-extend to the
// supported32-bit shader interface before arithmetic.
layout(location=0) in ivec4 color;
layout(location=0) flat out vec4 out_color;
void main() {
    vec2 p=vec2((gl_VertexIndex<<1)&2,gl_VertexIndex&2);
    gl_Position=vec4(p*2.0-1.0,0.0,1.0);
    out_color=vec4(ivec4(color)+ivec4(16384))/32768.0;
}
