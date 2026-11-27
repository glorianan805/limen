#!/bin/sh
set -eu

ROOT="$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)"
OUT="$ROOT/build/agent3-point-proofs/icb-surface"
mkdir -p "$OUT"

cat > "$OUT/depth_stencil.metal" <<'EOF'
#include <metal_stdlib>
using namespace metal;

struct ICBContainer {
    command_buffer commandBuffer [[id(0)]];
    depth_stencil_state depthStencil [[id(1)]];
};

kernel void set_ds(device ICBContainer *icb [[buffer(0)]],
                   uint tid [[thread_position_in_grid]])
{
    render_command cmd(icb->commandBuffer, tid);
    cmd.set_depth_stencil_state(icb->depthStencil);
}
EOF

xcrun metal -std=metal4.0 -Wall -Wextra -Werror     -c "$OUT/depth_stencil.metal" -o "$OUT/depth_stencil.air"
echo "PASS: Metal 4 render_command exposes set_depth_stencil_state"

cat > "$OUT/stencil_reference.metal" <<'EOF'
#include <metal_stdlib>
using namespace metal;

struct ICBContainer {
    command_buffer commandBuffer [[id(0)]];
};

kernel void set_ref(device ICBContainer *icb [[buffer(0)]],
                    uint tid [[thread_position_in_grid]])
{
    render_command cmd(icb->commandBuffer, tid);
    cmd.set_stencil_reference_value(0x31u);
}
EOF

if xcrun metal -std=metal4.0 -Wall -Wextra -Werror       -c "$OUT/stencil_reference.metal"       -o "$OUT/stencil_reference.air" >"$OUT/stencil_reference.log" 2>&1; then
    echo "FAIL: Metal 4 render_command unexpectedly exposes a stencil-reference setter" >&2
    exit 1
fi

if ! grep -q "no member named 'set_stencil_reference_value'"       "$OUT/stencil_reference.log"; then
    cat "$OUT/stencil_reference.log" >&2
    echo "FAIL: stencil-reference negative compile failed for an unexpected reason" >&2
    exit 1
fi

echo "PASS: Metal 4 render_command has no public set_stencil_reference_value"
