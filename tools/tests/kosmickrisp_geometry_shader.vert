#version 450
const vec4 pos[6] = vec4[6](
    vec4(-0.70, -0.60, 0.5, 1.0),
    vec4( 0.70, -0.60, 0.5, 1.0),
    vec4( 0.00,  0.70, 0.5, 1.0),
    vec4(-0.85,  0.00, 0.5, 1.0),
    vec4( 0.85,  0.00, 0.5, 1.0),
    vec4( 0.00, -0.85, 0.5, 1.0)
);
layout(location=0) out vec4 vColor;
void main() {
    gl_Position = pos[gl_VertexIndex % 6];
    vColor = vec4(float((gl_VertexIndex + 1) & 1),
                  float((gl_VertexIndex + 1) & 2) * 0.5,
                  float((gl_VertexIndex + 1) & 4) * 0.25, 1.0);
}
