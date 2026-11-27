//! Shared geometry for the guest image, cursor, and desktop input.
//!
//! Coordinates are `AppKit` points with a bottom-left origin. Guest axes have a
//! top-left origin. No screen backing scale enters the input transform.

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GuestViewport {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Linux's CVT mode generator rounds horizontal display pixels down to an
/// eight-pixel character-cell boundary. Ask for that exact width so Home does
/// not wait for a mode the guest can never report back.
#[must_use]
pub fn align_guest_mode(width: u32, height: u32) -> (u32, u32) {
    ((width / 8).max(1) * 8, (height / 2).max(1) * 2)
}

impl GuestViewport {
    #[must_use]
    pub fn fit(width: f64, height: f64, guest_width: u32, guest_height: u32) -> Self {
        if !width.is_finite()
            || !height.is_finite()
            || width <= 0.0
            || height <= 0.0
            || guest_width == 0
            || guest_height == 0
        {
            return Self::default();
        }
        let scale = (width / f64::from(guest_width)).min(height / f64::from(guest_height));
        let fitted_width = f64::from(guest_width) * scale;
        let fitted_height = f64::from(guest_height) * scale;
        Self {
            x: (width - fitted_width) / 2.0,
            y: (height - fitted_height) / 2.0,
            width: fitted_width,
            height: fitted_height,
        }
    }

    /// Keep the guest at its requested point size whenever it fits, centering
    /// it in larger host content. If the Mac display is physically too small,
    /// fall back to an aspect-preserving downscale rather than cropping edges.
    #[must_use]
    pub fn native_or_fit(
        width: f64,
        height: f64,
        guest_width: u32,
        guest_height: u32,
        pixels_per_point: f64,
    ) -> Self {
        if !pixels_per_point.is_finite() || pixels_per_point <= 0.0 {
            return Self::default();
        }
        let native_width = f64::from(guest_width) / pixels_per_point;
        let native_height = f64::from(guest_height) / pixels_per_point;
        if !width.is_finite()
            || !height.is_finite()
            || width <= 0.0
            || height <= 0.0
            || native_width <= 0.0
            || native_height <= 0.0
        {
            return Self::default();
        }
        let scale = (width / native_width).min(height / native_height).min(1.0);
        let fitted_width = native_width * scale;
        let fitted_height = native_height * scale;
        Self {
            x: (width - fitted_width) / 2.0,
            y: (height - fitted_height) / 2.0,
            width: fitted_width,
            height: fitted_height,
        }
    }

    /// Letterbox clicks are ignored; an already-active drag clamps at the edge
    /// so release is delivered even when it happens outside the guest image.
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn absolute(self, x: f64, y: f64, dragging: bool) -> Option<(u16, u16)> {
        if self.width <= 0.0 || self.height <= 0.0 || !x.is_finite() || !y.is_finite() {
            return None;
        }
        let nx = (x - self.x) / self.width;
        let ny = 1.0 - (y - self.y) / self.height;
        if !dragging && (!(0.0..=1.0).contains(&nx) || !(0.0..=1.0).contains(&ny)) {
            return None;
        }
        Some((
            (nx.clamp(0.0, 1.0) * 32_767.0).round() as u16,
            (ny.clamp(0.0, 1.0) * 32_767.0).round() as u16,
        ))
    }
}

/// Keep subpixel motion instead of turning every tiny delta into a whole tick.
#[derive(Debug, Default)]
pub struct RelativeAccumulator {
    remainder: f64,
}

impl RelativeAccumulator {
    #[allow(clippy::cast_possible_truncation)]
    pub fn push(&mut self, value: f64) -> i32 {
        if !value.is_finite() {
            return 0;
        }
        let total = (self.remainder + value).clamp(-32_767.0, 32_767.0);
        let whole = total.trunc();
        self.remainder = total - whole;
        whole as i32
    }
    pub fn reset(&mut self) {
        self.remainder = 0.0;
    }
}

/// Coalesce native live-resize notifications without changing the active scanout.
/// The last guest frame continues to fit the host view while a drag is in flight.
/// Only a stable final size is eligible for a guest modeset; callers acknowledge
/// a request only after the transport accepts it.
#[derive(Debug, Default)]
pub struct ResizeDebouncer {
    pending: Option<((u32, u32), std::time::Instant)>,
}

impl ResizeDebouncer {
    pub const SETTLE_TIME: std::time::Duration = std::time::Duration::from_millis(150);

    #[must_use]
    pub fn ready(
        &mut self,
        desired: (u32, u32),
        last_requested: (u32, u32),
        live_resize: bool,
        now: std::time::Instant,
    ) -> bool {
        if desired == last_requested || desired.0 == 0 || desired.1 == 0 {
            self.pending = None;
            return false;
        }
        if live_resize || self.pending.is_none_or(|(size, _)| size != desired) {
            self.pending = Some((desired, now));
            return false;
        }
        self.pending
            .is_some_and(|(_, since)| now.saturating_duration_since(since) >= Self::SETTLE_TIME)
    }

    pub fn reset(&mut self) {
        self.pending = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dragged_window_requests_a_mode_linux_can_report() {
        assert_eq!(align_guest_mode(2338, 1316), (2336, 1316));
        assert_eq!(align_guest_mode(3024, 1700), (3024, 1700));
    }
    #[test]
    fn all_four_guest_edges_remain_visible_in_any_window() {
        for (w, h) in [
            (640.0, 360.0),
            (1180.0, 792.0),
            (1512.0, 982.0),
            (700.0, 950.0),
        ] {
            let v = GuestViewport::fit(w, h, 1920, 1080);
            assert!(
                v.x >= 0.0 && v.y >= 0.0 && v.x + v.width <= w + 1e-8 && v.y + v.height <= h + 1e-8
            );
            assert!((v.width / v.height - 16.0 / 9.0).abs() < 1e-8);
            assert_eq!(v.absolute(v.x, v.y + v.height, false), Some((0, 0)));
            assert_eq!(v.absolute(v.x + v.width, v.y, false), Some((32767, 32767)));
        }
    }
    #[test]
    fn gta_mode_change_fits_the_same_mac_window_then_scales_on_host_resize() {
        let original = GuestViewport::fit(1512.0, 948.0, 1280, 720);
        let game_mode = GuestViewport::fit(1512.0, 948.0, 800, 500);
        assert!((game_mode.width - 1512.0).abs() < f64::EPSILON);
        assert!((game_mode.height - 945.0).abs() < f64::EPSILON);
        assert!((game_mode.y - 1.5).abs() < f64::EPSILON);
        assert!(original.y > game_mode.y);
        let resized = GuestViewport::fit(1000.0, 900.0, 800, 500);
        assert!((resized.width - 1000.0).abs() < f64::EPSILON);
        assert!((resized.height - 625.0).abs() < f64::EPSILON);
        assert!((resized.y - 137.5).abs() < f64::EPSILON);
        assert_eq!(resized.absolute(500.0, 450.0, false), Some((16384, 16384)));
        assert_eq!(resized.absolute(500.0, 10.0, false), None);
    }
    #[test]
    fn letterbox_clicks_do_not_move_the_guest_but_drags_release_at_boundary() {
        let v = GuestViewport::fit(1000.0, 1000.0, 1920, 1080);
        assert_eq!(v.absolute(500.0, 10.0, false), None);
        assert_eq!(v.absolute(-10.0, 1100.0, true), Some((0, 0)));
        assert_eq!(v.absolute(500.0, 500.0, false), Some((16384, 16384)));
    }
    #[test]
    fn input_mapping_is_independent_of_guest_resolution_and_retina() {
        assert_eq!(
            GuestViewport::fit(960.0, 540.0, 1920, 1080).absolute(240.0, 405.0, false),
            GuestViewport::fit(960.0, 540.0, 1280, 720).absolute(240.0, 405.0, false)
        );
    }
    #[test]
    fn invalid_and_minimized_geometry_is_not_divided_by_zero() {
        assert_eq!(
            GuestViewport::fit(0.0, 10.0, 1280, 720).absolute(0.0, 0.0, false),
            None
        );
        assert_eq!(
            GuestViewport::fit(f64::NAN, 10.0, 1280, 720),
            GuestViewport::default()
        );
    }
    #[test]
    fn small_relative_motion_does_not_get_artificially_accelerated() {
        let mut a = RelativeAccumulator::default();
        assert_eq!(a.push(0.25), 0);
        assert_eq!(a.push(0.25), 0);
        assert_eq!(a.push(0.25), 0);
        assert_eq!(a.push(0.25), 1);
        assert_eq!(a.push(-0.5), 0);
        assert_eq!(a.push(-0.5), -1);
        assert_eq!(a.push(f64::NAN), 0);
        a.reset();
        assert_eq!(a.push(0.5), 0);
    }

    #[test]
    fn live_drag_emits_no_intermediate_guest_modes() {
        let mut resize = ResizeDebouncer::default();
        let start = std::time::Instant::now();
        for index in 0..100 {
            assert!(!resize.ready(
                (1280 + index, 800),
                (1280, 720),
                true,
                start + std::time::Duration::from_millis(u64::from(index) * 20),
            ));
        }
        let end = start + std::time::Duration::from_secs(2);
        assert!(!resize.ready((1379, 800), (1280, 720), false, end));
        assert!(resize.ready(
            (1379, 800),
            (1280, 720),
            false,
            end + ResizeDebouncer::SETTLE_TIME
        ));
        assert!(!resize.ready(
            (1379, 800),
            (1379, 800),
            false,
            end + ResizeDebouncer::SETTLE_TIME
        ));
    }

    #[test]
    fn programmatic_resize_coalesces_and_transport_failure_can_retry() {
        let mut resize = ResizeDebouncer::default();
        let start = std::time::Instant::now();
        assert!(!resize.ready((1920, 1080), (1280, 720), false, start));
        let changed = start + ResizeDebouncer::SETTLE_TIME;
        assert!(!resize.ready((2000, 1200), (1280, 720), false, changed));
        let settled = changed + ResizeDebouncer::SETTLE_TIME;
        assert!(resize.ready((2000, 1200), (1280, 720), false, settled));
        // A failed send does not update last_requested, so the same size retries.
        assert!(resize.ready((2000, 1200), (1280, 720), false, settled));
        assert!(!resize.ready((2000, 1200), (2000, 1200), false, settled));
    }

    #[test]
    fn resize_reset_and_return_to_original_discard_pending_mode() {
        let mut resize = ResizeDebouncer::default();
        let now = std::time::Instant::now();
        assert!(!resize.ready((1920, 1080), (1280, 720), false, now));
        assert!(!resize.ready((1280, 720), (1280, 720), false, now));
        assert!(!resize.ready(
            (1920, 1080),
            (1280, 720),
            false,
            now + ResizeDebouncer::SETTLE_TIME
        ));
        resize.reset();
        assert!(!resize.ready(
            (1920, 1080),
            (1280, 720),
            false,
            now + ResizeDebouncer::SETTLE_TIME
        ));
        assert!(!resize.ready((0, 1080), (1280, 720), false, now));
    }

    #[test]
    fn fixed_mode_does_not_upscale_but_still_prevents_crop() {
        let large = GuestViewport::native_or_fit(1600.0, 1000.0, 1280, 720, 1.0);
        assert!((large.width - 1280.0).abs() < f64::EPSILON);
        assert!((large.height - 720.0).abs() < f64::EPSILON);
        assert!((large.x - 160.0).abs() < f64::EPSILON);
        assert!((large.y - 140.0).abs() < f64::EPSILON);

        let small = GuestViewport::native_or_fit(640.0, 360.0, 1280, 720, 1.0);
        assert_eq!(small, GuestViewport::fit(640.0, 360.0, 1280, 720));

        let retina = GuestViewport::native_or_fit(900.0, 600.0, 1280, 720, 2.0);
        assert!((retina.width - 640.0).abs() < f64::EPSILON);
        assert!((retina.height - 360.0).abs() < f64::EPSILON);
    }
}
