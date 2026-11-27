#version 450
layout(vertices=3) out;
layout(set=0,binding=0,std430) buffer Results { uint words[]; } result;
layout(push_constant) uniform Config { vec4 factors; uint patches; uint instances; int first; int baseInstance; } cfg;
layout(location=0) in vec4 position[];
layout(location=1) flat in int instance[];
layout(location=0) out vec4 tcPosition[];
layout(location=1) flat out int tcInstance[];
void main() {
    tcPosition[gl_InvocationID]=position[gl_InvocationID];
    tcInstance[gl_InvocationID]=instance[gl_InvocationID];
    gl_out[gl_InvocationID].gl_Position=gl_in[gl_InvocationID].gl_Position;
    if(gl_InvocationID==0) {
        atomicAdd(result.words[1],1);
        if(gl_PrimitiveID<0 || gl_PrimitiveID>=int(cfg.patches)) atomicAdd(result.words[4],1);
        gl_TessLevelOuter[0]=cfg.factors.x;
        gl_TessLevelOuter[1]=cfg.factors.y;
        gl_TessLevelOuter[2]=cfg.factors.z;
        gl_TessLevelInner[0]=cfg.factors.w;
    }
}
