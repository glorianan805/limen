#version 450
#extension GL_ARB_shader_draw_parameters : require
layout(set = 0, binding = 0, std430) buffer Output { uint values[]; } output_data;
void main() {
    output_data.values[gl_VertexIndex] = gl_DrawIDARB;
    gl_Position = vec4(0.0, 0.0, 0.0, 1.0);
}
