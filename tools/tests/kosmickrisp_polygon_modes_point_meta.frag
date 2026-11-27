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
    if (pc.color_mode == 2u) {
        if (gl_PrimitiveID == 0)
            out_color = vec4(1.0, 0.0, 0.0, 1.0);
        else if (gl_PrimitiveID == 1)
            out_color = vec4(0.0, 1.0, 0.0, 1.0);
        else
            out_color = vec4(0.0, 0.0, 1.0, 1.0);
    } else if (pc.color_mode == 3u) {
        out_color = vec4(gl_PointCoord, 0.0, 1.0);
    } else {
        out_color = v_color;
    }
}
