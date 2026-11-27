#version 450
layout(location=0) out vec4 color;
void main() { color = vec4(gl_FragCoord.xy / vec2(63, 31), 0.25, 0.5); }
