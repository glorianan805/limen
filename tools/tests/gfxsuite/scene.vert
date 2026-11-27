#version 450
/* gfxsuite scene vertex shader. Assisted-by: LLM. */
layout(location = 0) in vec3 pos;
layout(location = 1) in vec3 nrm;
layout(location = 2) in vec2 uv;
layout(set = 0, binding = 0) uniform U { mat4 vp; vec4 tint; } u;
layout(set = 0, binding = 1) readonly buffer I { mat4 m[]; } inst;
layout(push_constant) uniform P { uint index; uint loops; float scale; uint mode; } pc;
layout(location = 0) out vec3 vn;
layout(location = 1) out vec2 vuv;
void main() {
   mat4 m = inst.m[(pc.index + uint(gl_InstanceIndex)) & 4095u];
   vec4 w = m * vec4(pos.xy * pc.scale, pos.z, 1.0);
   for (uint i = 0u; i < pc.loops; i++)
      w.xy += inst.m[(pc.index + i) & 4095u][3].xy * 1e-6;
   vn = mat3(m) * nrm;
   vuv = uv;
   gl_Position = u.vp * w;
}
