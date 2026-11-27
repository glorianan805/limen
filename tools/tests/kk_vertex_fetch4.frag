#version 450
/* kk_vertex_fetch fragment shader for the constant-buffer variant: consumes all four outputs so
 * none is removed at link time; the extra ones are zero in the check modes. Assisted-by: LLM. */
layout(location = 0) in vec4 v;
layout(location = 1) in vec4 o1;
layout(location = 2) in vec4 o2;
layout(location = 3) in vec4 o3;
layout(location = 0) out vec4 o;
void main() { o = v + (o1 + o2 + o3) * 1e-9; }
