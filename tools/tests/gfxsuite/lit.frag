#version 450
layout(location = 0) in vec3 vn;
layout(location = 1) in vec2 vuv;
layout(set = 0, binding = 0) uniform U { mat4 vp; vec4 tint; } u;
layout(set = 0, binding = 2) uniform sampler2D tex;
layout(push_constant) uniform P { uint index; uint loops; float scale; uint mode; } pc;
layout(location = 0) out vec4 color;
void main() {
   vec4 c = u.tint * (0.5 + 0.5 * max(dot(normalize(vn), vec3(0.0, 0.0, 1.0)), 0.0));
   if (pc.mode >= 1u) c *= texture(tex, vuv * 4.0);
   if (pc.mode >= 2u) for (int i = 0; i < 8; i++) c += 0.01 * texture(tex, vuv * float(i + 2));
   color = c;
}
