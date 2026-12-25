//! Camera in physical pixels. The two poses share an image-space anchor
//! throughout a wheel gesture, including when the user reverses direction.
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Default, Debug)]
struct Pose {
    scale: f64,
    offset: [f64; 2],
}

#[derive(Default)]
pub struct View {
    frame: [f64; 2],
    image: [f64; 2],
    fit: bool,
    pose: Pose,
    target: Pose,
    tick: Option<Instant>,
}

impl View {
    pub fn reset(&mut self, w: u32, h: u32) {
        self.image = [w as f64, h as f64];
        self.fit();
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

    pub fn fitted(&self) -> bool {
        self.fit
    }

    pub fn fit(&mut self) {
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
        let mut r = [0.; 4];
        for i in 0..2 {
            let size = self.image[i] * self.pose.scale;
            let start = (self.frame[i] - size) * 0.5 + self.pose.offset[i];
            // At 1:1 never interpolate between adjacent sensor pixels.
            r[i] = if self.pose.scale == 1. {
                start.round()
            } else {
                start
            } as f32;
            r[i + 2] = r[i] + size as f32;
        }
        r
    }

    pub fn stop(&mut self) {
        self.tick = None;
        self.target = self.pose;
    }

    pub fn pan(&mut self, dx: f64, dy: f64) {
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
        if self.target.scale == 1. && !self.fit {
            self.fit();
        } else {
            self.actual(pointer);
        }
    }

    pub fn wheel(&mut self, steps: f64, pointer: [f64; 2]) {
        let min = self
            .fit_scale()
            .min(32. / self.image[0].max(self.image[1]))
            .max(0.00001);
        let mut scale = (self.target.scale * 2f64.powf(steps / 4.)).clamp(min, 64.);
        if (scale - 1.).abs() < 1e-7 {
            scale = 1.;
        }
        self.zoom_to(scale, pointer);
    }

    fn zoom_to(&mut self, scale: f64, pointer: [f64; 2]) {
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
        self.tick.get_or_insert_with(Instant::now);
    }

    pub fn advance(&mut self, now: Instant) {
        let Some(prev) = self.tick else { return };
        let dt = now.saturating_duration_since(prev);
        let ratio = self.target.scale / self.pose.scale;
        if dt >= Duration::from_millis(110) || (ratio - 1.).abs() < 0.0004 {
            self.pose = self.target;
            self.clamp();
            self.stop();
            return;
        }
        let factor = 1. - (-dt.as_secs_f64() / 0.026).exp();
        let t = (ratio.powf(factor) - 1.) / (ratio - 1.);
        self.pose.scale *= ratio.powf(factor);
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
