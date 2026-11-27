#version 450
#ifndef TEST_COMPONENTS
#define TEST_COMPONENTS 4
#endif
#ifndef TEST_ARRAY
#define TEST_ARRAY 0
#endif
#if TEST_COMPONENTS == 4
#define INPUT_TYPE vec4
#define SELECT(v) v
#elif TEST_COMPONENTS == 3
#define INPUT_TYPE vec3
#define SELECT(v) v.xyz
#elif TEST_COMPONENTS == 2
#define INPUT_TYPE vec2
#define SELECT(v) v.xy
#else
#define INPUT_TYPE float
#define SELECT(v) v.x
#endif
#if TEST_ARRAY
layout(location=0) in INPUT_TYPE values[1];
#define value values[0]
#else
layout(location=0) in INPUT_TYPE value;
#endif
layout(location=0) out vec2 uv;
void main() {
    // Word 0x900403ff: low-to-high fields 1023, 256, 256, 2.
    vec4 expected = vec4(1023, 256, 256, 2);
#if TEST_SIGNED
    expected.x = -1;
    expected.w = -2;
#endif
#if TEST_NORMALIZED
#if TEST_SIGNED
    expected = max(expected / vec4(511,511,511,1), vec4(-1));
#else
    expected /= vec4(1023,1023,1023,3);
#endif
#endif
#if TEST_BGR
    expected = expected.zyxw;
#endif
#if TEST_COMPONENTS == 1
    bool correct = abs(value - SELECT(expected)) < 0.0001;
#else
    bool correct = all(lessThan(abs(value - SELECT(expected)), INPUT_TYPE(0.0001)));
#endif
    const vec2 positions[3] = vec2[3](vec2(-1,-1),vec2(3,-1),vec2(-1,3));
    gl_Position = vec4(positions[gl_VertexIndex-5],0,1);
    uv = vec2(correct ? 1 : 0, 0);
}
