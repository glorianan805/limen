#version 450
#ifndef NO_INPUT
layout(location=0) in vec4 color;
#endif
layout(location=0) flat out vec4 out_color;
void main() {
    vec2 p=vec2((gl_VertexIndex<<1)&2,gl_VertexIndex&2);
    gl_Position=vec4(p*2.0-1.0,0.0,1.0);
#ifdef NO_INPUT
    out_color=vec4(0.25,0.5,0.75,1.0);
#else
    out_color=color;
#endif
}
