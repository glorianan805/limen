#version 450
layout(location=0) out float value;
layout(location=1) noperspective out vec2 linearValue;
layout(location=2) flat out uint flatValue;
void main() {
    vec2 p[3] = vec2[](vec2(-1,-1), vec2(3,-1), vec2(-1,3));
    float w[3] = float[](1,2,4);
    int i = gl_VertexIndex;
    gl_Position = vec4(p[i]*w[i],0,w[i]);
    value = float(i+1)*0.25;
    linearValue = p[i];
    flatValue = 23u+uint(i);
}
