// SPDX-License-Identifier: MIT
// Keep Z stores inside control flow and W outside it. Converting each Z
// store before output temporaries exist reads an undefined W and loses draws,
// even with Vulkan's default zero-to-one clip convention. Assisted-by: LLM.
#version 450
layout(location=0) in vec4 color;
layout(location=0) flat out vec4 out_color;
void main() {
    vec2 p=vec2((gl_VertexIndex<<1)&2,gl_VertexIndex&2);
    gl_Position.xy=p*2.0-1.0;
    if (color.x > 0.1)
#ifdef NEGATIVE_DEPTH
        gl_Position.z=-0.5;
    else
        gl_Position.z=-0.25;
#else
        gl_Position.z=0.0;
    else
        gl_Position.z=0.5;
#endif
    gl_Position.w=1.0;
    out_color=color;
}
