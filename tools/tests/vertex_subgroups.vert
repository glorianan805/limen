#version 460
#extension GL_KHR_shader_subgroup_basic : require
#extension GL_KHR_shader_subgroup_arithmetic : require
#extension GL_KHR_shader_subgroup_ballot : require
#extension GL_KHR_shader_subgroup_vote : require
layout(set = 0, binding = 0, std430) buffer Output { uint values[]; } result;
void main() {
    uint v = uint(gl_VertexIndex);
    uint base = v * 40u;
    uint x = 17u + 13u * v;
    result.values[base] = subgroupBroadcastFirst(v);
    result.values[base + 3] = subgroupBallot(true).x;
    result.values[base + 4] = subgroupAdd(x);
    result.values[base + 5] = subgroupMax(x);
    result.values[base + 6] = uint(subgroupElect());
    result.values[base + 7] = subgroupBroadcastFirst(v);
    uvec4 allBallot = subgroupBallot(true);
    result.values[base + 32] = allBallot.y | allBallot.z | allBallot.w;
#ifndef REDUCE_ONLY
    uint lane = gl_SubgroupInvocationID;
    result.values[base + 1] = lane;
    result.values[base + 2] = gl_SubgroupSize;
    uint first = uint(subgroupBallotFindLSB(subgroupBallot(true)));
    result.values[base + 7] = subgroupBroadcast(v, first);
    result.values[base + 8] = subgroupInclusiveAdd(x);
    result.values[base + 9] = subgroupExclusiveAdd(x);
    result.values[base + 10] = subgroupInclusiveMax(x);
    result.values[base + 11] = subgroupExclusiveMax(x);
    result.values[base + 12] = gl_SubgroupEqMask.x;
    result.values[base + 13] = gl_SubgroupGeMask.x;
    result.values[base + 14] = gl_SubgroupGtMask.x;
    result.values[base + 15] = gl_SubgroupLeMask.x;
    result.values[base + 16] = gl_SubgroupLtMask.x;
    result.values[base + 17] = subgroupBallot((lane & 1u) != 0u).x;
    uvec4 masks = gl_SubgroupEqMask | gl_SubgroupGeMask | gl_SubgroupGtMask | gl_SubgroupLeMask | gl_SubgroupLtMask;
    result.values[base + 33] = masks.y | masks.z | masks.w;
    if ((v & 1u) == 0u) {
        result.values[base + 18] = gl_SubgroupInvocationID;
        result.values[base + 19] = subgroupBallot(true).x;
        result.values[base + 20] = subgroupAdd(x);
        result.values[base + 21] = subgroupMax(x);
        result.values[base + 22] = uint(subgroupElect());
        uint branchFirst = uint(subgroupBallotFindLSB(subgroupBallot(true)));
        result.values[base + 23] = subgroupBroadcast(v, branchFirst);
        result.values[base + 24] = subgroupInclusiveAdd(x);
        result.values[base + 25] = subgroupExclusiveAdd(x);
        result.values[base + 26] = subgroupInclusiveMax(x);
        result.values[base + 27] = subgroupExclusiveMax(x);
        result.values[base + 28] = subgroupBroadcastFirst(v);
        uvec4 branchBallot = subgroupBallot(true);
        result.values[base + 34] = branchBallot.y | branchBallot.z | branchBallot.w;
    }
    result.values[base + 29] = gl_SubgroupInvocationID;
    result.values[base + 30] = uint(subgroupAll(x > 0u));
    result.values[base + 31] = uint(subgroupAny((lane & 1u) != 0u));
#endif
    gl_Position = vec4(0.0, 0.0, 0.0, 1.0);
}
