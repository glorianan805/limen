#version 450
layout(location = 0) in vec3 vn;
layout(location = 1) in vec2 vuv;
layout(set = 0, binding = 0) uniform U { mat4 vp; vec4 tint; } u;
layout(set = 0, binding = 2) uniform sampler2D tex;
layout(location = 0) out vec4 color;
void main() {
   vec4 c = texture(tex, vuv * 4.0);
   if (c.a < 0.5) discard;
   color = c * u.tint + vec4(vn * 0.0, 0.0);
}
