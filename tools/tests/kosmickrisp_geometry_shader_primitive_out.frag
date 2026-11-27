#version 450
layout(location=0) out vec4 outColor;
void main() {
    outColor = gl_PrimitiveID == 7 ? vec4(0,1,0,1) : vec4(1,0,0,1);
}
