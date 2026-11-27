#version 450
layout(triangles) in;
layout(line_strip, max_vertices=4) out;
layout(location=0) in vec4 vColor[];
layout(location=0) out vec4 gColor;
void main() {
    for (int i = 0; i < 3; ++i) {
        gl_Position = gl_in[i].gl_Position;
        gColor = vec4(1.0);
        EmitVertex();
    }
    gl_Position = gl_in[0].gl_Position;
    gColor = vec4(1.0);
    EmitVertex();
    EndPrimitive();
}
