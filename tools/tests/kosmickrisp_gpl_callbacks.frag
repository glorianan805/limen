#version 450
layout(location=0) in float value;
layout(location=1) noperspective in vec2 linearValue;
layout(location=2) flat in uint flatValue;
layout(location=0) out uint color;
float expected(vec2 point) {
    vec2 bc = point/8.0;
    float a = 1.0-bc.x-bc.y;
    return (a*0.25+bc.x*0.25+bc.y*0.1875)/(a+bc.x*0.5+bc.y*0.25);
}
void main() {
    vec2 offset = vec2(uvec2(gl_FragCoord.xy)*uvec2(7,13)&15u)/16.0-0.5;
    float actual = interpolateAtOffset(value,offset);
    vec2 actualLinear = interpolateAtOffset(linearValue,offset);
    float reference = expected(gl_FragCoord.xy+offset);
    vec2 referenceLinear = (gl_FragCoord.xy+offset)*0.5-1.0;
    float centerReference = expected(gl_FragCoord.xy);
    bool ok = abs(actual-reference)<0.00001 &&
              abs(value-centerReference)<0.00001 &&
              abs(interpolateAtCentroid(value)-centerReference)<0.00001 &&
              abs(interpolateAtSample(value,0)-centerReference)<0.00001 &&
              all(lessThan(abs(actualLinear-referenceLinear),vec2(0.00001))) && flatValue==23u;
    color = ok ? 37u : 99u;
}
