#version 450
layout(triangles_adjacency) in;
layout(triangle_strip, max_vertices=3) out;
layout(location=0) in vec4 vColor[];
layout(location=0) out vec4 gColor;
void main() {
    int v[3] = int[3](0, 2, 4);
    for (int i = 0; i < 3; ++i) {
        gl_Position = gl_in[v[i]].gl_Position;
        gColor = vec4(1.0);
        EmitVertex();
    }
    EndPrimitive();
}
