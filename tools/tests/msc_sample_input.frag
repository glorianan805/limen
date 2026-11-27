#version 450
layout(input_attachment_index=0, set=0, binding=0) uniform subpassInputMS source;
layout(location=0) out vec4 color;
layout(push_constant) uniform Parameters { int samples; } parameters;
void main() { color = subpassLoad(source, int(gl_FragCoord.x) % parameters.samples); }
