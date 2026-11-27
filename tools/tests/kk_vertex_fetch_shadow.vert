#version 450
/* kk_vertex_fetch, shadow-pass variant: position only, transformed by a per-vertex world matrix
 * and a view-projection matrix from a uniform buffer, no other outputs. Mode 0 clips every
 * point; modes 1-4 are the attribute checks of kk_vertex_fetch.vert. Assisted-by: LLM. */
layout(location = 0) in vec3 pos;
layout(location = 1) in vec4 nrm;
layout(location = 2) in vec2 uv;
layout(location = 3) in vec4 col;
layout(set = 0, binding = 0) uniform U { mat4 vp; mat4 world[64]; } u;
layout(push_constant) uniform P { uint mode; uint width; } pc;
layout(location = 0) out vec4 v;
void main() {
    gl_PointSize = 1.0;
    if (pc.mode == 0u) {
        vec4 c = u.vp * (u.world[uint(gl_VertexIndex) & 63u] * vec4(pos, 1.0));
        v = vec4(0.0);
        gl_Position = vec4(4.0 + c.x * 1e-3, 4.0 + c.y * 1e-3, 0.5 + c.z * 1e-4, 1.0);
        return;
    }
    uint i = uint(gl_VertexIndex);
    vec2 p = (vec2(float(i % pc.width), float(i / pc.width)) + 0.5) / float(pc.width) * 2.0 - 1.0;
    gl_Position = vec4(p, 0.0, 1.0);
    v = pc.mode == 1u ? vec4(pos, 7.0) : pc.mode == 2u ? nrm : pc.mode == 3u ? vec4(uv, 7.0, 7.0) : col;
}
