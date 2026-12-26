//! One early, complete viewport in the final image's coordinate system.
//! Only fully populated crops with the expected dimensions reach the viewer.
use crate::decode::{Photo, Source};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    canvas: [u32; 2],
    start: [u32; 2],
    end: [u32; 2],
}

pub struct Detail {
    area: Area,
    pub photo: Photo,
}

pub struct Delivery<'a> {
    pub area: Area,
    /// A complete crop may finish this request without a full-size raster.
    pub only: bool,
    pub send: &'a mut dyn FnMut(Detail),
}

impl Delivery<'_> {
    // A failed JPEG candidate may need to yield to a second one.
    pub fn reborrow(&mut self) -> Delivery<'_> {
        Delivery {
            area: self.area,
            only: self.only,
            send: self.send,
        }
    }
}

impl Area {
    pub fn visible((w, h): (u32, u32), rect: [f32; 4], window: [u32; 2]) -> Option<Self> {
        let canvas = [w, h];
        let mut start = [0; 2];
        let mut end = canvas;
        for i in 0..2 {
            let scale = (rect[i + 2] - rect[i]) / canvas[i] as f32;
            if !scale.is_finite()
                || scale <= 0.
                || window[i] == 0
                || rect[i] >= window[i] as f32
                || rect[i + 2] <= 0.
            {
                return None;
            }
            // A small overscan accommodates the last part of the zoom and
            // fine adjustments. Never expose a filter tap outside the crop.
            start[i] = ((-rect[i] / scale).floor() as u32).saturating_sub(32);
            end[i] = (((window[i] as f32 - rect[i]) / scale).ceil() as u32)
                .saturating_add(32)
                .min(canvas[i]);
            // A reduced crop and the later full layer must average the
            // same texels. Align their origins for every 2x2 pass up to
            // the renderer's 16x level. Leave the common 1:1 crop small.
            if scale < 0.5 {
                start[i] &= !15;
            }
            if end[i] <= start[i] {
                return None;
            }
        }
        let n = u64::from(end[0] - start[0]) * u64::from(end[1] - start[1]);
        (n <= 10_000_000 && n * 3 < u64::from(w) * u64::from(h)).then_some(Self {
            canvas,
            start,
            end,
        })
    }

    pub fn region(self, canvas: (u32, u32)) -> Option<(u32, u32, u32, u32)> {
        if self.canvas != [canvas.0, canvas.1] {
            return None;
        }
        let [x, y] = self.start;
        Some((x, y, self.end[0] - x, self.end[1] - y))
    }

    pub fn with_photo(self, photo: Photo) -> Option<Detail> {
        let width = self.end[0] - self.start[0];
        let height = self.end[1] - self.start[1];
        if (photo.width, photo.height) != (width, height)
            || photo.original != (width, height)
            || photo.pixels.len() != width as usize * height as usize * 4
        {
            return None;
        }
        Some(Detail { area: self, photo })
    }

    // EXIF rotations may make the last needed source line a column, or
    // reverse the direction of traversal. Skip work too close to EOF.
    pub fn ready_row(self, w: u32, h: u32, tag: u32) -> Option<u32> {
        let axis = usize::from(tag < 5);
        if !(1..=8).contains(&tag) || self.canvas[axis] != h || self.canvas[1 - axis] != w {
            return None;
        }
        let row = if matches!(tag, 3 | 4 | 6 | 7) {
            h - self.start[axis]
        } else {
            self.end[axis]
        };
        (u64::from(row) * 10 <= u64::from(h) * 9).then_some(row)
    }

    pub fn extract(self, pixels: &[u8], tag: u32) -> Option<Detail> {
        let [w, h] = self.canvas;
        let [x, y] = self.start;
        let width = self.end[0] - x;
        let height = self.end[1] - y;
        let mut crop = Vec::new();
        crop.try_reserve_exact((width * height * 4) as usize).ok()?;
        // Rotated strips already have their final orientation. Tags 2..4
        // normally flip only after the last strip has arrived.
        let left = if matches!(tag, 2 | 3) {
            w - self.end[0]
        } else {
            x
        };
        for j in y..self.end[1] {
            let sy = if matches!(tag, 3 | 4) { h - 1 - j } else { j };
            let offset = (sy as usize * w as usize + left as usize).checked_mul(4)?;
            let row = pixels.get(offset..)?.get(..width as usize * 4)?;
            if matches!(tag, 2 | 3) {
                for p in row.as_chunks::<4>().0.iter().rev() {
                    crop.extend_from_slice(p);
                }
            } else {
                crop.extend_from_slice(row);
            }
        }
        self.with_photo(Photo {
            width,
            height,
            source: Source::Raster,
            pixels: crop,
            original: (width, height),
        })
    }

    fn project(self, rect: [f32; 4], window: [u32; 2]) -> Option<[f32; 4]> {
        let mut out = rect;
        for i in 0..2 {
            let scale = (rect[i + 2] - rect[i]) / self.canvas[i] as f32;
            if !scale.is_finite() || scale <= 0. || window[i] == 0 {
                return None;
            }
            // During enlarged cubic sampling, two source texels can span
            // more than the ordinary three output pixels of guard space.
            let guard = (2. * scale).max(3.);
            if self.start[i] != 0 {
                out[i] = rect[i] + self.start[i] as f32 * scale;
                if out[i] > -guard {
                    return None;
                }
            }
            if self.end[i] != self.canvas[i] {
                out[i + 2] = rect[i] + self.end[i] as f32 * scale;
                if out[i + 2] < window[i] as f32 + guard {
                    return None;
                }
            }
        }
        Some(out)
    }
}

impl Detail {
    pub fn project(&self, rect: [f32; 4], window: [u32; 2]) -> Option<[f32; 4]> {
        self.area.project(rect, window)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_full_density_crops_with_matching_storage() {
        let area = Area::visible((400, 300), [-73., -45., 327., 255.], [45, 25]).unwrap();
        assert_eq!(area.region((400, 300)), Some((41, 13, 109, 89)));
        assert_eq!(area.region((300, 400)), None);
        let photo = || Photo {
            width: 109,
            height: 89,
            source: Source::Sensor,
            original: (109, 89),
            pixels: vec![40; 109 * 89 * 4],
        };
        assert_eq!(
            area.with_photo(photo()).unwrap().photo.source,
            Source::Sensor
        );
        assert!(
            area.with_photo(Photo {
                width: 108,
                ..photo()
            })
            .is_none()
        );
        assert!(
            area.with_photo(Photo {
                original: (400, 300),
                ..photo()
            })
            .is_none()
        );
        let mut short = photo();
        short.pixels.pop();
        assert!(area.with_photo(short).is_none());
    }

    #[test]
    fn reduced_crops_share_the_full_image_grid_and_protect_filter_taps() {
        let size = [801, 401];
        let canvas = (8193, 6145);
        let rect = [-400.5, -200.25, 2876.7, 2257.75];
        let crop = Area::visible(canvas, rect, size).unwrap();
        assert_eq!(crop.start, [960, 464]);
        assert!(crop.project(rect, size).is_some());
        assert!(crop.ready_row(8193, 6145, 0).is_none());
        // One texel between the viewport and a cropped edge at 400%.
        let enlarged = [-3844., -1956., 28928., 22624.];
        assert!(crop.project(enlarged, size).is_none());
        assert!(Area::visible(canvas, rect, [0, 401]).is_none());
        assert!(Area::visible(canvas, [f32::NAN, 0., 4000., 3000.], size).is_none());
        assert!(Area::visible(canvas, [801., 0., 4801., 3000.], size).is_none());
    }

    #[test]
    fn only_complete_viewports_are_eligible() {
        let size = [1200, 800];
        let rect = [-2400., -1600., 3600., 2400.];
        let crop = Area::visible((6000, 4000), rect, size).unwrap();
        assert_eq!(crop.project(rect, size), Some([-32., -32., 1232., 832.]));
        assert_eq!(crop.ready_row(6000, 4000, 1), Some(2432));
        assert_eq!(crop.ready_row(4000, 6000, 6), Some(3632));
        assert_eq!(crop.ready_row(6000, 4001, 1), None);
        assert!(crop.project([-2300., -1600., 3700., 2400.], size).is_none());
        assert!(Area::visible((6000, 4000), [0., 0., 1200., 800.], size).is_none());
        let edge = Area::visible((6000, 4000), [0., 0., 6000., 4000.], size).unwrap();
        assert_eq!(edge.ready_row(6000, 4000, 3), None);
        assert_eq!(
            edge.project([0., 0., 6000., 4000.], size),
            Some([0., 0., 1232., 832.])
        );
    }
}
