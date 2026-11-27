#version 450
#extension GL_KHR_shader_subgroup_basic : require
#extension GL_KHR_shader_subgroup_ballot : require
layout(set=0, binding=0, std430) buffer Results { uvec4 values[]; };

// Bucket lanes by value using the standard subgroup ballot loop, the same
// shape Godot's clustered renderer uses. The loop is always bounded: we are
// comparing how drivers evaluate subgroup ops under divergent control flow,
// and a wrong iteration count or ballot mask is better evidence than a stall.
// A correct driver retires every bucket within SUBGROUP_LIMIT passes.
const uint SUBGROUP_LIMIT = 128u;

void main() {
    if (gl_HelperInvocation) {
        return;
    }
    uint x = uint(gl_FragCoord.x);
    uint bucket = x % 4u;
    uint leader = subgroupBroadcastFirst(x);
    uvec4 initial_mask = subgroupBallot(true);
    uint first = 0u;
    uint iterations = 0u;
    uint resolved = 0u;
    uvec4 mask = uvec4(0u);
    for (uint i = 0u; i < SUBGROUP_LIMIT; ++i) {
        first = subgroupBroadcastFirst(bucket);
        mask = subgroupBallot(first == bucket);
        iterations++;
        if (first == bucket) {
            resolved = 1u;
            break;
        }
    }
    // resolved == 0 means the lane never matched within the bound, which is
    // the divergence failure we are looking for.
    values[x * 4u] = uvec4(iterations, subgroupBallotBitCount(mask), resolved, bucket);
    values[x * 4u + 1u] = mask;
    values[x * 4u + 2u] = initial_mask;
    values[x * 4u + 3u] = uvec4(leader, gl_SubgroupInvocationID, gl_SubgroupSize, first);
}
