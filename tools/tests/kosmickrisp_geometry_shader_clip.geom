#version 450
layout(triangles) in;
layout(triangle_strip, max_vertices=3) out;
layout(location=0) in vec4 vColor[];
layout(location=0) out vec4 gColor;
void main() {
    float clipv[3] = float[3](-1.0, 1.0, 1.0);
    for (int i = 0; i < 3; ++i) {
        gl_Position = gl_in[i].gl_Position;
        gl_ClipDistance[0] = clipv[i];
        gColor = vec4(1.0);
        EmitVertex();
    }
    EndPrimitive();
}
