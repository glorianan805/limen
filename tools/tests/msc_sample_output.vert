#version 450
layout(location=0) noperspective out vec2 coord;
void main() {
    vec2 p = vec2((gl_VertexIndex << 1) & 2, gl_VertexIndex & 2);
    coord = p;
    gl_Position = vec4((p * 2.0 - 1.0) * 2.0, 1.0, 2.0);
}
