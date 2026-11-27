#version 450
layout(location=0) sample noperspective in vec2 coord;
layout(location=0) out vec4 color;
void main() { color = vec4(fract(gl_FragCoord.x), fract(coord.y * 32.0), gl_FragCoord.z * 0.5, gl_FragCoord.w); }
