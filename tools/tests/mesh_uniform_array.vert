#version 450
#ifndef DESCRIPTOR_COUNT
#define DESCRIPTOR_COUNT 1
#endif
layout(location = 0) in vec2 position;
layout(set = 0, binding = 1, std140) uniform Transform {
    uint words[12];
} transforms[DESCRIPTOR_COUNT];
void main() {
    uint index = uint(position.x) % 12u;
    uint descriptor = uint(position.y) % uint(DESCRIPTOR_COUNT);
    gl_Position = vec4(position, uintBitsToFloat(transforms[descriptor].words[index]), 1.0);
}
