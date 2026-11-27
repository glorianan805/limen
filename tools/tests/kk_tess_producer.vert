// SPDX-License-Identifier: MIT. Assisted-by: LLM.
#version 450
#extension GL_EXT_buffer_reference : require
#extension GL_EXT_shader_explicit_arithmetic_types_int64 : require
layout(buffer_reference, std430, buffer_reference_align=4) buffer Arguments { uint words[]; };
layout(push_constant) uniform Config { uvec2 address; uint draws; uint count; } cfg;
void main() {
    Arguments args=Arguments(uint64_t(cfg.address.x)|(uint64_t(cfg.address.y)<<32));
    for(uint i=0;i<cfg.draws;i++) {
        args.words[4*i]=3;
        args.words[4*i+1]=1;
        args.words[4*i+2]=0;
        args.words[4*i+3]=i%8;
    }
    args.words[4*cfg.draws]=cfg.count;
    gl_Position=vec4(0,0,0,1);
}
