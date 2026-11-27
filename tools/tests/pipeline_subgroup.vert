#version 450
#extension GL_KHR_shader_subgroup_basic : require
void main() { gl_Position = vec4(float(gl_SubgroupInvocationID) * 0.01, 0.0, 0.0, 1.0); }
