#version 450

layout(push_constant) uniform Push {
    vec4 position[3];
    vec4 color;
    vec4 clip_plane;
    uint color_mode;
} pc;

layout(location = 0) in vec4 v_color;
layout(location = 0) out vec4 out_color;

void main() {
    out_color = v_color;
}
