#version 450
#ifdef LIMEN_TESS_DRAW_ID_COLOURS
#extension GL_ARB_shader_draw_parameters : require
#endif
layout(location=0) out vec4 color;
void main() {
    vec2 pos[3]=vec2[3](vec2(-0.10,-0.8),vec2(0.10,-0.8),vec2(0.0,0.8));
    gl_Position=vec4(pos[gl_VertexIndex]+vec2(-0.875+0.25*gl_InstanceIndex,0.0),0.5,1.0);
    color=vec4(float(gl_InstanceIndex+1)/8.0,1.0,0.0,1.0);
#ifdef LIMEN_TESS_DRAW_ID_COLOURS
    color.r=float(gl_DrawIDARB+1)/64.0;
#endif
}
