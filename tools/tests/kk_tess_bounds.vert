#version 450
layout(set=0,binding=0,std430) buffer Results { uint words[]; } result;
layout(push_constant) uniform Config { vec4 factors; uint patches; uint instances; int first; int baseInstance; } cfg;
layout(location=0) out vec4 position;
layout(location=1) flat out int instance;
void main() {
    int id=gl_VertexIndex-cfg.first;
    int inst=gl_InstanceIndex-cfg.baseInstance;
    atomicAdd(result.words[0],1);
    if(id<0 || id>=int(cfg.patches)*3 || inst<0 || inst>=int(cfg.instances))
        atomicAdd(result.words[3],1);
    int patchID=id/3, corner=id%3;
    vec2 p=corner==0 ? vec2(0,0) : corner==1 ? vec2(1,0) : vec2(0,1);
    position=vec4(p+vec2(patchID*2,inst*2),0.25,1);
    instance=inst;
    gl_Position=position;
}
