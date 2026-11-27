#version 450
layout(lines_adjacency) in;
layout(line_strip, max_vertices=2) out;
layout(location=0) in vec4 vColor[];
layout(location=0) out vec4 gColor;
void main() {
    gl_Position = gl_in[1].gl_Position; gColor = vec4(1.0); EmitVertex();
    gl_Position = gl_in[2].gl_Position; gColor = vec4(1.0); EmitVertex();
    EndPrimitive();
}
