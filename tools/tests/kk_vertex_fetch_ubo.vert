#version 450
/* kk_vertex_fetch, constant-buffer variant: a world matrix chosen per vertex from a 64-entry
 * uniform array and a view-projection matrix, as a Direct3D 11 vertex shader reads them from a
 * constant buffer, plus the other attributes as outputs. Mode 0 clips every point; modes 1-4
 * are the same attribute checks as kk_vertex_fetch.vert. Assisted-by: LLM. */
layout(location = 0) in vec3 pos;
layout(location = 1) in vec4 nrm;
layout(location = 2) in vec2 uv;
layout(location = 3) in vec4 col;
layout(set = 0, binding = 0) uniform U { mat4 vp; mat4 world[64]; } u;
layout(push_constant) uniform P { uint mode; uint width; } pc;
layout(location = 0) out vec4 v;
layout(location = 1) out vec4 o1;
layout(location = 2) out vec4 o2;
layout(location = 3) out vec4 o3;
void main() {
    gl_PointSize = 1.0;
    o1 = vec4(0.0); o2 = vec4(0.0); o3 = vec4(0.0);
    if (pc.mode == 0u) {
        vec4 w = u.world[uint(gl_VertexIndex) & 63u] * vec4(pos, 1.0);
        vec4 c = u.vp * w;
        v = w;
        o1 = vec4(mat3(u.world[uint(gl_VertexIndex) & 63u]) * nrm.xyz, nrm.w);
        o2 = vec4(uv, c.zw);
        o3 = col;
        gl_Position = vec4(4.0 + c.x * 1e-3, 4.0 + c.y * 1e-3, 0.5 + c.z * 1e-4, 1.0);
        return;
    }
    uint i = uint(gl_VertexIndex);
    vec2 p = (vec2(float(i % pc.width), float(i / pc.width)) + 0.5) / float(pc.width) * 2.0 - 1.0;
    gl_Position = vec4(p, 0.0, 1.0);
    v = pc.mode == 1u ? vec4(pos, 7.0) : pc.mode == 2u ? nrm : pc.mode == 3u ? vec4(uv, 7.0, 7.0) : col;
}
