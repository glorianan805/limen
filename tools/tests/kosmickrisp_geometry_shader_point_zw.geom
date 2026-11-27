#version 450
layout(points) in;
layout(points, max_vertices=1) out;
layout(location=0) in vec4 vColor[];
layout(location=0) out vec4 gColor;
void main() {
    float x = float(gl_PrimitiveIDIn - 1) * 0.5;
    gl_Position = vec4(x, 0.0, gl_in[0].gl_Position.zw);
    gl_PointSize = 5.0;
    gColor = vec4(gl_in[0].gl_Position.z, gl_in[0].gl_Position.w, 0.0, 1.0);
    EmitVertex();
    EndPrimitive();
}
