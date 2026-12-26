//! A temporary quarter-turn acts on the viewport. The photo, its downsampled
//! levels and all tile coordinates stay in the decoder's original orientation.
use windows_numerics::Matrix3x2;

#[derive(Clone, Copy, Default, Debug, Eq, PartialEq)]
pub struct Rotation(u8);

impl Rotation {
    pub fn turned(self, clockwise: bool) -> Self {
        Self((self.0 + if clockwise { 1 } else { 3 }) % 4)
    }

    pub fn size(self, (w, h): (u32, u32)) -> (u32, u32) {
        if matches!(self.0, 1 | 3) {
            (h, w)
        } else {
            (w, h)
        }
    }

    pub fn viewport(self, [w, h]: [u32; 2]) -> [u32; 2] {
        self.size((w, h)).into()
    }

    /// Map a rectangle in the decoder's viewport into the physical window.
    pub fn project(self, rect: [f32; 4], screen: [u32; 2]) -> [f32; 4] {
        let [l, t, r, b] = rect;
        let [w, h] = screen.map(|v| v as f32);
        match self.0 {
            1 => [w - b, l, w - t, r],
            2 => [w - r, h - b, w - l, h - t],
            3 => [t, h - r, b, h - l],
            _ => rect,
        }
    }

    /// Both directions accept the same, unswapped physical window size.
    pub fn unproject(self, rect: [f32; 4], screen: [u32; 2]) -> [f32; 4] {
        Self((4 - self.0) % 4).project(rect, self.viewport(screen))
    }

    // Exact, axis-aligned coefficients keep 1:1 pixel centers and adjacent
    // tile clips aligned even far from the rotation origin.
    pub(super) fn matrix(self, screen: [u32; 2]) -> Matrix3x2 {
        let [w, h] = screen.map(|v| v as f32);
        let (x, y, dx, dy) = match self.0 {
            1 => (0., 1., w, 0.),
            2 => (-1., 0., w, h),
            3 => (0., -1., 0., h),
            _ => return Matrix3x2::identity(),
        };
        Matrix3x2 {
            M11: x,
            M12: y,
            M21: -y,
            M22: x,
            M31: dx,
            M32: dy,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_the_same_fractional_crop_over_four_turns() {
        let screen = [701, 481];
        let rect = [-145.25, 41.5, 1900.75, 603.];
        let mut rotation = Rotation::default();
        for viewport in [screen, [481, 701], screen, [481, 701]] {
            assert_eq!(rotation.viewport(screen), viewport);
            assert_eq!(
                rotation.unproject(rotation.project(rect, screen), screen),
                rect
            );
            assert_eq!(
                rotation.project(rotation.unproject(rect, screen), screen),
                rect
            );
            assert_eq!(rotation.turned(true).turned(false), rotation);
            rotation = rotation.turned(true);
        }
        assert_eq!(rotation, Rotation::default());
    }
}
