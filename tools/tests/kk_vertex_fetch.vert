#version 450
/* kk_vertex_fetch vertex shader. Mode 0 times the fetch: every attribute feeds a position
 * outside the clip volume, so the points are clipped and almost no fragment work runs.
 * Modes 1-4 write one attribute per vertex into a pixel of a WIDTH-wide float target.
 * Assisted-by: LLM. */
layout(location = 0) in vec3 pos;
layout(location = 1) in vec4 nrm;
layout(location = 2) in vec2 uv;
layout(location = 3) in vec4 col;
layout(push_constant) uniform P { uint mode; uint width; } pc;
layout(location = 0) out vec4 v;
void main() {
    gl_PointSize = 1.0;
    if (pc.mode == 0u) {
        v = vec4(pos, 1.0) * 0.25 + nrm * 0.25 + vec4(uv, 0.0, 0.0) * 0.25 + col * 0.25;
        gl_Position = vec4(4.0 + v.x, 4.0 + v.y, v.z, 1.0);
        return;
    }
    uint i = uint(gl_VertexIndex);
    vec2 p = (vec2(float(i % pc.width), float(i / pc.width)) + 0.5) / float(pc.width) * 2.0 - 1.0;
    gl_Position = vec4(p, 0.0, 1.0);
    v = pc.mode == 1u ? vec4(pos, 7.0) : pc.mode == 2u ? nrm : pc.mode == 3u ? vec4(uv, 7.0, 7.0) : col;
}
