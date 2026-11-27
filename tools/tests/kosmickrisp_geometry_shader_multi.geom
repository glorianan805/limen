#version 450
layout(triangles) in;
layout(triangle_strip, max_vertices=6) out;
layout(location=0) in vec4 vColor[];
layout(location=0) out vec4 gColor;
void emit_tri(vec4 color, float scale) {
    for (int i = 0; i < 3; ++i) {
        gl_Position = vec4(gl_in[i].gl_Position.xy * scale, 0.5, 1.0);
        gColor = color;
        EmitVertex();
    }
    EndPrimitive();
}
void main() {
    emit_tri(vec4(1,0,0,1), 1.0);
    emit_tri(vec4(0,1,0,1), 0.5);
}
