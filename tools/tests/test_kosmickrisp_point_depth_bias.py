#!/usr/bin/env python3
"""Reference proof for Vulkan polygon depth bias in Kosmic POINT emulation."""

from __future__ import annotations

import math
import unittest
from dataclasses import dataclass
from typing import Iterable, Sequence

from test_kosmickrisp_point_clip_reference import (
    Vertex as ClipVertex,
    Viewport as ClipViewport,
    polygon_mode_point,
)


D16 = "VK_FORMAT_D16_UNORM"
D32 = "VK_FORMAT_D32_SFLOAT"
D32S8 = "VK_FORMAT_D32_SFLOAT_S8_UINT"


@dataclass(frozen=True)
class WindowVertex:
    x: float
    y: float
    z: float


def _nondegenerate_plane_slope(vertices: Sequence[WindowVertex]) -> float:
    """Return Vulkan m=max(abs(dz/dx), abs(dz/dy)) in framebuffer space."""
    if len(vertices) < 3:
        raise ValueError("polygon must contain at least three vertices")

    for i in range(len(vertices) - 2):
        a = vertices[i]
        for j in range(i + 1, len(vertices) - 1):
            b = vertices[j]
            for k in range(j + 1, len(vertices)):
                c = vertices[k]
                dx1 = b.x - a.x
                dy1 = b.y - a.y
                dx2 = c.x - a.x
                dy2 = c.y - a.y
                det = dx1 * dy2 - dx2 * dy1
                if det == 0.0:
                    continue

                dz1 = b.z - a.z
                dz2 = c.z - a.z
                dzdx = (dz1 * dy2 - dz2 * dy1) / det
                dzdy = (dx1 * dz2 - dx2 * dz1) / det
                return max(abs(dzdx), abs(dzdy))

    # Degenerate polygons generate no polygon fragments.  Keeping m=0 makes the
    # helper deterministic for proof inputs without inventing a slope.
    return 0.0


def _float32_max_exponent(z_values: Iterable[float]) -> int:
    """Maximum IEEE-754 binary32 exponent used by Vulkan's floating-depth r."""
    max_abs = max((abs(z) for z in z_values), default=0.0)

    # Binary32 subnormals have constant spacing 2^-149.  Treat zero and the
    # subnormal range as exponent -126, so 2^(e-23) is exactly that spacing.
    if max_abs == 0.0:
        return -126

    _mantissa, exponent_plus_one = math.frexp(max_abs)
    exponent = exponent_plus_one - 1
    return max(exponent, -126)


def depth_bias_r(depth_format: str, polygon: Sequence[WindowVertex]) -> float:
    """Kosmic's selected default-format r for its actually exposed depth formats."""
    if depth_format == D16:
        # Kosmic does not expose VK_EXT_depth_bias_control, so the default
        # representation is LEAST_REPRESENTABLE_VALUE_FORMAT with exact=false.
        # Vulkan permits an implementation-selected value <= 2*2^-16.  Kosmic's
        # POINT path deliberately chooses the canonical 2^-16 constant.
        return math.ldexp(1.0, -16)

    if depth_format in (D32, D32S8):
        exponent = _float32_max_exponent(v.z for v in polygon)
        return math.ldexp(1.0, exponent - 23)

    raise ValueError(f"unsupported Kosmic depth format: {depth_format}")


def dbclamp(value: float, clamp: float) -> float:
    if clamp == 0.0:
        return value
    if clamp > 0.0:
        return min(value, clamp)
    return max(value, clamp)


def polygon_depth_bias(
    depth_format: str,
    clipped_polygon: Sequence[WindowVertex],
    constant_factor: float,
    slope_factor: float,
    clamp: float,
) -> float:
    """Compute the single Vulkan depth-bias value o for one clipped polygon."""
    m = _nondegenerate_plane_slope(clipped_polygon)
    r = depth_bias_r(depth_format, clipped_polygon)
    return dbclamp(m * slope_factor + r * constant_factor, clamp)


def materialized_point_depth(
    unbiased_zf: float,
    polygon_bias: float,
    *,
    depth_clamp_enable: bool,
    viewport_min_depth: float,
    viewport_max_depth: float,
) -> float:
    """Depth to materialize for one final point after software clipping."""
    zf = unbiased_zf + polygon_bias
    if depth_clamp_enable:
        lo = min(viewport_min_depth, viewport_max_depth)
        hi = max(viewport_min_depth, viewport_max_depth)
        zf = min(max(zf, lo), hi)
    return zf


def unit_depth_viewport_clip_z(final_zf: float, clip_w: float) -> float:
    """Clip-space z for a final Metal point rasterized with znear=0,zfar=1."""
    return final_zf * clip_w


class PolygonDepthBiasProof(unittest.TestCase):
    def assertClose(self, actual: float, expected: float) -> None:
        self.assertTrue(
            math.isclose(actual, expected, rel_tol=0.0, abs_tol=1e-12),
            f"{actual!r} != {expected!r}",
        )

    def test_zero_slope_constant_bias_d16(self) -> None:
        poly = [
            WindowVertex(0.0, 0.0, 0.5),
            WindowVertex(8.0, 0.0, 0.5),
            WindowVertex(0.0, 8.0, 0.5),
        ]
        bias = polygon_depth_bias(D16, poly, 4.0, 0.0, 0.0)
        self.assertClose(bias, math.ldexp(4.0, -16))

    def test_nonzero_slope(self) -> None:
        poly = [
            WindowVertex(0.0, 0.0, 0.25),
            WindowVertex(4.0, 0.0, 0.50),
            WindowVertex(0.0, 4.0, 0.375),
        ]
        # dz/dx=1/16, dz/dy=1/32 -> m=1/16.
        bias = polygon_depth_bias(D32, poly, 0.0, 2.0, 0.0)
        self.assertClose(bias, 0.125)

    def test_positive_and_negative_factors(self) -> None:
        poly = [
            WindowVertex(0.0, 0.0, 0.25),
            WindowVertex(4.0, 0.0, 0.50),
            WindowVertex(0.0, 4.0, 0.25),
        ]
        r = math.ldexp(1.0, -24)  # max z is 0.5 -> e=-1.
        positive = polygon_depth_bias(D32, poly, 3.0, 0.5, 0.0)
        negative = polygon_depth_bias(D32, poly, -3.0, -0.5, 0.0)
        self.assertClose(positive, 0.03125 + 3.0 * r)
        self.assertClose(negative, -0.03125 - 3.0 * r)

    def test_positive_and_negative_clamp(self) -> None:
        poly = [
            WindowVertex(0.0, 0.0, 0.25),
            WindowVertex(1.0, 0.0, 0.75),
            WindowVertex(0.0, 1.0, 0.25),
        ]
        self.assertClose(
            polygon_depth_bias(D32, poly, 0.0, 1.0, 0.01), 0.01
        )
        self.assertClose(
            polygon_depth_bias(D32, poly, 0.0, -1.0, -0.01), -0.01
        )

    def test_supported_float_depth_formats_are_identical(self) -> None:
        poly = [
            WindowVertex(0.0, 0.0, 0.125),
            WindowVertex(2.0, 0.0, 0.25),
            WindowVertex(0.0, 2.0, 0.25),
        ]
        a = polygon_depth_bias(D32, poly, 7.0, 1.5, 0.0)
        b = polygon_depth_bias(D32S8, poly, 7.0, 1.5, 0.0)
        self.assertClose(a, b)

    def test_reversed_depth_uses_absolute_slope(self) -> None:
        poly = [
            WindowVertex(0.0, 0.0, 0.9),
            WindowVertex(4.0, 0.0, 0.5),
            WindowVertex(0.0, 4.0, 0.7),
        ]
        # Reversed viewport direction changes slope signs, not Vulkan m.
        bias = polygon_depth_bias(D32, poly, 0.0, 1.0, 0.0)
        self.assertClose(bias, 0.1)

    def test_clipped_polygon_generated_vertices_share_source_bias(self) -> None:
        # Drive the same clipping oracle used by the logical POINT proof.  The
        # second source vertex is beyond x=w, so clipping creates two new
        # vertices and leaves a four-vertex polygon.
        empty = {}
        source = [
            ClipVertex((-1.0, -1.0, 0.25, 1.0), empty, empty, empty),
            ClipVertex(( 2.0, -1.0, 0.75, 1.0), empty, empty, empty),
            ClipVertex((-1.0,  1.0, 0.50, 1.0), empty, empty, empty),
        ]
        points = polygon_mode_point(
            source,
            ClipViewport(0.0, 0.0, 4.0, 4.0, 0.0, 1.0),
        )
        self.assertEqual(len(points), 4)

        clipped = [WindowVertex(*point.window) for point in points]
        bias = polygon_depth_bias(D32, clipped, 2.0, 1.0, 0.0)

        emitted = [
            materialized_point_depth(
                v.z,
                bias,
                depth_clamp_enable=False,
                viewport_min_depth=0.0,
                viewport_max_depth=1.0,
            )
            for v in clipped
        ]
        for got, v in zip(emitted, clipped):
            self.assertClose(got - v.z, bias)

    def test_d32_r_is_derived_after_clipping(self) -> None:
        # The unclipped source triangle reaches z=2.0 (e=1), but depth clipping
        # leaves a polygon whose maximum framebuffer depth is 1.0 (e=0).  The
        # Vulkan floating-depth r must therefore be 2^-23, not the pre-clip
        # triangle's 2^-22.
        preclip = [
            WindowVertex(0.0, 0.0, 0.25),
            WindowVertex(4.0, 0.0, 0.50),
            WindowVertex(0.0, 4.0, 2.00),
        ]
        clipped = [
            WindowVertex(0.0, 0.0, 0.25),
            WindowVertex(4.0, 0.0, 0.50),
            WindowVertex(2.6666666666666665, 1.3333333333333333, 1.00),
            WindowVertex(0.0, 1.7142857142857142, 1.00),
        ]

        self.assertClose(depth_bias_r(D32, preclip), math.ldexp(1.0, -22))
        self.assertClose(depth_bias_r(D32, clipped), math.ldexp(1.0, -23))

        bias = polygon_depth_bias(D32, clipped, 1.0, 0.0, 0.0)
        self.assertClose(bias, math.ldexp(1.0, -23))

    def test_depth_clamp_after_bias_handles_reversed_viewport(self) -> None:
        # Vulkan depth clamping uses numeric min/max even for reversed depth.
        got = materialized_point_depth(
            0.85,
            0.2,
            depth_clamp_enable=True,
            viewport_min_depth=1.0,
            viewport_max_depth=0.0,
        )
        self.assertClose(got, 1.0)

    def test_final_clip_z_never_divides_by_vulkan_depth_range(self) -> None:
        # The final Metal point pass can keep the original viewport x/y mapping
        # but normalize its depth range to [0,1].  Encoding zf directly as z/w
        # avoids division by (maxDepth-minDepth), so a collapsed Vulkan depth
        # range is not a special case.
        final_zf = materialized_point_depth(
            0.4,
            0.25,
            depth_clamp_enable=True,
            viewport_min_depth=0.4,
            viewport_max_depth=0.4,
        )
        self.assertClose(final_zf, 0.4)

        clip_w = 3.5
        clip_z = unit_depth_viewport_clip_z(final_zf, clip_w)
        self.assertClose(clip_z / clip_w, final_zf)


if __name__ == "__main__":
    unittest.main(verbosity=2)
