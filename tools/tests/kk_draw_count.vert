#version 450
layout(set=0,binding=0,std430) buffer Data { uint w[]; };
layout(push_constant) uniform Config { uint phase; uint count; uint stride; uint indexed; } p;
void main() {
    gl_Position=vec4(0,0,0,1);
    if(p.phase==0) {
        if(gl_VertexIndex==0) {
            w[16]=p.count;
            for(uint i=0;i<4;i++) {
                uint off=32+i*p.stride;
                w[off]=3; w[off+1]=2; w[off+2]=p.indexed!=0?2:5;
                w[off+3]=p.indexed!=0?uint(-2):3;
                if(p.indexed!=0) w[off+4]=3;
            }
        }
    } else {
        atomicAdd(w[0],1);
        atomicAdd(w[1],uint(gl_VertexIndex));
        atomicAdd(w[2],uint(gl_InstanceIndex));
    }
}
