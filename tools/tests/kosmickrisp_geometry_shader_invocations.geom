#version 450
layout(triangles, invocations=2) in;
layout(points, max_vertices=1) out;
layout(location=0) in vec4 vColor[];
layout(location=0) out vec4 gColor;
void main() {
    float x = gl_InvocationID == 0 ? -0.45 : 0.45;
    gl_Position = vec4(x, 0.0, 0.5, 1.0);
    gl_PointSize = 5.0;
    gColor = gl_InvocationID == 0 ? vec4(1,0,0,1) : vec4(0,1,0,1);
    EmitVertex();
    EndPrimitive();
}
