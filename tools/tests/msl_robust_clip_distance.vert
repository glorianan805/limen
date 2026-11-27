#version 450
// A decorated stage-output block must not acquire descriptor buffer bounds.
out gl_PerVertex {
    vec4 gl_Position;
    float gl_ClipDistance[6];
};
layout(location = 0) in vec4 position;
void main() {
    gl_Position = position;
    for (int i = 0; i < 6; ++i)
        gl_ClipDistance[i] = position[i & 3];
}
