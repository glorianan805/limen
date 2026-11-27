#version 450
#ifdef TEST_INDIRECT_INSTANCE
#extension GL_ARB_shader_draw_parameters : require
#endif
layout(location = 0) in vec3 position;
layout(location = 1) in vec3 normal;
layout(location = 0) out vec3 POSITION;
layout(location = 1) out vec3 NORMAL;
void main() {
    POSITION = position;
    NORMAL = normal;
#ifdef TEST_INDIRECT_INSTANCE
    if (gl_InstanceIndex != 3 || gl_BaseInstanceARB != 3) {
        POSITION = vec3(-99.0);
        NORMAL = vec3(-99.0);
    }
#endif
    gl_Position = vec4(position, 1.0);
}
