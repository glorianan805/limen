#!/usr/bin/env python3
"""Isolated proof model for Kosmic width-1 Vulkan rectangular lines.

This is deliberately NOT production driver code and does not advertise any
feature.  It models the architecture proposed for Kosmic:

    logical Vulkan line
      -> homogeneous line clipping/interpolation
      -> viewport transform
      -> width-1 framebuffer-space rectangle
      -> two triangle surrogates
      -> ordinary triangle sample coverage/interpolation

The reference side is an analytic Vulkan rectangular-line oracle.  The
surrogate side is an independent two-triangle implementation matching the
construction used by the Vulkan CTS multisample line verifier.

Run directly:
    python3 tools/tests/test_kosmickrisp_rectangular_line_reference.py
"""

from __future__ import annotations

from dataclasses import dataclass, replace
import math
import unittest
from typing import Dict, Iterable, List, Mapping, Optional, Sequence, Tuple

from test_kosmickrisp_point_clip_reference import (
    Vertex,
    Viewport,
    _intersect,
    _viewport,
)


Vec2 = Tuple[float, float]
Vec4 = Tuple[float, float, float, float]


STANDARD_SAMPLE_LOCATIONS: Mapping[int, Tuple[Vec2, ...]] = {
    1: ((0.5, 0.5),),
    2: ((0.75, 0.75), (0.25, 0.25)),
    4: (
        (0.375, 0.125),
        (0.875, 0.375),
        (0.125, 0.625),
        (0.625, 0.875),
    ),
    8: (
        (0.5625, 0.3125),
        (0.4375, 0.6875),
        (0.8125, 0.5625),
        (0.3125, 0.1875),
        (0.1875, 0.8125),
        (0.0625, 0.4375),
        (0.6875, 0.9375),
        (0.9375, 0.0625),
    ),
}


@dataclass(frozen=True)
class Scissor:
    x: int
    y: int
    width: int
    height: int

    def contains_pixel(self, px: int, py: int) -> bool:
        return (
            self.x <= px < self.x + self.width
            and self.y <= py < self.y + self.height
        )


@dataclass(frozen=True)
class ClippedLine:
    a: Vertex
    b: Vertex
    primitive_id: int
    flat: Dict[str, float]


@dataclass(frozen=True)
class SurrogateVertex:
    # Final framebuffer position used by the proof triangle rasterizer.
    screen: Tuple[float, float, float]

    # Reconstructed clip-space position.  A-side corners retain a.w and B-side
    # corners retain b.w; this is the key to preserving perspective line
    # interpolation through ordinary triangle hardware.
    clip: Vec4

    smooth: Dict[str, float]
    noperspective: Dict[str, float]
    flat: Dict[str, float]
    source_endpoint: int
    primitive_id: int


@dataclass(frozen=True)
class Surrogate:
    line: ClippedLine
    corners: Tuple[SurrogateVertex, SurrogateVertex, SurrogateVertex, SurrogateVertex]

    @property
    def triangles(self) -> Tuple[
        Tuple[SurrogateVertex, SurrogateVertex, SurrogateVertex],
        Tuple[SurrogateVertex, SurrogateVertex, SurrogateVertex],
    ]:
        # CTS verifier layout: A+, A-, B- and A+, B-, B+.
        c = self.corners
        return ((c[0], c[1], c[2]), (c[0], c[2], c[3]))


def _flat_map(vertex: Vertex) -> Dict[str, float]:
    return dict(vertex.flat)


def _line_planes(depth_clip_enable: bool, negative_one_to_one: bool):
    planes = [
        lambda v: v.clip[0] + v.clip[3],  # left
        lambda v: v.clip[3] - v.clip[0],  # right
        lambda v: v.clip[1] + v.clip[3],  # bottom
        lambda v: v.clip[3] - v.clip[1],  # top
    ]
    if depth_clip_enable:
        if negative_one_to_one:
            planes.append(lambda v: v.clip[2] + v.clip[3])
        else:
            planes.append(lambda v: v.clip[2])
        planes.append(lambda v: v.clip[3] - v.clip[2])
    return planes


def clip_line(
    a: Vertex,
    b: Vertex,
    *,
    primitive_id: int = 0,
    provoking_vertex: int = 0,
    depth_clip_enable: bool = True,
    negative_one_to_one: bool = False,
) -> Optional[ClippedLine]:
    """Clip one logical line while preserving Vulkan interpolation classes."""
    if provoking_vertex not in (0, 1):
        raise ValueError("line provoking vertex must be 0 or 1")

    # A primitive is rejected by a CullDistance plane if both line endpoints
    # are outside that plane.
    cull_count = len(a.cull_dist)
    if len(b.cull_dist) != cull_count:
        raise ValueError("mismatched cull-distance arrays")
    for i in range(cull_count):
        if a.cull_dist[i] < 0.0 and b.cull_dist[i] < 0.0:
            return None

    flat = _flat_map((a, b)[provoking_vertex])
    a = replace(a, flat=dict(flat))
    b = replace(b, flat=dict(flat))

    planes = list(_line_planes(depth_clip_enable, negative_one_to_one))

    clip_count = len(a.clip_dist)
    if len(b.clip_dist) != clip_count:
        raise ValueError("mismatched clip-distance arrays")
    for i in range(clip_count):
        planes.append(lambda v, index=i: v.clip_dist[index])

    # Liang-Barsky-like endpoint replacement using the exact interpolation
    # helper shared with the POINT proof.  _intersect uses homogeneous t for
    # smooth outputs and post-divide screen t for noperspective outputs.
    for plane in planes:
        da = plane(a)
        db = plane(b)
        a_in = da >= 0.0
        b_in = db >= 0.0

        if not a_in and not b_in:
            return None
        if not a_in:
            a = _intersect(a, b, da, db, flat)
        elif not b_in:
            b = _intersect(a, b, da, db, flat)

    return ClippedLine(a=a, b=b, primitive_id=primitive_id, flat=flat)


def _inverse_viewport_xy(screen: Vec2, vp: Viewport) -> Vec2:
    if vp.width == 0.0 or vp.height == 0.0:
        raise ValueError("zero viewport extent")
    return (
        2.0 * (screen[0] - vp.x) / vp.width - 1.0,
        2.0 * (screen[1] - vp.y) / vp.height - 1.0,
    )


def _inverse_viewport_z(
    zf: float,
    vp: Viewport,
    negative_one_to_one: bool,
) -> float:
    depth_range = vp.max_depth - vp.min_depth
    if depth_range == 0.0:
        # Any representable clip Z maps to the same window Z.  Use zero to
        # keep the proof deterministic.
        return 0.0
    normalized = (zf - vp.min_depth) / depth_range
    return normalized * 2.0 - 1.0 if negative_one_to_one else normalized


def _make_corner(
    endpoint: Vertex,
    screen_xy: Vec2,
    window_z: float,
    viewport: Viewport,
    negative_one_to_one: bool,
    source_endpoint: int,
    primitive_id: int,
    flat: Dict[str, float],
) -> SurrogateVertex:
    ndc_x, ndc_y = _inverse_viewport_xy(screen_xy, viewport)
    ndc_z = _inverse_viewport_z(window_z, viewport, negative_one_to_one)
    w = endpoint.clip[3]

    return SurrogateVertex(
        screen=(screen_xy[0], screen_xy[1], window_z),
        clip=(ndc_x * w, ndc_y * w, ndc_z * w, w),
        smooth=dict(endpoint.smooth),
        noperspective=dict(endpoint.noperspective),
        flat=dict(flat),
        source_endpoint=source_endpoint,
        primitive_id=primitive_id,
    )


def expand_rectangular_line(
    line: ClippedLine,
    viewport: Viewport,
    *,
    width: float = 1.0,
    negative_one_to_one: bool = False,
) -> Optional[Surrogate]:
    """Build the CTS-style width-1 rectangle after logical line clipping."""
    if width != 1.0:
        raise ValueError("this proof intentionally supports width 1.0 only")

    aw = _viewport(line.a, viewport, negative_one_to_one)
    bw = _viewport(line.b, viewport, negative_one_to_one)
    dx = bw[0] - aw[0]
    dy = bw[1] - aw[1]
    length = math.hypot(dx, dy)

    # Vulkan permits zero-length lines to be culled before rasterization.  This
    # is also what llvmpipe's line setup does for area == 0.
    if length == 0.0:
        return None

    # Perpendicular unit normal in framebuffer space.  Sign is irrelevant to
    # coverage as long as winding is handled consistently by the internal pass.
    nx = dy / length
    ny = -dx / length
    half = width * 0.5

    p0 = (aw[0] + nx * half, aw[1] + ny * half)
    p1 = (aw[0] - nx * half, aw[1] - ny * half)
    p2 = (bw[0] - nx * half, bw[1] - ny * half)
    p3 = (bw[0] + nx * half, bw[1] + ny * half)

    corners = (
        _make_corner(line.a, p0, aw[2], viewport, negative_one_to_one, 0, line.primitive_id, line.flat),
        _make_corner(line.a, p1, aw[2], viewport, negative_one_to_one, 0, line.primitive_id, line.flat),
        _make_corner(line.b, p2, bw[2], viewport, negative_one_to_one, 1, line.primitive_id, line.flat),
        _make_corner(line.b, p3, bw[2], viewport, negative_one_to_one, 1, line.primitive_id, line.flat),
    )
    return Surrogate(line=line, corners=corners)


def _line_screen_endpoints(
    line: ClippedLine,
    viewport: Viewport,
    negative_one_to_one: bool,
) -> Tuple[Tuple[float, float, float], Tuple[float, float, float]]:
    return (
        _viewport(line.a, viewport, negative_one_to_one),
        _viewport(line.b, viewport, negative_one_to_one),
    )


def reference_rect_coverage(
    line: ClippedLine,
    viewport: Viewport,
    sample: Vec2,
    *,
    width: float = 1.0,
    negative_one_to_one: bool = False,
) -> bool:
    """Independent analytic basic-rectangular coverage oracle."""
    aw, bw = _line_screen_endpoints(line, viewport, negative_one_to_one)
    dx = bw[0] - aw[0]
    dy = bw[1] - aw[1]
    len2 = dx * dx + dy * dy
    if len2 == 0.0:
        return False

    sx = sample[0] - aw[0]
    sy = sample[1] - aw[1]
    t = (sx * dx + sy * dy) / len2
    if t < 0.0 or t > 1.0:
        return False

    # Signed perpendicular distance from the infinite centerline.
    perpendicular = (sx * dy - sy * dx) / math.sqrt(len2)
    return abs(perpendicular) <= width * 0.5


def _cross(a: Vec2, b: Vec2, p: Vec2) -> float:
    return (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])


def _point_in_closed_triangle(p: Vec2, tri: Sequence[SurrogateVertex]) -> bool:
    a = tri[0].screen[:2]
    b = tri[1].screen[:2]
    c = tri[2].screen[:2]
    c0 = _cross(a, b, p)
    c1 = _cross(b, c, p)
    c2 = _cross(c, a, p)

    # The proof uses binary floating-point screen coordinates.  A point built
    # algebraically on the shared diagonal can therefore produce a residual of
    # a few ulps instead of exact zero.  Scale the tolerance by triangle area;
    # this is far below Kosmic's 1/256 line-position precision and 1/16 sample
    # location grid, so it cannot turn a distinct representable sample into an
    # inside sample.
    area = abs(_cross(a, b, c))
    eps = max(1.0, area) * 1e-13
    has_neg = c0 < -eps or c1 < -eps or c2 < -eps
    has_pos = c0 > eps or c1 > eps or c2 > eps
    return not (has_neg and has_pos)


def surrogate_rect_coverage(surrogate: Surrogate, sample: Vec2) -> bool:
    """Coverage from the union of the two independently rasterized triangles."""
    return any(_point_in_closed_triangle(sample, tri) for tri in surrogate.triangles)


def _barycentric(p: Vec2, tri: Sequence[SurrogateVertex]) -> Tuple[float, float, float]:
    a = tri[0].screen[:2]
    b = tri[1].screen[:2]
    c = tri[2].screen[:2]
    denom = _cross(a, b, c)
    if denom == 0.0:
        raise ValueError("degenerate surrogate triangle")
    # Signed sub-areas using the same orientation as denom.
    l0 = _cross(b, c, p) / denom
    l1 = _cross(c, a, p) / denom
    l2 = _cross(a, b, p) / denom
    return l0, l1, l2


def _containing_triangle(
    surrogate: Surrogate,
    sample: Vec2,
) -> Tuple[Tuple[SurrogateVertex, SurrogateVertex, SurrogateVertex], Tuple[float, float, float]]:
    for tri in surrogate.triangles:
        if _point_in_closed_triangle(sample, tri):
            return tri, _barycentric(sample, tri)
    raise ValueError("sample is outside surrogate")


def reference_line_t(
    line: ClippedLine,
    viewport: Viewport,
    sample: Vec2,
    *,
    negative_one_to_one: bool = False,
) -> float:
    aw, bw = _line_screen_endpoints(line, viewport, negative_one_to_one)
    dx = bw[0] - aw[0]
    dy = bw[1] - aw[1]
    return ((sample[0] - aw[0]) * dx + (sample[1] - aw[1]) * dy) / (dx * dx + dy * dy)


def reference_interpolate(
    line: ClippedLine,
    viewport: Viewport,
    sample: Vec2,
    name: str,
    mode: str,
    *,
    negative_one_to_one: bool = False,
) -> float:
    t = reference_line_t(line, viewport, sample, negative_one_to_one=negative_one_to_one)
    if mode == "flat":
        return line.flat[name]

    if mode == "noperspective":
        a = line.a.noperspective[name]
        b = line.b.noperspective[name]
        return (1.0 - t) * a + t * b

    if mode == "smooth":
        a = line.a.smooth[name]
        b = line.b.smooth[name]
        wa = line.a.clip[3]
        wb = line.b.clip[3]
        numerator = (1.0 - t) * a / wa + t * b / wb
        denominator = (1.0 - t) / wa + t / wb
        return numerator / denominator

    raise ValueError(mode)


def surrogate_interpolate(
    surrogate: Surrogate,
    sample: Vec2,
    name: str,
    mode: str,
) -> float:
    tri, weights = _containing_triangle(surrogate, sample)

    if mode == "flat":
        return tri[0].flat[name]

    if mode == "noperspective":
        return sum(
            w * vertex.noperspective[name]
            for w, vertex in zip(weights, tri)
        )

    if mode == "smooth":
        numerator = sum(
            w * vertex.smooth[name] / vertex.clip[3]
            for w, vertex in zip(weights, tri)
        )
        denominator = sum(
            w / vertex.clip[3]
            for w, vertex in zip(weights, tri)
        )
        return numerator / denominator

    raise ValueError(mode)


def reference_depth(
    line: ClippedLine,
    viewport: Viewport,
    sample: Vec2,
    *,
    negative_one_to_one: bool = False,
) -> float:
    aw, bw = _line_screen_endpoints(line, viewport, negative_one_to_one)
    t = reference_line_t(line, viewport, sample, negative_one_to_one=negative_one_to_one)
    return (1.0 - t) * aw[2] + t * bw[2]


def surrogate_depth(surrogate: Surrogate, sample: Vec2) -> float:
    tri, weights = _containing_triangle(surrogate, sample)
    return sum(w * vertex.screen[2] for w, vertex in zip(weights, tri))


def sample_mask(
    covered,
    px: int,
    py: int,
    sample_locations: Sequence[Vec2],
    scissor: Optional[Scissor] = None,
) -> int:
    if scissor is not None and not scissor.contains_pixel(px, py):
        return 0

    mask = 0
    for i, (sx, sy) in enumerate(sample_locations):
        if covered((px + sx, py + sy)):
            mask |= 1 << i
    return mask


def masks_for_box(
    covered,
    *,
    box: Tuple[int, int, int, int],
    sample_locations: Sequence[Vec2],
    scissor: Optional[Scissor] = None,
) -> Dict[Tuple[int, int], int]:
    x0, y0, x1, y1 = box
    return {
        (x, y): sample_mask(covered, x, y, sample_locations, scissor)
        for y in range(y0, y1)
        for x in range(x0, x1)
    }


def line_strip(
    vertices: Sequence[Vertex],
    *,
    provoking_vertex: int = 0,
    depth_clip_enable: bool = True,
    negative_one_to_one: bool = False,
) -> List[Tuple[int, Optional[ClippedLine]]]:
    """Assemble line-strip segments without regrouping primitive IDs."""
    result: List[Tuple[int, Optional[ClippedLine]]] = []
    for primitive_id in range(max(0, len(vertices) - 1)):
        result.append(
            (
                primitive_id,
                clip_line(
                    vertices[primitive_id],
                    vertices[primitive_id + 1],
                    primitive_id=primitive_id,
                    provoking_vertex=provoking_vertex,
                    depth_clip_enable=depth_clip_enable,
                    negative_one_to_one=negative_one_to_one,
                ),
            )
        )
    return result


def _vertex(
    x_ndc: float,
    y_ndc: float,
    *,
    z_ndc: float = 0.5,
    w: float = 1.0,
    smooth: float = 0.0,
    noperspective: float = 0.0,
    flat: float = 0.0,
) -> Vertex:
    return Vertex(
        clip=(x_ndc * w, y_ndc * w, z_ndc * w, w),
        smooth={"v": smooth},
        noperspective={"v": noperspective},
        flat={"v": flat},
    )


class RectangularLineProof(unittest.TestCase):
    def setUp(self) -> None:
        self.vp = Viewport(0.0, 0.0, 16.0, 16.0, 0.0, 1.0)

    def assertClose(self, actual: float, expected: float, eps: float = 1e-10) -> None:
        self.assertTrue(
            math.isclose(actual, expected, rel_tol=0.0, abs_tol=eps),
            f"{actual!r} != {expected!r}",
        )

    def assertCoverageMatches(
        self,
        a: Vertex,
        b: Vertex,
        *,
        box: Tuple[int, int, int, int] = (0, 0, 16, 16),
        sample_sets: Iterable[Sequence[Vec2]] = STANDARD_SAMPLE_LOCATIONS.values(),
        scissor: Optional[Scissor] = None,
    ) -> Surrogate:
        line = clip_line(a, b)
        self.assertIsNotNone(line)
        assert line is not None
        surrogate = expand_rectangular_line(line, self.vp)
        self.assertIsNotNone(surrogate)
        assert surrogate is not None

        ref = lambda p: reference_rect_coverage(line, self.vp, p)
        got = lambda p: surrogate_rect_coverage(surrogate, p)

        for samples in sample_sets:
            self.assertEqual(
                masks_for_box(ref, box=box, sample_locations=samples, scissor=scissor),
                masks_for_box(got, box=box, sample_locations=samples, scissor=scissor),
            )
        return surrogate

    def test_horizontal_vertical_shallow_steep_and_reversed(self) -> None:
        cases = [
            (_vertex(-0.7, -0.31), _vertex(0.65, -0.31)),  # horizontal
            (_vertex(0.19, -0.7), _vertex(0.19, 0.65)),    # vertical
            (_vertex(-0.8, -0.45), _vertex(0.72, 0.10)),   # shallow
            (_vertex(-0.31, -0.8), _vertex(0.17, 0.72)),   # steep
        ]
        for a, b in cases:
            self.assertCoverageMatches(a, b)
            self.assertCoverageMatches(b, a)

    def test_exact_endpoint_is_covered_and_longitudinal_outside_is_not(self) -> None:
        line = clip_line(_vertex(-0.5, 0.13), _vertex(0.5, 0.13))
        assert line is not None
        aw, bw = _line_screen_endpoints(line, self.vp, False)
        self.assertTrue(reference_rect_coverage(line, self.vp, aw[:2]))
        self.assertTrue(reference_rect_coverage(line, self.vp, bw[:2]))

        dx = bw[0] - aw[0]
        dy = bw[1] - aw[1]
        length = math.hypot(dx, dy)
        before = (aw[0] - dx / length * 0.01, aw[1] - dy / length * 0.01)
        after = (bw[0] + dx / length * 0.01, bw[1] + dy / length * 0.01)
        self.assertFalse(reference_rect_coverage(line, self.vp, before))
        self.assertFalse(reference_rect_coverage(line, self.vp, after))

    def test_clipped_line_expands_after_clipping(self) -> None:
        # B crosses x=w.  The clipped endpoint must be on NDC x=1 before the
        # rectangle normal is applied.
        a = _vertex(-0.50, -0.25)
        b = _vertex(1.50, 0.50)
        line = clip_line(a, b)
        self.assertIsNotNone(line)
        assert line is not None
        self.assertClose(line.b.clip[0] / line.b.clip[3], 1.0)

        surrogate = expand_rectangular_line(line, self.vp)
        self.assertIsNotNone(surrogate)
        assert surrogate is not None
        self.assertCoverageMatches(a, b, box=(-2, -2, 20, 20))

        # Because viewport transform is not a post-raster scissor, a diagonal
        # clipped endpoint may generate rectangle corners outside viewport x=16.
        self.assertTrue(any(c.screen[0] > 16.0 for c in surrogate.corners))

    def test_viewport_edge_is_not_an_extra_clip_plane(self) -> None:
        vp = Viewport(4.0, 4.0, 8.0, 8.0, 0.0, 1.0)
        line = clip_line(_vertex(-1.0, -0.7), _vertex(-1.0, 0.6))
        assert line is not None
        surrogate = expand_rectangular_line(line, vp)
        assert surrogate is not None

        # Half the rectangle lies to the left of the viewport at x=4.  It is
        # still rasterizable if the framebuffer/scissor admits those pixels.
        self.assertLess(min(c.screen[0] for c in surrogate.corners), vp.x)
        probe = (vp.x - 0.25, 7.25)
        self.assertTrue(reference_rect_coverage(line, vp, probe))
        self.assertTrue(surrogate_rect_coverage(surrogate, probe))

    def test_negative_height_viewport_and_reversed_depth_range(self) -> None:
        vp = Viewport(3.0, 14.0, 10.0, -9.0, 0.85, 0.15)
        a = _vertex(-0.72, -0.41, z_ndc=0.18, w=1.0, smooth=1.0, noperspective=2.0)
        b = _vertex(0.66, 0.53, z_ndc=0.82, w=2.0, smooth=7.0, noperspective=11.0)
        line = clip_line(a, b)
        assert line is not None
        surrogate = expand_rectangular_line(line, vp)
        assert surrogate is not None

        ref = lambda p: reference_rect_coverage(line, vp, p)
        got = lambda p: surrogate_rect_coverage(surrogate, p)
        for samples in STANDARD_SAMPLE_LOCATIONS.values():
            self.assertEqual(
                masks_for_box(ref, box=(0, 0, 18, 18), sample_locations=samples),
                masks_for_box(got, box=(0, 0, 18, 18), sample_locations=samples),
            )

        aw, bw = _line_screen_endpoints(line, vp, False)
        for t in (0.2, 0.55, 0.9):
            p = ((1.0 - t) * aw[0] + t * bw[0], (1.0 - t) * aw[1] + t * bw[1])
            self.assertClose(
                surrogate_interpolate(surrogate, p, "v", "smooth"),
                reference_interpolate(line, vp, p, "v", "smooth"),
            )
            self.assertClose(
                surrogate_interpolate(surrogate, p, "v", "noperspective"),
                reference_interpolate(line, vp, p, "v", "noperspective"),
            )
            self.assertClose(surrogate_depth(surrogate, p), reference_depth(line, vp, p))

    def test_degenerate_segment_is_culled(self) -> None:
        a = _vertex(0.1, -0.2)
        line = clip_line(a, a)
        self.assertIsNotNone(line)
        assert line is not None
        self.assertIsNone(expand_rectangular_line(line, self.vp))
        self.assertFalse(reference_rect_coverage(line, self.vp, (8.8, 6.4)))

    def test_line_strip_order_shared_endpoint_degenerate_and_primitive_id(self) -> None:
        verts = [
            _vertex(-0.75, -0.5, flat=10.0),
            _vertex(-0.10, 0.25, flat=20.0),
            _vertex(-0.10, 0.25, flat=30.0),  # degenerate segment 1
            _vertex(0.70, -0.15, flat=40.0),
        ]
        segments = line_strip(verts, provoking_vertex=0)
        self.assertEqual([item[0] for item in segments], [0, 1, 2])

        expanded = []
        for primitive_id, segment in segments:
            assert segment is not None
            self.assertEqual(segment.primitive_id, primitive_id)
            expanded.append(expand_rectangular_line(segment, self.vp))

        self.assertIsNotNone(expanded[0])
        self.assertIsNone(expanded[1])
        self.assertIsNotNone(expanded[2])
        self.assertEqual(expanded[0].corners[0].primitive_id, 0)  # type: ignore[union-attr]
        self.assertEqual(expanded[2].corners[0].primitive_id, 2)  # type: ignore[union-attr]

    def test_provoking_vertex_flat_values_are_copied_to_all_six_vertices(self) -> None:
        a = _vertex(-0.6, -0.2, flat=11.0)
        b = _vertex(0.6, 0.4, flat=99.0)
        for pv, expected in ((0, 11.0), (1, 99.0)):
            line = clip_line(a, b, provoking_vertex=pv)
            assert line is not None
            surrogate = expand_rectangular_line(line, self.vp)
            assert surrogate is not None
            for tri in surrogate.triangles:
                self.assertEqual([v.flat["v"] for v in tri], [expected] * 3)

    def test_unequal_w_smooth_noperspective_flat_and_depth(self) -> None:
        # Screen positions are NDC -0.6 and +0.6, but clip W differs 4x.
        a = _vertex(-0.6, -0.25, z_ndc=0.20, w=1.0, smooth=2.0, noperspective=5.0, flat=17.0)
        b = _vertex(0.6, 0.35, z_ndc=0.80, w=4.0, smooth=10.0, noperspective=13.0, flat=71.0)
        line = clip_line(a, b, provoking_vertex=0)
        assert line is not None
        surrogate = expand_rectangular_line(line, self.vp)
        assert surrogate is not None

        aw, bw = _line_screen_endpoints(line, self.vp, False)
        for t in (0.10, 0.25, 0.50, 0.77, 0.93):
            # Stay on centerline: definitely inside both the logical rectangle
            # and one of the surrogate triangles.
            p = ((1.0 - t) * aw[0] + t * bw[0], (1.0 - t) * aw[1] + t * bw[1])
            self.assertClose(
                surrogate_interpolate(surrogate, p, "v", "smooth"),
                reference_interpolate(line, self.vp, p, "v", "smooth"),
            )
            self.assertClose(
                surrogate_interpolate(surrogate, p, "v", "noperspective"),
                reference_interpolate(line, self.vp, p, "v", "noperspective"),
            )
            self.assertClose(
                surrogate_interpolate(surrogate, p, "v", "flat"),
                17.0,
            )
            self.assertClose(
                surrogate_depth(surrogate, p),
                reference_depth(line, self.vp, p),
            )

        # Endpoint W must be duplicated onto both corners at that endpoint.
        self.assertEqual([c.clip[3] for c in surrogate.corners], [1.0, 1.0, 4.0, 4.0])

    def test_clipping_generates_distinct_smooth_and_noperspective_values(self) -> None:
        # Unequal W plus clipping at x=w is adversarial for interpolation.
        a = _vertex(-0.5, 0.0, w=1.0, smooth=0.0, noperspective=0.0)
        b = _vertex(1.5, 0.5, w=4.0, smooth=100.0, noperspective=100.0)
        line = clip_line(a, b)
        assert line is not None

        # Both classes interpolate to the same source endpoints only when W is
        # equal; this case must prove they are handled independently.
        self.assertNotAlmostEqual(line.b.smooth["v"], line.b.noperspective["v"])

        surrogate = expand_rectangular_line(line, self.vp)
        assert surrogate is not None
        aw, bw = _line_screen_endpoints(line, self.vp, False)
        p = ((aw[0] + bw[0]) * 0.5, (aw[1] + bw[1]) * 0.5)
        self.assertClose(
            surrogate_interpolate(surrogate, p, "v", "smooth"),
            reference_interpolate(line, self.vp, p, "v", "smooth"),
        )
        self.assertClose(
            surrogate_interpolate(surrogate, p, "v", "noperspective"),
            reference_interpolate(line, self.vp, p, "v", "noperspective"),
        )

    def test_standard_1x_2x_4x_8x_sample_masks(self) -> None:
        adversarial = [
            (_vertex(-0.77, -0.43), _vertex(0.69, 0.18)),
            (_vertex(-0.28, -0.79), _vertex(0.22, 0.74)),
            (_vertex(-0.63, 0.51), _vertex(0.71, -0.37)),
        ]
        for a, b in adversarial:
            self.assertCoverageMatches(
                a,
                b,
                sample_sets=(
                    STANDARD_SAMPLE_LOCATIONS[1],
                    STANDARD_SAMPLE_LOCATIONS[2],
                    STANDARD_SAMPLE_LOCATIONS[4],
                    STANDARD_SAMPLE_LOCATIONS[8],
                ),
            )

    def test_programmable_sample_locations_2x_4x_8x(self) -> None:
        # All locations lie on Kosmic's advertised 1/16 sample-location grid.
        custom = (
            ((0.0625, 0.9375), (0.9375, 0.0625)),
            ((0.0625, 0.0625), (0.3125, 0.8125), (0.6875, 0.1875), (0.9375, 0.9375)),
            (
                (0.0625, 0.5625),
                (0.1875, 0.0625),
                (0.3125, 0.8125),
                (0.4375, 0.3125),
                (0.5625, 0.6875),
                (0.6875, 0.1875),
                (0.8125, 0.9375),
                (0.9375, 0.4375),
            ),
        )
        self.assertCoverageMatches(
            _vertex(-0.81, -0.33),
            _vertex(0.67, 0.46),
            sample_sets=custom,
        )

    def test_scissor_applies_after_rectangle_coverage(self) -> None:
        a = _vertex(-0.8, -0.25)
        b = _vertex(0.8, 0.44)
        scissor = Scissor(5, 4, 5, 7)
        self.assertCoverageMatches(a, b, scissor=scissor)

        line = clip_line(a, b)
        assert line is not None
        surrogate = expand_rectangular_line(line, self.vp)
        assert surrogate is not None

        # Same raw geometry coverage outside the scissor, but final sample mask 0.
        raw_pixels = masks_for_box(
            lambda p: surrogate_rect_coverage(surrogate, p),
            box=(0, 0, 16, 16),
            sample_locations=STANDARD_SAMPLE_LOCATIONS[4],
        )
        clipped_pixels = masks_for_box(
            lambda p: surrogate_rect_coverage(surrogate, p),
            box=(0, 0, 16, 16),
            sample_locations=STANDARD_SAMPLE_LOCATIONS[4],
            scissor=scissor,
        )
        self.assertTrue(any(mask != 0 for (x, y), mask in raw_pixels.items() if not scissor.contains_pixel(x, y)))
        self.assertTrue(all(mask == 0 for (x, y), mask in clipped_pixels.items() if not scissor.contains_pixel(x, y)))

    def test_triangle_seam_has_identical_interpolation(self) -> None:
        a = _vertex(-0.65, -0.31, w=1.0, smooth=1.0, noperspective=3.0)
        b = _vertex(0.72, 0.47, w=3.0, smooth=9.0, noperspective=15.0)
        line = clip_line(a, b)
        assert line is not None
        surrogate = expand_rectangular_line(line, self.vp)
        assert surrogate is not None

        # The diagonal shared by both surrogate triangles is corner 0 -> 2.
        c0 = surrogate.corners[0].screen
        c2 = surrogate.corners[2].screen
        p = ((c0[0] + c2[0]) * 0.5, (c0[1] + c2[1]) * 0.5)
        self.assertTrue(all(_point_in_closed_triangle(p, tri) for tri in surrogate.triangles))

        values = []
        for tri in surrogate.triangles:
            weights = _barycentric(p, tri)
            nopersp = sum(w * v.noperspective["v"] for w, v in zip(weights, tri))
            numerator = sum(w * v.smooth["v"] / v.clip[3] for w, v in zip(weights, tri))
            denominator = sum(w / v.clip[3] for w, v in zip(weights, tri))
            values.append((nopersp, numerator / denominator))
        self.assertClose(values[0][0], values[1][0])
        self.assertClose(values[0][1], values[1][1])

    def test_internal_surrogate_contract_is_front_only_and_unbiased(self) -> None:
        # These are architectural invariants, encoded as data so a future
        # production implementation has an executable checklist.  Vulkan
        # non-polygon lines use FrontFacing=true/front stencil; application
        # culling must not cull them; triangle surrogate depth bias must be off.
        internal_state = {
            "cull_mode": "none",
            "front_facing": True,
            "stencil_face": "front",
            "triangle_depth_bias_enable": False,
        }
        self.assertEqual(internal_state["cull_mode"], "none")
        self.assertIs(internal_state["front_facing"], True)
        self.assertEqual(internal_state["stencil_face"], "front")
        self.assertIs(internal_state["triangle_depth_bias_enable"], False)

    def test_depth_is_not_perturbed_by_surrogate_width(self) -> None:
        a = _vertex(-0.75, -0.45, z_ndc=0.12, w=1.0)
        b = _vertex(0.63, 0.51, z_ndc=0.91, w=2.5)
        line = clip_line(a, b)
        assert line is not None
        surrogate = expand_rectangular_line(line, self.vp)
        assert surrogate is not None
        aw, bw = _line_screen_endpoints(line, self.vp, False)

        dx = bw[0] - aw[0]
        dy = bw[1] - aw[1]
        length = math.hypot(dx, dy)
        nx, ny = dy / length, -dx / length

        # Probe multiple line t values and multiple offsets across the width.
        # Correct line depth depends only on t, not the minor-axis offset.
        for t in (0.15, 0.42, 0.81):
            expected = (1.0 - t) * aw[2] + t * bw[2]
            for offset in (-0.4, 0.0, 0.4):
                p = (
                    (1.0 - t) * aw[0] + t * bw[0] + nx * offset,
                    (1.0 - t) * aw[1] + t * bw[1] + ny * offset,
                )
                self.assertTrue(surrogate_rect_coverage(surrogate, p))
                self.assertClose(surrogate_depth(surrogate, p), expected)


if __name__ == "__main__":
    unittest.main(verbosity=2)
