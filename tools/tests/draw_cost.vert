#version 450
layout(location=0) in vec2 position;
layout(set=0,binding=0) uniform Color { vec4 color; } u;
layout(push_constant) uniform Push { float scale; } p;
layout(location=0) out vec4 shade;
void main() { gl_Position=vec4(position*p.scale,0,1); shade=u.color; }
