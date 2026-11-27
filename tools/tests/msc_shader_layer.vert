#version 460
#extension GL_ARB_shader_viewport_layer_array : require
void main()
{
   const vec2 position[3] = vec2[3](vec2(-1,-1), vec2(3,-1), vec2(-1,3));
   gl_Position = vec4(position[gl_VertexIndex], 0, 1);
   gl_Layer = gl_InstanceIndex;
}
