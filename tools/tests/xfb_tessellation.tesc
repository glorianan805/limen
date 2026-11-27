#version 450
#ifndef LEVEL
#define LEVEL 1.0
#endif
layout(vertices=3) out;
void main() {
    gl_out[gl_InvocationID].gl_Position = gl_in[gl_InvocationID].gl_Position;
    if (gl_InvocationID == 0) {
        gl_TessLevelInner[0] = LEVEL;
        gl_TessLevelInner[1] = LEVEL;
        for (int i=0; i<4; ++i) gl_TessLevelOuter[i] = LEVEL;
#ifdef CULLED
        gl_TessLevelOuter[0] = 0.0;
#endif
    }
}
