#version 450
layout(push_constant) uniform Test { float angle; int mode; } test;
layout(set=0,binding=0) uniform sampler2D tiles;
layout(location=0) in vec2 uv;
layout(location=0) out vec4 color;
void main() {
    // Derivatives execute uniformly, including helper invocations at triangle edges.
    vec2 dx = dFdxFine(uv), dy = dFdyFine(uv);
    vec2 fw = fwidth(uv);
    vec2 grid = abs(fract(uv - 0.5) - 0.5) / max(fw, vec2(1e-6));
    float line = 1.0 - min(min(grid.x, grid.y), 1.0);
    if (test.mode == 0) color = vec4(vec3(line), 1);
    else if (test.mode == 1) color = texture(tiles, uv);
    else if (test.mode == 2) color = textureGrad(tiles, uv, dx, dy);
    else if (test.mode == 3) color = textureLod(tiles, uv, 2.0);
    else color = vec4(abs(dx.x), abs(dy.y), abs(dy.x), 1);
}
