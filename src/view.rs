//! Camera in physical pixels. The two poses share an image-space anchor
//! throughout a wheel gesture, including when the user reverses direction.
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Default, Debug)]
struct Pose {
    scale: f64,
    offset: [f64; 2],
}

// Critically damped in log scale. A detent feels the same at 8% and 800%.
// A small initial velocity gives an immediate response without a large first step.
const OMEGA: f64 = 64.;
const ATTACK: f64 = 0.14;
const TOGGLE_TIME: Duration = Duration::from_millis(110);

#[derive(Clone, Default)]
pub struct View {
    frame: [f64; 2],
    image: [f64; 2],
    fit: bool,
    pose: Pose,
    target: Pose,
    // The last intentional framing. A tiny intervening picture may force
    // both magnification and position to clamp, without changing this pair.
    reference: Option<([f64; 2], Pose)>,
    tick: Option<Instant>,
    toggle_from: Option<Pose>,
    velocity: f64,
    // Keep the wheel's requested distance separate from the animated
    // destination when the user reverses a fast, unfinished gesture.
    origin: f64,
    requested: f64,
}

impl View {
    pub fn reset(&mut self, w: u32, h: u32) {
        self.image = [w as f64, h as f64];
        self.fit();
    }

    /// Turn around the center of the window. The subject under the center
    /// stays there at manual zoom, while a fitted image re-fits the new shape.
    pub fn turn(&mut self, clockwise: bool) {
        self.image.swap(0, 1);
        if self.fit {
            self.fit();
            return;
        }
        let rotate = |[x, y]: [f64; 2]| if clockwise { [-y, x] } else { [y, -x] };
        self.pose.offset = rotate(self.pose.offset);
        if let Some((size, pose)) = &mut self.reference {
            size.swap(0, 1);
            pose.offset = rotate(pose.offset);
        }
        self.clamp();
        self.stop();
    }

    /// When camera JPEG and sensor data have the same framing, keep the
    /// subject and field of view even if they have different pixel counts.
    pub fn change_source(&mut self, w: u32, h: u32) {
        self.reference = None;
        let size = [w as f64, h as f64];
        let ratio = [self.image[0] / size[0], self.image[1] / size[1]];
        if self.fit || (ratio[0] / ratio[1] - 1.).abs() > 0.01 {
            self.reset(w, h);
            return;
        }
        let old = self.pose;
        self.image = size;
        self.pose.scale = (old.scale * ratio[0]).clamp(self.minimum_scale(), 64.);
        self.pose.offset =
            std::array::from_fn(|i| old.offset[i] * self.pose.scale / (old.scale * ratio[i]));
        self.clamp();
        self.stop();
    }

    /// Compare successive pictures at one magnification. Preserve the
    /// relative point under the window center, including on different
    /// resolutions. Fitted photos continue to follow the window.
    pub fn keep_view(&mut self, w: u32, h: u32) {
        if self.fit || self.image.contains(&0.) {
            self.reset(w, h);
            return;
        }
        // A cache hit can arrive before a double-click or wheel zoom
        // reaches its endpoint. Never lock a transient animation sample.
        let (previous, pose) = *self.reference.get_or_insert((self.image, self.target));
        self.image = [w as f64, h as f64];
        let scale = pose.scale.max(self.minimum_scale());
        self.pose.offset = std::array::from_fn(|i| {
            pose.offset[i] * (self.image[i] / previous[i]) * (scale / pose.scale)
        });
        self.pose.scale = scale;
        self.clamp();
        self.stop();
    }

    pub fn forget_reference(&mut self) {
        self.reference = None;
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        self.frame = [w as f64, h as f64];
        if self.fit {
            self.fit();
        } else {
            self.clamp();
            self.stop();
        }
    }

    fn fit_scale(&self) -> f64 {
        (self.frame[0] / self.image[0])
            .min(self.frame[1] / self.image[1])
            .min(1.0)
    }

    fn minimum_scale(&self) -> f64 {
        self.fit_scale()
            .min(32. / self.image[0].max(self.image[1]))
            .max(0.00001)
    }

    fn settle_wheel(&mut self) {
        // Returning all the way to a centered fit should restore fit-mode
        // resize and drag slop. Don't snap a deliberately panned composition.
        if (self.pose.scale / self.fit_scale() - 1.).abs() < 1e-10
            && self.pose.offset.iter().all(|v| v.abs() < 1e-6)
        {
            self.fit();
        } else {
            self.stop();
        }
    }

    pub fn fitted(&self) -> bool {
        self.fit
    }

    pub fn fit(&mut self) {
        self.reference = None;
        self.fit = true;
        self.pose = Pose {
            scale: self.fit_scale(),
            offset: [0.; 2],
        };
        self.stop();
    }

    pub fn center(&self) -> [f64; 2] {
        self.frame.map(|n| n * 0.5)
    }
    pub fn scale(&self) -> f64 {
        self.pose.scale
    }
    pub fn target_scale(&self) -> f64 {
        self.target.scale
    }
    pub fn animating(&self) -> bool {
        self.tick.is_some()
    }

    pub fn rect(&self) -> [f32; 4] {
        self.project(self.pose)
    }

    pub fn target_rect(&self) -> [f32; 4] {
        self.project(self.target)
    }

    fn project(&self, pose: Pose) -> [f32; 4] {
        let mut r = [0.; 4];
        for i in 0..2 {
            let size = self.image[i] * pose.scale;
            let start = (self.frame[i] - size) * 0.5 + pose.offset[i];
            // At 1:1 never interpolate between adjacent sensor pixels.
            let origin = if pose.scale == 1. {
                // Resolve both half-pixel ties in the same direction,
                // even as a one-pixel pan crosses the window origin.
                (start + 0.5).floor()
            } else {
                start
            };
            // Round the two endpoints independently, keeping a pinned far
            // edge steady even when the opposite edge is far off screen.
            r[i] = origin as f32;
            r[i + 2] = (origin + size) as f32;
        }
        r
    }

    pub fn stop(&mut self) {
        // A press can interrupt the return to fit before it reaches center.
        if self.toggle_from.take().is_some() && self.fit {
            self.fit = self.pose.scale == self.fit_scale() && self.pose.offset == [0.; 2];
        }
        self.tick = None;
        self.velocity = 0.;
        self.target = self.pose;
        self.origin = self.pose.scale;
        self.requested = self.origin;
    }

    pub fn pan(&mut self, dx: f64, dy: f64) {
        self.reference = None;
        self.fit = false;
        self.pose.offset[0] += dx;
        self.pose.offset[1] += dy;
        self.clamp();
        self.stop();
    }

    fn clamp(&mut self) {
        for i in 0..2 {
            let dim = self.image[i] * self.pose.scale;
            let limit =
                ((dim + self.frame[i]) * 0.5 - dim.min(48.).min(self.frame[i] * 0.5)).max(0.);
            self.pose.offset[i] = self.pose.offset[i].clamp(-limit, limit);
        }
    }

    pub fn actual(&mut self, pointer: [f64; 2]) {
        self.zoom_to(1., pointer);
        self.pose = self.target;
        self.clamp();
        self.stop();
    }

    pub fn toggle(&mut self, pointer: [f64; 2]) {
        let from = self.pose;
        if self.target.scale == 1. && !self.fit {
            self.fit();
        } else {
            self.actual(pointer);
        }
        // Only double-clicks travel. Z and the keyboard shortcuts stay instant.
        if self.target.scale != from.scale || self.target.offset != from.offset {
            self.pose = from;
            self.toggle_from = Some(from);
            self.tick = Some(Instant::now());
        }
    }

    pub fn wheel(&mut self, steps: f64, pointer: [f64; 2]) {
        if steps == 0. {
            return;
        }
        if self.toggle_from.is_some() {
            self.stop();
        }
        let min = self.minimum_scale();
        let previous = self.requested;
        self.requested = (previous * 2f64.powf(steps / 4.)).clamp(min, 64.);
        if (self.requested - 1.).abs() < 1e-7 {
            self.requested = 1.;
        } else if (self.requested / self.origin - 1.).abs() < 1e-12 {
            self.requested = self.origin;
        }
        let mut scale = self.requested;
        // On a fast reversal the requested pose may still be ahead of
        // the photo. Brake immediately and spread the return detents over
        // the distance actually travelled. Equal opposite input always
        // returns to the starting scale, including sub-detent wheels.
        if (scale - self.origin) * steps < 0.
            && (self.pose.scale - self.origin) * steps < 0.
            && ((scale - self.pose.scale) * steps <= 0. || self.target.scale != previous)
        {
            let from = if (self.target.scale - self.pose.scale) * steps > 0. {
                self.target.scale
            } else {
                self.pose.scale
            };
            let remaining = (scale / self.origin).ln() / (previous / self.origin).ln();
            scale = self.origin * (from / self.origin).powf(remaining);
        }
        self.zoom_to(scale, pointer);
        if !self.animating() {
            self.settle_wheel();
        }
    }

    fn zoom_to(&mut self, scale: f64, pointer: [f64; 2]) {
        self.reference = None;
        self.fit = false;
        let ratio = scale / self.pose.scale;
        for (i, p) in pointer.into_iter().enumerate() {
            // In a black margin, keep the nearest image edge under the same
            // screen coordinate. Zooming around empty space can hide a photo.
            let half = self.image[i] * self.pose.scale * 0.5;
            let offset = self.pose.offset[i];
            let anchor = (p - self.frame[i] * 0.5 - offset).clamp(-half, half);
            self.target.offset[i] = offset + anchor * (1. - ratio);
        }
        self.target.scale = scale;
        let distance = (scale / self.pose.scale).ln();
        if distance.abs() < 1e-12 {
            self.stop();
            return;
        }
        if self.velocity * distance <= 0. {
            self.velocity = ATTACK * OMEGA * distance;
        }
        self.tick.get_or_insert_with(Instant::now);
    }

    pub fn advance(&mut self, now: Instant) {
        let Some(prev) = self.tick else { return };
        if now <= prev {
            return;
        }
        let dt = now - prev;
        if let Some(from) = self.toggle_from {
            if dt >= TOGGLE_TIME {
                self.pose = self.target;
                self.stop();
                return;
            }
            // Use elapsed time from the click. Ease out in log scale, but
            // interpolate translation in scale space to keep the anchor fixed.
            let t = dt.as_secs_f64() / TOGGLE_TIME.as_secs_f64();
            let ease = t + t * t * (1. - t);
            self.pose.scale = from.scale * (self.target.scale / from.scale).powf(ease);
            let blend = if self.target.scale == from.scale {
                ease
            } else {
                (self.pose.scale - from.scale) / (self.target.scale - from.scale)
            };
            self.pose.offset = std::array::from_fn(|i| {
                from.offset[i] + (self.target.offset[i] - from.offset[i]) * blend
            });
            self.clamp();
            return;
        }
        let distance = (self.target.scale / self.pose.scale).ln();
        let seconds = dt.as_secs_f64();
        // Analytic solution of x'' + 2ωx' + ω²x = 0. Keep the incoming
        // velocity on retarget and bound it so the response never overshoots.
        let speed = self
            .velocity
            .abs()
            .min(OMEGA * distance.abs())
            .copysign(distance);
        let slope = OMEGA * distance - speed;
        let decay = (-OMEGA * seconds).exp();
        let remaining = (distance + slope * seconds) * decay;
        // Settle below a tenth of a screen pixel, including on a 4K display.
        if dt >= Duration::from_millis(160)
            || remaining.abs() * self.frame[0].max(self.frame[1]) < 0.08
        {
            self.pose = self.target;
            self.clamp();
            self.settle_wheel();
            return;
        }
        self.velocity = (speed + OMEGA * slope * seconds) * decay;
        let delta = distance - remaining;
        let t = delta.exp_m1() / distance.exp_m1();
        self.pose.scale *= delta.exp();
        for i in 0..2 {
            self.pose.offset[i] += (self.target.offset[i] - self.pose.offset[i]) * t;
        }
        // Respect the drag limits during zoom-out too. Starting a pan in the
        // middle of a gesture should never snap the photo back into view.
        self.clamp();
        self.tick = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn camera() -> View {
        let mut v = View::default();
        v.resize(1000, 700);
        v.reset(4000, 2000);
        v
    }

    #[test]
    fn a_locked_view_keeps_the_same_relative_subject_at_the_same_magnification() {
        let mut v = View::default();
        v.resize(900, 600);
        v.reset(3600, 2400);
        v.keep_view(5400, 3600);
        assert!(v.fitted());
        assert_eq!(v.scale(), 1. / 6.);
        v.actual(v.center());
        v.pan(-900., 600.);
        let original = v.rect();
        v.keep_view(2700, 1200);
        assert_eq!(v.scale(), 1.);
        assert_eq!(v.pose.offset, [-450., 200.]);
        v.keep_view(5400, 3600);
        assert_eq!(v.rect(), original);
        v.fit();
        v.toggle(v.center());
        assert!(v.animating());
        v.keep_view(5400, 3600);
        assert!(!v.animating());
        assert_eq!(v.scale(), 1.);
    }

    #[test]
    fn animated_round_trip_keeps_zoom_anchor_and_fit_state() {
        let mut v = camera();
        let start = v.rect();
        let point = [150., 275.];
        v.wheel(2., point);
        let target = v.target_rect();
        let tick = v.tick.unwrap();
        v.advance(tick + Duration::from_millis(32));
        assert!(v.animating() && v.scale() > 0.25 && v.scale() < v.target_scale());
        v.advance(tick + Duration::from_millis(250));
        assert_eq!(v.rect(), target);
        assert!(!v.animating());
        v.wheel(-2., point);
        v.advance(v.tick.unwrap() + Duration::from_millis(250));
        assert!(v.fitted());
        assert_eq!(v.rect(), start);
        v.toggle(point);
        let tick = v.tick.unwrap();
        v.advance(tick + TOGGLE_TIME / 2);
        assert!(v.animating() && v.scale() > 0.25 && v.scale() < 1.);
        v.advance(tick + TOGGLE_TIME);
        assert_eq!(v.scale(), 1.);
        assert!(!v.animating() && !v.fitted());
        v.toggle(point);
        v.advance(v.tick.unwrap() + TOGGLE_TIME);
        assert!(v.fitted() && !v.animating());
        assert_eq!(v.rect(), start);
    }

    #[test]
    fn passing_a_thumbnail_does_not_change_the_locked_framing() {
        let mut v = camera();
        v.pan(-175., 93.);
        let start = v.rect();
        v.keep_view(16, 16);
        assert_eq!(v.scale(), 1.);
        v.keep_view(4000, 2000);
        assert_eq!(v.rect(), start);
        assert_eq!(v.scale(), 0.25);
        v.keep_view(16, 16);
        v.turn(true);
        v.keep_view(2000, 4000);
        assert_eq!(v.pose.offset, [-93., -175.]);
        v.pan(1., -1.);
        v.keep_view(4000, 8000);
        assert_eq!(v.pose.offset, [-184., -352.]);
        v.keep_view(16, 16);
        v.forget_reference();
        v.keep_view(2000, 4000);
        assert_eq!(v.scale(), 1.);
    }

    #[test]
    fn four_turns_preserve_manual_focus_and_a_fitted_portrait_refits() {
        let mut v = camera();
        v.turn(true);
        assert!(v.fitted());
        assert_eq!(v.rect(), [325., 0., 675., 700.]);
        v.turn(false);
        v.actual(v.center());
        v.pan(150., -101.);
        let original = v.rect();
        for _ in 0..4 {
            let [x, y] = v.pose.offset;
            v.turn(true);
            assert_eq!(v.pose.offset, [-y, x]);
            assert_eq!(v.scale(), 1.);
            assert!(!v.animating());
            assert_eq!(v.rect()[0].fract(), 0.);
        }
        assert_eq!(v.rect(), original);
    }

    #[test]
    fn matching_raw_framing_retains_the_inspected_subject() {
        let mut v = camera();
        v.actual(v.center());
        v.pan(83., 42.);
        let old = v.rect();
        v.change_source(1600, 800);
        assert_eq!(v.rect(), old);
        assert_eq!(v.scale(), 2.5);
        v.change_source(4000, 2000);
        assert_eq!(v.rect(), old);
        v.change_source(3000, 2000);
        assert!(v.fitted());
    }

    #[test]
    fn equal_opposite_scroll_restores_fit_resizing_but_does_not_recenter_a_pan() {
        for immediate in [true, false] {
            let mut v = camera();
            let anchor = [723., 261.];
            v.wheel(2., anchor);
            if !immediate {
                v.advance(Instant::now() + Duration::from_secs(1));
            }
            v.wheel(-2., anchor);
            v.advance(Instant::now() + Duration::from_secs(2));
            assert!(v.fitted());
            v.resize(800, 600);
            assert_eq!(v.scale(), 0.2);
            v.pan(1., 0.);
            v.wheel(1., anchor);
            v.wheel(-1., anchor);
            assert!(!v.fitted());
            assert_eq!(v.rect()[0], 1.);
        }
    }
    #[test]
    fn double_click_tracks_the_pointer_and_yields_to_the_wheel() {
        let mut v = camera();
        let pointer = [625., 300.];
        let fit = v.rect();
        v.toggle(pointer);
        let start = v.tick.unwrap();
        for ms in [2, 17, 55, 88, 109] {
            v.advance(start + Duration::from_millis(ms));
            let rect = v.rect();
            assert!(v.scale() > 0.25 && v.scale() < 1.);
            for i in 0..2 {
                let point = (pointer[i] - f64::from(fit[i])) / 0.25;
                assert!((f64::from(rect[i]) + point * v.scale() - pointer[i]).abs() < 0.001);
            }
        }
        v.advance(start + TOGGLE_TIME);
        assert!(!v.animating() && v.scale() == 1.);
        v.toggle(pointer);
        v.advance(v.tick.unwrap() + TOGGLE_TIME);
        assert!(v.fitted() && v.rect() == fit);
        v.toggle(pointer);
        v.advance(v.tick.unwrap() + Duration::from_millis(40));
        let shown = v.scale();
        v.wheel(-1., pointer);
        assert_eq!(v.scale(), shown);
        assert!((v.target_scale() - shown * 2f64.powf(-0.25)).abs() < 1e-10);
        v.actual(pointer);
        assert!(!v.animating() && v.scale() == 1.);
    }

    #[test]
    fn pan_can_interrupt_even_a_same_scale_return_to_fit() {
        let mut v = camera();
        v.reset(300, 200);
        v.pan(80., 0.);
        v.toggle(v.center());
        v.advance(v.tick.unwrap() + Duration::from_millis(50));
        let left = v.rect()[0];
        assert!(left > 350. && left < 430.);
        v.stop();
        assert!(!v.fitted() && !v.animating());
        v.pan(4., 0.);
        assert!((v.rect()[0] - left - 4.).abs() < 0.001);
    }

    #[test]
    fn elapsed_time_matches_across_refresh_rates() {
        let mut reference = None;
        for hz in [60, 120, 144, 165, 240, 360] {
            let mut v = camera();
            let pointer = [620., 370.];
            for _ in 0..16 {
                v.wheel(0.25, pointer);
            }
            assert!((v.target_scale() - 0.5).abs() < 1e-12);
            let start = v.tick.unwrap();
            for i in 1..=hz {
                let elapsed = Duration::from_secs_f64(i as f64 / hz as f64);
                if elapsed >= Duration::from_millis(50) {
                    break;
                }
                v.advance(start + elapsed);
            }
            v.advance(start + Duration::from_millis(50));
            let expected = reference.get_or_insert(v.scale());
            assert!((v.scale() - *expected).abs() < 1e-10);
            let r = v.rect();
            assert!(((620. - r[0] as f64) / v.scale() - 2480.).abs() < 0.001);
            assert!(v.scale() < v.target_scale());
            v.advance(start + Duration::from_millis(300));
            assert!(!v.animating());
            assert_eq!(v.rect(), v.target_rect());
        }
    }

    #[test]
    fn opposite_bursts_cancel_even_before_the_first_paint() {
        for (count, step, spacing) in [(8, 1., 12), (8, -1., 12), (32, 0.125, 1), (4, 1., 0)] {
            let mut v = camera();
            let start = v.rect();
            let anchor = [651., 410.];
            let mut now = Instant::now();
            for direction in [step, -step] {
                for _ in 0..count {
                    v.wheel(direction, anchor);
                    if spacing > 0 {
                        now = now.max(v.tick.unwrap()) + Duration::from_millis(spacing);
                        let prev = v.scale();
                        v.advance(now);
                        assert!((v.scale() - prev) * direction > 0.);
                    }
                }
            }
            v.advance(now + Duration::from_millis(300));
            assert_eq!(v.scale(), 0.25);
            for (actual, expected) in v.rect().into_iter().zip(start) {
                assert!((actual - expected).abs() < 0.001);
            }
            assert!(!v.animating());
        }
    }

    #[test]
    fn first_step_and_reversal_are_prompt_and_monotone() {
        let mut v = camera();
        let p = [299., 341.];
        let before = v.scale();
        v.wheel(1., p);
        let start = v.tick.unwrap();
        v.advance(start + Duration::from_millis(4));
        let first = (v.scale() - before) / (v.target_scale() - before);
        assert!((0.01..0.1).contains(&first));
        v.wheel(6., p);
        v.advance(start + Duration::from_millis(16));
        let peak = v.scale();
        v.wheel(-1., p);
        assert!(v.target_scale() < peak);
        let goal = v.target_scale();
        for ms in (20..300).step_by(4) {
            let prev = v.scale();
            v.advance(start + Duration::from_millis(ms));
            assert!(v.scale() <= prev && v.scale() >= goal);
            if ms == 20 {
                assert!(v.scale() < peak);
            }
        }
        assert_eq!(v.scale(), goal);
        assert!(!v.animating());
    }

    #[test]
    fn zoom_keeps_point_during_and_after_motion() {
        let mut v = camera();
        let anchor = [752., 364.];
        v.wheel(8., anchor);
        for i in 1..=24 {
            if i == 3 {
                v.wheel(-1., anchor);
            }
            v.advance(Instant::now() + Duration::from_millis(i * 16));
            let r = v.rect();
            assert!(((752. - r[0] as f64) / v.scale() - 3008.).abs() < 0.001);
            assert!(((364. - r[1] as f64) / v.scale() - 1056.).abs() < 0.001);
        }
        assert!(!v.animating());
    }
    #[test]
    fn actual_pixel_nudges_are_exact_across_zero_for_every_parity() {
        for side in [1000, 1001] {
            for photo in [999, 1000, 1001, 1002] {
                let mut v = View::default();
                v.resize(side, side + 1);
                v.reset(photo, photo);
                v.actual(v.center());
                let start = v.rect();
                for distance in [-1., 1., 1., -1.] {
                    let old = v.rect();
                    v.pan(distance, -distance);
                    assert_eq!(
                        v.rect(),
                        [
                            old[0] + distance as f32,
                            old[1] - distance as f32,
                            old[2] + distance as f32,
                            old[3] - distance as f32
                        ]
                    );
                }
                assert_eq!(v.rect(), start);
            }
        }
    }

    #[test]
    fn resize_fit_and_pixel_alignment() {
        let mut v = camera();
        assert_eq!(v.rect(), [0., 100., 1000., 600.]);
        v.resize(901, 703);
        v.actual(v.center());
        assert_eq!(v.rect()[0].fract(), 0.);
        v.resize(1100, 900);
        assert_eq!(v.scale(), 1.);
        v.fit();
        assert_eq!(v.scale(), 0.275);
    }
    #[test]
    fn cannot_lose_image_when_dragging() {
        let mut v = camera();
        v.pan(1e8, -1e8);
        assert!(v.rect()[0] < 1000. && v.rect()[3] > 0.);
        v.reset(16, 16);
        assert_eq!(v.scale(), 1.);
    }

    #[test]
    fn zoom_in_black_margins_pins_the_nearest_edge() {
        for (y, edge, expected) in [(0., 1, 100.), (699., 3, 600.)] {
            let mut v = camera();
            v.wheel(16., [752., y]);
            let start = v.tick.unwrap();
            for i in 1..=24 {
                v.advance(start + Duration::from_millis(i * 16));
                let r = v.rect();
                assert_eq!(r[edge], expected);
                assert!(((752. - r[0] as f64) / v.scale() - 3008.).abs() < 0.001);
            }
            assert_eq!(v.scale(), 4.);
        }
    }

    #[test]
    fn panning_can_interrupt_zoom_at_the_visible_limit_without_a_jump() {
        let mut v = camera();
        v.pan(-1e6, 1e6);
        v.wheel(16., v.center());
        v.advance(v.tick.unwrap() + Duration::from_millis(32));
        assert_eq!((v.rect()[2], v.rect()[1]), (48., 652.));
        v.pan(3., -7.);
        assert!(!v.animating());
        assert_eq!((v.rect()[2], v.rect()[1]), (51., 645.));

        v.wheel(-40., [0., 699.]);
        let start = v.tick.unwrap();
        for i in 1..=24 {
            v.advance(start + Duration::from_millis(i * 16));
            let [left, top, right, bottom] = v.rect();
            assert!(right + 0.001 >= (right - left).min(48.));
            assert!(700. - top + 0.001 >= (bottom - top).min(48.));
        }
        assert!(!v.animating());
    }
}
