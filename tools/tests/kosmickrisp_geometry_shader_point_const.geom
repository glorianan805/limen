#version 450
layout(points) in;
layout(points, max_vertices=1) out;
layout(location=0) in vec4 vColor[];
layout(location=0) out vec4 gColor;
void main() {
    gl_Position = vec4(0.0, 0.0, 0.5, 1.0);
    gl_PointSize = 5.0;
    gColor = vec4(1.0);
    EmitVertex();
    EndPrimitive();
}
