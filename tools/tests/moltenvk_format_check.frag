#version 450
layout(location=0) in vec2 uv;
layout(location=0) out vec4 colour;
void main() { colour = uv.x > 0.5 ? vec4(0,0,1,1) : vec4(0,0,0,1); }
