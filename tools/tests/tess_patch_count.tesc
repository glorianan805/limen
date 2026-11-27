#version 450
layout(vertices=3) out;
layout(set=0, binding=0, std430) buffer Counts { uint patches[256]; } counts;
void main() {
    gl_out[gl_InvocationID].gl_Position = gl_in[gl_InvocationID].gl_Position;
    barrier();
    if (gl_InvocationID == 0) {
        atomicAdd(counts.patches[gl_PrimitiveID], 1);
        // Cull rasterization, but TCS must still execute exactly once per patch.
        gl_TessLevelOuter[0] = 0;
        gl_TessLevelOuter[1] = gl_TessLevelOuter[2] = 1;
        gl_TessLevelInner[0] = 1;
    }
}
