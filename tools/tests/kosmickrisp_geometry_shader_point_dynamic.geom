#version 450
layout(points) in;
layout(points, max_vertices=1) out;
layout(location=0) in vec4 vColor[];
layout(location=0) out vec4 gColor;
void main() {
    if (gl_in[0].gl_Position.x < 10.0) {
        gl_Position = gl_in[0].gl_Position;
        gl_PointSize = 3.0;
        gColor = vColor[0];
        EmitVertex();
    }
    EndPrimitive();
}
