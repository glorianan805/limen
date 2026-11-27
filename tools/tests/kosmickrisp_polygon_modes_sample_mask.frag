#version 450

layout(set = 0, binding = 0, std430) buffer Coverage {
    uint masks[];
} coverage;

layout(location = 0) in vec4 v_color;
layout(location = 0) out vec4 out_color;

void main() {
    ivec2 pixel = ivec2(gl_FragCoord.xy);
    if (pixel.x >= 0 && pixel.x < 64 &&
        pixel.y >= 0 && pixel.y < 64) {
        atomicOr(coverage.masks[pixel.y * 64 + pixel.x],
                 uint(gl_SampleMaskIn[0]));
    }
    out_color = v_color;
}
