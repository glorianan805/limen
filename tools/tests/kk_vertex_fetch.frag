#version 450
/* kk_vertex_fetch fragment shader: the fetched attribute as the colour. Assisted-by: LLM. */
layout(location = 0) in vec4 v;
layout(location = 0) out vec4 o;
void main() { o = v; }
