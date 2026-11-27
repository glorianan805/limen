#version 450
// Procedural inputs avoid out-of-range vertex fetch in a large indirect draw.
layout(location = 0) out vec3 POSITION;
layout(location = 1) out vec3 NORMAL;
void main() {
    POSITION = vec3(1, 2, 3); NORMAL = vec3(4, 5, 6);
#ifdef DENSE_IDENTITIES
    POSITION.x = float(gl_VertexIndex); NORMAL.x = float(gl_InstanceIndex);
#endif
    gl_Position = vec4(0, 0, 0, 1);
}
