#!/usr/bin/env python3
"""Reference model for Vulkan polygon-mode POINT clipping semantics.

This is intentionally not production driver code.  It proves the data-flow
contract needed by a KosmicKrisp internal primitive-processing stage:
triangle -> cull-distance reject -> homogeneous clipping -> generated
interpolated vertices -> framebuffer facing/culling -> one point record per
final polygon vertex.

The interpolation rules mirror Mesa's draw clipper:
* smooth/perspective outputs use the homogeneous clip-edge parameter
* noperspective outputs use the post-divide screen-space edge parameter
* flat outputs are copied from the original provoking vertex
"""

from __future__ import annotations

from dataclasses import dataclass, replace
import math
import unittest
from typing import Callable, Dict, List, Sequence, Tuple


Vec4 = Tuple[float, float, float, float]


@dataclass(frozen=True)
class Vertex:
    clip: Vec4
    smooth: Dict[str, float]
    noperspective: Dict[str, float]
    flat: Dict[str, float]
    clip_dist: Tuple[float, ...] = ()
    cull_dist: Tuple[float, ...] = ()


@dataclass(frozen=True)
class Viewport:
    x: float
    y: float
    width: float
    height: float
    min_depth: float = 0.0
    max_depth: float = 1.0


@dataclass(frozen=True)
class Scissor:
    x: float
    y: float
    width: float
    height: float


@dataclass(frozen=True)
class PointRecord:
    clip: Vec4
    window: Tuple[float, float, float]
    smooth: Dict[str, float]
    noperspective: Dict[str, float]
    flat: Dict[str, float]
    front_facing: bool
    primitive_id: int
    point_size: float = 1.0


def _lerp(a: float, b: float, t: float) -> float:
    return a + (b - a) * t


def _lerp_map(a: Dict[str, float], b: Dict[str, float], t: float) -> Dict[str, float]:
    assert a.keys() == b.keys()
    return {key: _lerp(a[key], b[key], t) for key in a}


def _lerp_tuple(a: Sequence[float], b: Sequence[float], t: float) -> Tuple[float, ...]:
    assert len(a) == len(b)
    return tuple(_lerp(x, y, t) for x, y in zip(a, b))


def _screen_t(a: Vertex, b: Vertex, dst_clip: Vec4, fallback_t: float) -> float:
    """Mesa draw_pipe_clip-style screen-space edge t for noperspective IO."""
    for axis in (0, 1):
        if a.clip[axis] != b.clip[axis]:
            a_coord = a.clip[axis] / a.clip[3]
            b_coord = b.clip[axis] / b.clip[3]
            dst_coord = dst_clip[axis] / dst_clip[3]
            denom = b_coord - a_coord
            if denom != 0.0:
                return (dst_coord - a_coord) / denom
    return fallback_t


def _intersect(a: Vertex, b: Vertex, da: float, db: float, flat: Dict[str, float]) -> Vertex:
    # da >= 0 is inside.  Along a->b the signed distance crosses zero at:
    # da + t * (db - da) = 0.
    t = da / (da - db)
    clip = tuple(_lerp(x, y, t) for x, y in zip(a.clip, b.clip))
    assert len(clip) == 4
    nopersp_t = _screen_t(a, b, clip, t)

    return Vertex(
        clip=clip,  # type: ignore[arg-type]
        smooth=_lerp_map(a.smooth, b.smooth, t),
        noperspective=_lerp_map(a.noperspective, b.noperspective, nopersp_t),
        flat=dict(flat),
        clip_dist=_lerp_tuple(a.clip_dist, b.clip_dist, t),
        cull_dist=_lerp_tuple(a.cull_dist, b.cull_dist, t),
    )


def _clip_against(
    polygon: Sequence[Vertex],
    distance: Callable[[Vertex], float],
    flat: Dict[str, float],
) -> List[Vertex]:
    if not polygon:
        return []

    out: List[Vertex] = []
    prev = polygon[-1]
    dprev = distance(prev)
    prev_inside = dprev >= 0.0

    for cur in polygon:
        dcur = distance(cur)
        cur_inside = dcur >= 0.0

        if cur_inside:
            if not prev_inside:
                out.append(_intersect(prev, cur, dprev, dcur, flat))
            out.append(cur)
        elif prev_inside:
            out.append(_intersect(prev, cur, dprev, dcur, flat))

        prev = cur
        dprev = dcur
        prev_inside = cur_inside

    return out


def _viewport(vertex: Vertex, vp: Viewport, negative_one_to_one: bool) -> Tuple[float, float, float]:
    x, y, z, w = vertex.clip
    ndc_x, ndc_y, ndc_z = x / w, y / w, z / w
    xf = vp.x + (ndc_x + 1.0) * vp.width * 0.5
    yf = vp.y + (ndc_y + 1.0) * vp.height * 0.5

    if negative_one_to_one:
        zf = vp.min_depth + (ndc_z + 1.0) * 0.5 * (vp.max_depth - vp.min_depth)
    else:
        zf = vp.min_depth + ndc_z * (vp.max_depth - vp.min_depth)

    return xf, yf, zf


def _vulkan_area(polygon: Sequence[Vertex], vp: Viewport, negative_one_to_one: bool) -> float:
    fb = [_viewport(v, vp, negative_one_to_one) for v in polygon]
    cross_sum = 0.0
    for i, (x0, y0, _) in enumerate(fb):
        x1, y1, _ = fb[(i + 1) % len(fb)]
        cross_sum += x0 * y1 - x1 * y0
    # Vulkan defines positive area as counter-clockwise in framebuffer
    # coordinates using the negative of the usual shoelace sign.
    return -0.5 * cross_sum


def polygon_mode_point(
    triangle: Sequence[Vertex],
    viewport: Viewport,
    *,
    front_face: str = "ccw",
    cull_mode: str = "none",
    depth_clip_enable: bool = True,
    negative_one_to_one: bool = False,
    provoking_vertex: int = 0,
    primitive_id: int = 0,
) -> List[PointRecord]:
    assert len(triangle) == 3
    assert front_face in {"ccw", "cw"}
    assert cull_mode in {"none", "front", "back", "front_and_back"}
    assert 0 <= provoking_vertex < 3

    if cull_mode == "front_and_back":
        return []

    # Cull-distance rejection happens before clip-volume clipping.  A primitive
    # is discarded if any enabled cull half-space is negative at every vertex.
    cull_count = len(triangle[0].cull_dist)
    assert all(len(v.cull_dist) == cull_count for v in triangle)
    for index in range(cull_count):
        if all(v.cull_dist[index] < 0.0 for v in triangle):
            return []

    flat = dict(triangle[provoking_vertex].flat)
    polygon = [replace(v, flat=dict(flat)) for v in triangle]

    # Vulkan clip volume: x/y frustum always; z near/far only with depth clip.
    planes: List[Callable[[Vertex], float]] = [
        lambda v: v.clip[0] + v.clip[3],  # left:  -w <= x
        lambda v: v.clip[3] - v.clip[0],  # right:  x <= w
        lambda v: v.clip[1] + v.clip[3],  # bottom: -w <= y
        lambda v: v.clip[3] - v.clip[1],  # top:     y <= w
    ]
    if depth_clip_enable:
        if negative_one_to_one:
            planes.append(lambda v: v.clip[2] + v.clip[3])  # -w <= z
        else:
            planes.append(lambda v: v.clip[2])              #  0 <= z
        planes.append(lambda v: v.clip[3] - v.clip[2])      #  z <= w

    for plane in planes:
        polygon = _clip_against(polygon, plane, flat)
        if len(polygon) < 3:
            return []

    # User clip distances add independent clip half-spaces.
    clip_count = len(triangle[0].clip_dist)
    assert all(len(v.clip_dist) == clip_count for v in triangle)
    for index in range(clip_count):
        polygon = _clip_against(polygon, lambda v, i=index: v.clip_dist[i], flat)
        if len(polygon) < 3:
            return []

    area = _vulkan_area(polygon, viewport, negative_one_to_one)
    front = area > 0.0 if front_face == "ccw" else area < 0.0

    if (cull_mode == "front" and front) or (cull_mode == "back" and not front):
        return []

    return [
        PointRecord(
            clip=v.clip,
            window=_viewport(v, viewport, negative_one_to_one),
            smooth=dict(v.smooth),
            noperspective=dict(v.noperspective),
            flat=dict(flat),
            front_facing=front,
            primitive_id=primitive_id,
        )
        for v in polygon
    ]


def sample_covered_by_point_and_scissor(
    point: PointRecord, sample_x: float, sample_y: float, scissor: Scissor
) -> bool:
    """Model only point/scissor coverage ordering, not fragment shading."""
    px, py, _ = point.window
    half = point.point_size * 0.5
    in_point = (px - half <= sample_x <= px + half) and (py - half <= sample_y <= py + half)
    in_scissor = (
        scissor.x <= sample_x < scissor.x + scissor.width
        and scissor.y <= sample_y < scissor.y + scissor.height
    )
    return in_point and in_scissor


class PointClipReferenceTests(unittest.TestCase):
    def setUp(self) -> None:
        self.vp = Viewport(0.0, 0.0, 100.0, 100.0, 0.0, 1.0)

    @staticmethod
    def v(
        clip: Vec4,
        *,
        smooth: float = 0.0,
        nopersp: float = 0.0,
        flat: float = 0.0,
        clip_dist: Tuple[float, ...] = (),
        cull_dist: Tuple[float, ...] = (),
    ) -> Vertex:
        return Vertex(
            clip=clip,
            smooth={"v": smooth},
            noperspective={"v": nopersp},
            flat={"v": flat},
            clip_dist=clip_dist,
            cull_dist=cull_dist,
        )

    def test_inside_triangle_yields_three_points(self) -> None:
        tri = [
            self.v((-0.5, -0.5, 0.2, 1.0)),
            self.v((0.5, -0.5, 0.4, 1.0)),
            self.v((0.0, 0.5, 0.8, 1.0)),
        ]
        out = polygon_mode_point(tri, self.vp, primitive_id=7)
        self.assertEqual(len(out), 3)
        self.assertTrue(all(p.point_size == 1.0 for p in out))
        self.assertEqual({p.primitive_id for p in out}, {7})

    def test_right_plane_clipping_triangle_yields_quadrilateral_points(self) -> None:
        tri = [
            self.v((-0.5, -0.5, 0.2, 1.0)),
            self.v((1.5, -0.5, 0.6, 1.0)),
            self.v((0.0, 0.5, 0.8, 1.0)),
        ]
        out = polygon_mode_point(tri, self.vp)
        self.assertEqual(len(out), 4)
        on_right = [p for p in out if math.isclose(p.clip[0] / p.clip[3], 1.0, abs_tol=1e-9)]
        self.assertEqual(len(on_right), 2)

    def test_fully_clipped_triangle_yields_zero_points(self) -> None:
        tri = [
            self.v((2.0, -0.5, 0.2, 1.0)),
            self.v((2.0, 0.0, 0.4, 1.0)),
            self.v((2.0, 0.5, 0.6, 1.0)),
        ]
        self.assertEqual(polygon_mode_point(tri, self.vp), [])

    def test_facing_and_culling_use_post_clip_framebuffer_polygon(self) -> None:
        tri = [
            self.v((-0.5, -0.5, 0.2, 1.0)),
            self.v((1.5, -0.5, 0.6, 1.0)),
            self.v((0.0, 0.5, 0.8, 1.0)),
        ]
        uncull = polygon_mode_point(tri, self.vp, front_face="ccw")
        self.assertEqual(len(uncull), 4)
        self.assertTrue(all(not p.front_facing for p in uncull))
        self.assertEqual(polygon_mode_point(tri, self.vp, front_face="ccw", cull_mode="back"), [])
        self.assertEqual(len(polygon_mode_point(tri, self.vp, front_face="ccw", cull_mode="front")), 4)

        # A negative-height viewport flips framebuffer-space orientation.
        flipped = polygon_mode_point(
            tri,
            Viewport(0.0, 100.0, 100.0, -100.0),
            front_face="ccw",
        )
        self.assertEqual(len(flipped), 4)
        self.assertTrue(all(p.front_facing for p in flipped))

    def test_generated_vertex_interpolation_distinguishes_smooth_noperspective_flat(self) -> None:
        tri = [
            self.v((0.0, 0.0, 0.2, 1.0), smooth=0.0, nopersp=0.0, flat=11.0),
            self.v((4.0, 0.0, 1.0, 2.0), smooth=12.0, nopersp=12.0, flat=22.0),
            self.v((0.0, 1.0, 0.5, 1.0), smooth=24.0, nopersp=24.0, flat=33.0),
        ]
        out = polygon_mode_point(tri, self.vp, provoking_vertex=2)
        generated = [
            p for p in out
            if math.isclose(p.clip[0] / p.clip[3], 1.0, abs_tol=1e-9)
            and math.isclose(p.clip[1] / p.clip[3], 0.0, abs_tol=1e-9)
        ]
        self.assertEqual(len(generated), 1)
        p = generated[0]

        # Right-plane distances are +1 at v0 and -2 at v1: clip-space t=1/3.
        self.assertAlmostEqual(p.smooth["v"], 4.0, places=7)
        # NDC x runs 0 -> 2 and the generated point is at x=1: screen t=1/2.
        self.assertAlmostEqual(p.noperspective["v"], 6.0, places=7)
        # Flat value is pre-resolved from the original provoking vertex.
        self.assertEqual(p.flat["v"], 33.0)

    def test_generated_depth_is_from_interpolated_clip_position_then_viewport(self) -> None:
        tri = [
            self.v((0.0, 0.0, 0.2, 1.0)),
            self.v((4.0, 0.0, 1.0, 2.0)),
            self.v((0.0, 1.0, 0.5, 1.0)),
        ]
        vp = Viewport(0.0, 0.0, 100.0, 100.0, 0.2, 0.8)
        out = polygon_mode_point(tri, vp)
        p = next(
            p for p in out
            if math.isclose(p.clip[0] / p.clip[3], 1.0, abs_tol=1e-9)
            and math.isclose(p.clip[1] / p.clip[3], 0.0, abs_tol=1e-9)
        )
        # z_clip = 0.2 + (1/3)*(1.0-0.2) = 0.46666..., w=1.333...
        # z_ndc=0.35; viewport [0.2,0.8] => 0.41.
        self.assertAlmostEqual(p.window[2], 0.41, places=7)

    def test_user_clip_distance_generates_intersections_and_cull_distance_rejects(self) -> None:
        tri = [
            self.v((-0.5, -0.5, 0.2, 1.0), clip_dist=(1.0,), cull_dist=(-1.0,)),
            self.v((0.5, -0.5, 0.4, 1.0), clip_dist=(-1.0,), cull_dist=(-1.0,)),
            self.v((0.0, 0.5, 0.8, 1.0), clip_dist=(1.0,), cull_dist=(1.0,)),
        ]
        out = polygon_mode_point(tri, self.vp)
        self.assertEqual(len(out), 4)

        rejected = [
            replace(v, cull_dist=(-1.0,))
            for v in tri
        ]
        self.assertEqual(polygon_mode_point(rejected, self.vp), [])

    def test_depth_clip_disable_keeps_out_of_depth_range_triangle(self) -> None:
        tri = [
            self.v((-0.5, -0.5, 2.0, 1.0)),
            self.v((0.5, -0.5, 2.0, 1.0)),
            self.v((0.0, 0.5, 2.0, 1.0)),
        ]
        self.assertEqual(polygon_mode_point(tri, self.vp), [])
        self.assertEqual(len(polygon_mode_point(tri, self.vp, depth_clip_enable=False)), 3)

    def test_viewport_then_scissor_is_raster_coverage_not_geometry_clipping(self) -> None:
        tri = [
            self.v((-0.5, -0.5, 0.2, 1.0)),
            self.v((0.5, -0.5, 0.4, 1.0)),
            self.v((0.0, 0.0, 0.8, 1.0)),
        ]
        out = polygon_mode_point(tri, self.vp)
        p = next(p for p in out if math.isclose(p.window[0], 50.0) and math.isclose(p.window[1], 50.0))

        self.assertTrue(
            sample_covered_by_point_and_scissor(p, 50.0, 50.0, Scissor(40.0, 40.0, 20.0, 20.0))
        )
        self.assertFalse(
            sample_covered_by_point_and_scissor(p, 50.0, 50.0, Scissor(60.0, 60.0, 20.0, 20.0))
        )
        # Scissor never changes the generated point records themselves.
        self.assertEqual(len(out), 3)

    def test_multisample_locations_use_native_one_pixel_point_coverage(self) -> None:
        tri = [
            self.v((-0.5, -0.5, 0.2, 1.0)),
            self.v((0.5, -0.5, 0.4, 1.0)),
            self.v((0.0, 0.0, 0.8, 1.0)),
        ]
        out = polygon_mode_point(tri, self.vp)
        p = next(p for p in out if math.isclose(p.window[0], 50.0) and math.isclose(p.window[1], 50.0))
        scissor = Scissor(0.0, 0.0, 100.0, 100.0)

        # Stay away from exact boundaries: this checks per-sample coverage for
        # the required native 1.0-pixel point without asserting edge tie rules.
        self.assertTrue(sample_covered_by_point_and_scissor(p, 49.75, 49.75, scissor))
        self.assertTrue(sample_covered_by_point_and_scissor(p, 50.25, 50.25, scissor))
        self.assertFalse(sample_covered_by_point_and_scissor(p, 49.25, 50.0, scissor))
        self.assertFalse(sample_covered_by_point_and_scissor(p, 50.75, 50.0, scissor))


if __name__ == "__main__":
    unittest.main(verbosity=2)
