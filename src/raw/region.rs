//! Develop the visible part first. Only use pipelines whose output at a
//! pixel depends on a known, bounded neighbourhood of that sensor site.
use crate::decode::{Photo, Source};
use flashraw::{
    Backend, CancelToken, ColorSpace, Compression, CorruptionPolicy, DecodeOptions, Demosaic,
    FlashRaw, FrameInfo, FrameSource, Highlights, NoiseReduction, OutputFormat, RawFormat,
    RawPixelData, Rect, SensorLayout, WhiteBalanceMode,
};

pub(super) fn develop(
    raw: &FlashRaw<'_>,
    full: &DecodeOptions,
    (x, y, width, height): (u32, u32, u32, u32),
) -> Option<Photo> {
    let info = raw.frame_info();
    if cancelled(full)
        || !super::supported(raw)
        || !local(raw.format(), raw.metadata().model.trim(), info, full)
    {
        return None;
    }
    let plan = plan(
        info,
        full,
        raw.estimated_memory(full),
        Rect::new(x, y, width, height),
    )?;
    // Keep the full decode's limits, thread cap, cancellation and colour settings.
    let frame = raw.decode_region(plan.read, full.clone()).ok()?;
    if frame.source != FrameSource::Sensor
        || frame.color_space != ColorSpace::Srgb
        || frame.is_incomplete()
        || !frame.warnings().is_empty()
        || (frame.width, frame.height) != plan.size
    {
        return None;
    }
    let RawPixelData::U8(pixels) = frame.data else {
        return None;
    };
    plan.finish(pixels, full)
}

fn cancelled(full: &DecodeOptions) -> bool {
    full.cancel.as_ref().is_some_and(CancelToken::is_cancelled)
}

fn local(format: RawFormat, model: &str, info: &FrameInfo, full: &DecodeOptions) -> bool {
    // The camera allowlist lives in supported(). Keep its full-frame-only
    // modes (ARW1, linear, DNG) out even if a new model gets added there.
    matches!(
        (format, model, info.compression),
        (RawFormat::Raf, "GFX100S", Compression::FujiCompressed)
            | (
                RawFormat::Arw,
                _,
                Compression::SonyArw2 | Compression::SonyLossless
            )
    ) && info.layout == SensorLayout::Bayer
        && info.cpp == 1
        && info.cfa.is_some_and(|p| p.is_bayer())
        && !info.black_from_masked
        && info.opcodes.is_none()
        && full.crop
        && full.region.is_none()
        && full.output == OutputFormat::Rgba8
        && full.color_space == ColorSpace::Srgb
        && matches!(full.backend, Backend::Cpu | Backend::CpuSimd)
        && full.corruption_policy == CorruptionPolicy::Strict
        && !full.preview_fallback
        && full.lens_correction.is_none()
        && !full.chromatic_aberration
        && !full.apply_gain_table_map
        && full.output_profile.is_none()
        && full.camera_profile.is_none()
        && full.white_balance == WhiteBalanceMode::AsShot
        && full.white_balance_multipliers.is_none()
        && matches!(full.highlights, Highlights::Auto | Highlights::Clip)
        && matches!(full.demosaic, Demosaic::Auto | Demosaic::Ahd)
        && matches!(
            full.noise_reduction,
            NoiseReduction::Auto | NoiseReduction::Off
        )
        && full.luma_noise_reduction == 0.0
        && full.chroma_noise_reduction == 0.0
}

struct Plan {
    read: Rect,       // Full sensor coordinates, including the halo.
    size: (u32, u32), // FlashRaw clips to the camera crop, then orients.
    take: Rect,       // Requested area inside that oriented result.
}

// Transform half-open rectangles. Only the two quarter turns have an
// inverse different from themselves.
fn transform(r: Rect, (w, h): (u32, u32), tag: u32) -> Rect {
    let x = if matches!(tag, 2 | 3 | 7 | 8) {
        w - r.right()
    } else {
        r.x
    };
    let y = if matches!(tag, 3 | 4 | 6 | 7) {
        h - r.bottom()
    } else {
        r.y
    };
    if tag >= 5 {
        Rect::new(y, x, r.height, r.width)
    } else {
        Rect::new(x, y, r.width, r.height)
    }
}

fn plan(info: &FrameInfo, full: &DecodeOptions, estimate: u64, area: Rect) -> Option<Plan> {
    let sensor = Rect::full(info.width, info.height);
    let crop = info.crop;
    let canvas = super::oriented(crop.width, crop.height, info.orientation);
    let limits = full.limits;
    limits.check_dims(info.width, info.height, 1).ok()?;
    limits.check_output(crop.width, crop.height).ok()?;
    if info.width.max(info.height) > 16_384
        || !sensor.contains_rect(&crop)
        || !Rect::full(canvas.0, canvas.1).contains_rect(&area)
        || area.is_empty()
        || area.area() > 10_000_000
        || area.area() * 3 >= crop.area()
    {
        return None;
    }

    let tag = info.orientation.exif();
    let inverse = match tag {
        6 => 8,
        8 => 6,
        t => t,
    };
    let mut native = transform(area, canvas, inverse);
    native.x += crop.x;
    native.y += crop.y;

    // FlashRaw 0.7.1 Bayer AHD has six samples of support on each side.
    // Keep eight, align outwards to Bayer pairs and stop only at the physical
    // sensor border. The camera crop can discard usable neighbours.
    const HALO: u32 = 8;
    let read = Rect::from_ltrb(
        native.x.saturating_sub(HALO) & !1,
        native.y.saturating_sub(HALO) & !1,
        (native.right() + HALO)
            .next_multiple_of(2)
            .min(sensor.width),
        (native.bottom() + HALO)
            .next_multiple_of(2)
            .min(sensor.height),
    )?;
    // The full decode can start while the viewer still owns this allocation.
    // Truncating the Vec below leaves capacity for the halo in place.
    if read.area() > 11_000_000
        || estimate.checked_add(read.area() * 4)? > limits.max_memory.unwrap_or(u64::MAX)
    {
        return None;
    }
    limits.check_output(read.width, read.height).ok()?;
    let visible = read.intersect(&crop)?;
    native.x -= visible.x;
    native.y -= visible.y;
    let take = transform(native, (visible.width, visible.height), tag);
    let size = super::oriented(visible.width, visible.height, info.orientation);
    Some(Plan { read, size, take })
}

impl Plan {
    fn finish(self, mut pixels: Vec<u8>, full: &DecodeOptions) -> Option<Photo> {
        let (w, h) = self.size;
        if pixels.len() != (w * h * 4) as usize {
            return None;
        }
        let Rect {
            x,
            y,
            width,
            height,
        } = self.take;
        // Compact towards the beginning. No destination can reach the
        // following source row. Convert opaque RGBA to BGRA in the same pass.
        let pitch = (width * 4) as usize;
        for row in 0..height {
            if cancelled(full) {
                return None;
            }
            let from = (((row + y) * w + x) * 4) as usize;
            let to = row as usize * pitch;
            pixels.copy_within(from..from + pitch, to);
            for px in pixels[to..to + pitch].as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
        }
        if cancelled(full) {
            return None;
        }
        pixels.truncate(height as usize * pitch);
        Some(Photo {
            source: Source::Sensor,
            width,
            height,
            pixels,
            original: (width, height),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flashraw::{CfaPattern, Orientation};

    fn options() -> DecodeOptions {
        let mut full = DecodeOptions::new(OutputFormat::Rgba8).with_cancel(CancelToken::new());
        full.backend = Backend::CpuSimd;
        full.corruption_policy = CorruptionPolicy::Strict;
        full
    }

    // Independent, per-pixel mapping. Encode absolute sensor coordinates
    // in R and G, so a one-sample offset or incorrect channel order is visible.
    fn pixel(r: Rect, tag: u32, x: u32, y: u32) -> [u8; 4] {
        let (w, h) = (r.width, r.height);
        let (u, v) = match tag {
            1 => (x, y),
            2 => (w - 1 - x, y),
            3 => (w - 1 - x, h - 1 - y),
            4 => (x, h - 1 - y),
            5 => (y, x),
            6 => (y, h - 1 - x),
            7 => (w - 1 - y, h - 1 - x),
            8 => (w - 1 - y, x),
            _ => unreachable!(),
        };
        [(u + r.x) as u8, (v + r.y) as u8, 213, 255]
    }

    #[test]
    fn oriented_windows_match_the_whole_crop_and_keep_ahd_neighbours() {
        let full = options();
        let mut info = FrameInfo::new(97, 76, 14);
        for tag in 1..=8 {
            info.orientation = Orientation::from_exif(tag);
            for crop in [
                Rect::full(97, 76),
                Rect::new(3, 2, 93, 74),
                Rect::new(12, 13, 60, 41),
                Rect::new(9, 9, 79, 58),
            ] {
                info.crop = crop;
                let dims = |r: Rect| {
                    if tag < 5 {
                        (r.width, r.height)
                    } else {
                        (r.height, r.width)
                    }
                };
                let (w, h) = dims(crop);
                for area in [
                    Rect::full(1, 1),
                    Rect::new(w - 11, 0, 11, 14),
                    Rect::new(0, h - 7, 15, 7),
                    Rect::new(w - 8, h - 5, 8, 5),
                    Rect::new(17, 16, 13, 9),
                    Rect::new(16, 17, 12, 10),
                    Rect::new(0, 8, w, 1),
                    Rect::new(7, 0, 1, h),
                ] {
                    let p = plan(&info, &full, 0, area).unwrap();
                    let read = p.read;
                    assert_eq!((read.x & 1, read.y & 1), (0, 0));
                    assert!(read.right() == info.width || read.right() & 1 == 0);
                    assert!(read.bottom() == info.height || read.bottom() & 1 == 0);
                    assert!(Rect::full(info.width, info.height).contains_rect(&read));
                    let visible = read.intersect(&crop).unwrap();
                    let (fw, fh) = dims(visible);
                    assert_eq!(p.size, (fw, fh));
                    let mut pixels = Vec::new();
                    for y in 0..fh {
                        for x in 0..fw {
                            pixels.extend(pixel(visible, tag, x, y));
                        }
                    }
                    let photo = p.finish(pixels, &full).unwrap();
                    assert_eq!(photo.source, Source::Sensor);
                    assert_eq!(photo.original, (area.width, area.height));
                    assert_eq!(photo.pixels.len(), area.area() as usize * 4);
                    for y in 0..area.height {
                        for x in 0..area.width {
                            let [r, g, b, a] = pixel(crop, tag, area.x + x, area.y + y);
                            let i = ((y * area.width + x) * 4) as usize;
                            assert_eq!(photo.pixels[i..i + 4], [b, g, r, a]);
                            let (sx, sy) = (u32::from(r), u32::from(g));
                            assert!(read.x <= sx.saturating_sub(6));
                            assert!(read.y <= sy.saturating_sub(6));
                            assert!(read.right() >= (sx + 7).min(info.width));
                            assert!(read.bottom() >= (sy + 7).min(info.height));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn reject_nonlocal_or_unverified_modes() {
        let mut info = FrameInfo::new(6000, 4000, 14);
        info.cfa = Some(CfaPattern::RGGB);
        info.compression = Compression::FujiCompressed;
        let mut full = options();
        let fuji = |i: &FrameInfo, f: &DecodeOptions| local(RawFormat::Raf, "GFX100S", i, f);
        assert!(fuji(&info, &full));
        assert!(!local(RawFormat::Raf, "GFX100S II", &info, &full));
        info.opcodes = Some(Default::default());
        assert!(!fuji(&info, &full));
        info.opcodes = None;
        full.lens_correction = Some(Default::default());
        assert!(!fuji(&info, &full));
        full.lens_correction = None;
        full.white_balance = WhiteBalanceMode::Auto;
        assert!(!fuji(&info, &full));
        full = options();
        full.demosaic = Demosaic::HalfSize;
        assert!(!fuji(&info, &full));
        full = options();
        full.noise_reduction = NoiseReduction::High;
        assert!(!fuji(&info, &full));
        full = options();
        let sony = |i: &FrameInfo| local(RawFormat::Arw, "ILCE-7RM5", i, &full);
        info.compression = Compression::SonyArw1;
        assert!(!sony(&info));
        info.compression = Compression::SonyArw2;
        assert!(sony(&info));
        info.compression = Compression::SonyLossless;
        assert!(sony(&info));
        info.layout = SensorLayout::Linear;
        info.cpp = 3;
        assert!(!sony(&info));
    }

    #[test]
    fn reject_invalid_or_excessive_windows_before_decoding() {
        let mut full = options();
        let mut info = FrameInfo::new(12_000, 9_000, 14);
        let area = Rect::new(13, 17, 4000, 2500);
        let estimate = 1_700_000_000;
        let kept = plan(&info, &full, estimate, area).unwrap().read.area() * 4;
        full.limits.max_memory = Some(estimate + kept);
        assert!(plan(&info, &full, estimate, area).is_some());
        assert!(plan(&info, &full, estimate + 1, area).is_none());
        assert!(plan(&info, &full, u64::MAX, area).is_none());
        for bad in [
            Rect::full(0, 1),
            Rect::full(4000, 2501),
            Rect::new(11_999, 10, 2, 1),
            Rect::new(u32::MAX, 1, 2, 3),
            Rect::new(1, 2, 3, u32::MAX),
        ] {
            assert!(plan(&info, &full, 0, bad).is_none());
        }
        info.crop = Rect::full(6000, 4000);
        assert!(plan(&info, &full, 0, Rect::full(4000, 2000)).is_none());
        info.crop.x = u32::MAX;
        assert!(plan(&info, &full, 0, Rect::full(1, 1)).is_none());
    }

    #[test]
    fn cancelled_or_incomplete_pixels_are_never_published() {
        let full = options();
        let info = FrameInfo::new(128, 96, 12);
        let window = || plan(&info, &full, 0, Rect::new(17, 18, 7, 4)).unwrap();
        let (w, h) = window().size;
        let len = (w * h * 4) as usize;
        assert!(window().finish(vec![0; len - 1], &full).is_none());
        let mid_row_copy = full.clone().with_cancel(CancelToken::with_poll(|| {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static POLLS: AtomicUsize = AtomicUsize::new(0);
            POLLS.fetch_add(1, Ordering::Relaxed) >= 2
        }));
        assert!(window().finish(vec![0; len], &mid_row_copy).is_none());
        let cloned = full.clone();
        full.cancel.as_ref().unwrap().cancel();
        assert!(cancelled(&cloned));
        assert!(window().finish(vec![0; len], &cloned).is_none());
    }
}
