#version 450
layout(triangles) in;
layout(triangle_strip, max_vertices=6) out;
layout(location=0) in vec4 vColor[];
layout(location=0) out vec4 gColor;
void emit_color(vec4 c) {
    for (int i = 0; i < 3; ++i) {
        gl_Position = gl_in[i].gl_Position;
        gColor = c;
        EmitVertex();
    }
    EndPrimitive();
}
void main() {
    emit_color(vec4(1,0,0,1));
    emit_color(vec4(0,1,0,1));
}
