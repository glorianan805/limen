#version 450
layout(triangles) in;
layout(points, max_vertices=3) out;
layout(location=0) in vec4 vColor[];
layout(location=0) out vec4 gColor;
void main() {
    for (int i = 0; i < 3; ++i) {
        gl_Position = gl_in[i].gl_Position;
        gl_PointSize = 3.0;
        gColor = vColor[i];
        EmitVertex();
    }
    EndPrimitive();
}
