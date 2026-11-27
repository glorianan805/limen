#version 450

layout(push_constant) uniform Push {
    vec4 position[3];
    vec4 color;
    vec4 clip_plane;
    uint color_mode;
} pc;

layout(location = 0) out vec4 v_color;

void main() {
    uint local_vertex = uint(gl_VertexIndex) % 3u;
    uint primitive = uint(gl_VertexIndex) / 3u;
    if (pc.color_mode == 4u && (primitive % 3u) == 1u) {
        if (local_vertex == 1u)
            local_vertex = 2u;
        else if (local_vertex == 2u)
            local_vertex = 1u;
    }

    gl_Position = pc.position[local_vertex];
    gl_ClipDistance[0] = dot(pc.clip_plane, gl_Position);
    const vec4 vertex_colors[3] = vec4[3](
        vec4(1.0, 0.0, 0.0, 1.0),
        vec4(0.0, 1.0, 0.0, 1.0),
        vec4(0.0, 0.0, 1.0, 1.0));
    v_color = pc.color_mode != 0
        ? vertex_colors[local_vertex]
        : pc.color;
}
