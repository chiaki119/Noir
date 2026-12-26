//! This product includes DNG technology under license by Adobe.
//!
//! Two explicit, independent views of the same file. Only sensor data enters
//! the developer. Only an embedded JPEG reaches Windows' JPEG decoder.
mod embedded;
mod region;
#[cfg(test)]
mod tests;

use crate::{
    decode::{self, Photo, Source, camera_jpeg},
    detail::Delivery,
    lang::tr,
};
use flashraw::{
    Backend, CancelToken, ColorSource, Compression, CorruptionPolicy, DecodeOptions, Demosaic,
    FlashRaw, FrameSource, Limits, OutputFormat, PreviewEncoding, PreviewInfo, RawFormat,
    RawPixelData, SensorLayout,
    lens::{CorrectionStatus, LensCorrectionOptions, LensPolicy, LensSource},
};
use std::{fs::File, io::Read, path::Path, thread};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Mode {
    #[default]
    Develop,
    Camera,
}

const MIB: u64 = 1 << 20;
const MAX_INPUT: u64 = 512 * MIB;
const READ_AHEAD: u64 = 96 * MIB;
const MAX_PIXELS: u64 = 70_000_000;

pub fn is_raw(path: &Path) -> bool {
    path.extension().is_some_and(|e| {
        ["arw", "dng", "raf"]
            .iter()
            .any(|s| e.eq_ignore_ascii_case(s))
    })
}

pub fn may_prefetch(path: &Path, mode: Mode, bytes: u64) -> bool {
    // Camera mode can seek directly to its JPEG, even on a huge sensor.
    mode != Mode::Develop || bytes <= READ_AHEAD || !is_raw(path)
}

fn unsupported() -> String {
    tr(
        "RAW mode unsupported. Press C for camera preview",
        "暂不支持此 RAW 模式，按 C 查看相机预览",
    )
    .into()
}

fn damaged() -> String {
    tr(
        "Damaged or unsupported RAW file",
        "RAW 文件受损或格式不受支持",
    )
    .into()
}

fn memory() -> String {
    tr(
        "RAW exceeds memory limit. Try C for preview",
        "RAW 超出内存限制，按 C 尝试预览",
    )
    .into()
}

fn no_preview() -> String {
    tr(
        "No usable JPEG preview. Press D for RAW",
        "无可用的 JPEG 预览，按 D 显影",
    )
    .into()
}

fn available_memory() -> u64 {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: the complete structure and its length are supplied to the OS.
    if unsafe { GlobalMemoryStatusEx(&mut status) }.is_ok() {
        status.ullAvailPhys
    } else {
        2 * 1024 * MIB
    }
}

fn limits(available: u64, background: bool) -> Limits {
    // Estimated peak *in addition to* the input bytes. The library estimates
    // against the stored sensor, including margins and all linear channels.
    let headroom = available.saturating_sub(512 * MIB);
    let cap = if background {
        available / 4
    } else {
        available / 2
    };
    Limits::default()
        .with_max_dimension(16_384)
        .with_max_samples(3 * MAX_PIXELS)
        .with_max_output_pixels(decode::MAX_PIXELS)
        .with_max_memory(cap.min(headroom).min(2 * 1024 * MIB))
}

fn read(
    path: &Path,
    background: bool,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<Vec<u8>, String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    let size = meta.len();
    let cap = if background { READ_AHEAD } else { MAX_INPUT };
    if !meta.is_file() || size < 8 {
        return Err(damaged());
    }
    if size > cap {
        return Err(tr(
            "RAW file exceeds the input limit",
            "RAW 文件超出读取大小限制",
        )
        .into());
    }
    let low_memory = || {
        tr(
            "Not enough memory to read this file",
            "内存不足，无法读取此文件",
        )
        .to_owned()
    };
    if size > available_memory() / 4 {
        return Err(low_memory());
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(size as usize)
        .map_err(|_| low_memory())?;
    // Read only the size we sampled. Never chase an appending writer and
    // never create a file-backed mapping that can be truncated under us.
    while bytes.len() < size as usize {
        if cancelled() {
            return Err(String::new());
        }
        let n = (size - bytes.len() as u64).min(4 * MIB);
        if (&mut file)
            .take(n)
            .read_to_end(&mut bytes)
            .map_err(|_| damaged())? as u64
            != n
        {
            return Err(damaged());
        }
    }
    Ok(bytes)
}

pub fn load(
    path: &Path,
    budget: usize,
    viewport: (u32, u32),
    mode: Mode,
    token: &CancelToken,
    mut delivery: Option<Delivery<'_>>,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<Photo, String> {
    let background = budget != usize::MAX;
    let raf = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("raf"));
    if raf && mode == Mode::Camera {
        // RAF points directly at the camera's JPEG. A sensor read can be
        // hundreds of megabytes and must never be necessary to review it.
        let jpeg =
            crate::raf::preview(path, available_memory(), cancelled).ok_or_else(no_preview)?;
        return camera_jpeg(&jpeg, None, budget, viewport, delivery, cancelled)
            .map_err(|_| no_preview());
    }
    if mode == Mode::Camera {
        if let Some(photo) = embedded::camera(
            path,
            budget,
            viewport,
            delivery.as_mut().map(Delivery::reborrow),
            cancelled,
        ) {
            return Ok(photo);
        }
        if cancelled() {
            return Err(String::new());
        }
    }
    let bytes = read(path, background, cancelled)?;
    if cancelled() {
        return Err(String::new());
    }
    let valid_header = if raf {
        bytes.starts_with(crate::raf::MAGIC)
    } else {
        matches!(bytes.get(..4), Some(b"II*\0" | b"MM\0*"))
    };
    if !valid_header {
        return Err(damaged());
    }
    let limits = limits(available_memory(), background);
    let raw = FlashRaw::open_with(&bytes, limits).map_err(|_| damaged())?;
    let arw = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("arw"));
    let format = if arw {
        RawFormat::Arw
    } else if raf {
        RawFormat::Raf
    } else {
        RawFormat::Dng
    };
    if raw.format() != format {
        return Err(damaged());
    }
    if cancelled() {
        return Err(String::new());
    }
    match mode {
        Mode::Camera => camera(&raw, budget, viewport, delivery, cancelled),
        Mode::Develop => develop(&raw, budget, viewport, limits, token, delivery),
    }
}

fn oriented(w: u32, h: u32, orientation: flashraw::Orientation) -> (u32, u32) {
    if orientation.swaps_dimensions() {
        (h, w)
    } else {
        (w, h)
    }
}

fn fit((w, h): (u32, u32), (vw, vh): (u32, u32)) -> f64 {
    (vw as f64 / w as f64).min(vh as f64 / h as f64)
}

fn choose(previews: &[PreviewInfo], viewport: (u32, u32)) -> Option<(&PreviewInfo, &PreviewInfo)> {
    let valid = |p: &&PreviewInfo| {
        p.encoding == PreviewEncoding::Jpeg
            && p.length > 0
            && p.length <= 96 * MIB
            && p.width.max(p.height) <= 16_384
            && p.width.max(p.height) >= 480
            && (1..=MAX_PIXELS).contains(&(u64::from(p.width) * u64::from(p.height)))
    };
    let size = |p: &PreviewInfo| oriented(p.width, p.height, p.orientation);
    let area = |p: &&PreviewInfo| u64::from(p.width) * u64::from(p.height);
    let mut previews = previews.iter().filter(valid);
    let largest = previews.clone().max_by_key(area)?;
    let (ow, oh) = size(largest);
    let ratio = fit((ow, oh), viewport);
    // Use a second embedded JPEG at fit when it has the same framing.
    // A small amount of overscaling is preferable to a 60 MP upload.
    let preview = previews
        .by_ref()
        .filter(|p| {
            let (w, h) = size(p);
            let aspect = w as f64 * oh as f64 / (h as f64 * ow as f64);
            ratio > 0.0 && (aspect - 1.0).abs() < 0.004 && fit((ow, oh), (w, h)) * 1.20 >= ratio
        })
        .min_by_key(area)
        .unwrap_or(largest);
    Some((preview, largest))
}

fn camera(
    raw: &FlashRaw<'_>,
    budget: usize,
    viewport: (u32, u32),
    mut delivery: Option<Delivery<'_>>,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<Photo, String> {
    let (preview, largest) = choose(raw.previews(), viewport).ok_or_else(no_preview)?;
    let original = oriented(largest.width, largest.height, largest.orientation);
    // A damaged intermediate JPEG needn't rule out a valid larger one.
    // Never substitute a thumbnail or a sensor render for a requested JPEG.
    for candidate in std::iter::once(preview).chain((preview != largest).then_some(largest)) {
        if cancelled() {
            return Err(String::new());
        }
        if let Ok(bytes) = raw.preview_bytes(candidate)
            && bytes.starts_with(&[0xff, 0xd8, 0xff])
            && let Ok(mut photo) = camera_jpeg(
                bytes,
                Some((
                    (candidate.width, candidate.height),
                    candidate.orientation.exif(),
                )),
                budget,
                viewport,
                delivery.as_mut().map(Delivery::reborrow),
                cancelled,
            )
        {
            photo.original = original;
            return Ok(photo);
        }
    }
    Err(no_preview())
}

// Keep support narrower than the parser. No guesses at missing matrices,
// phone-specific calibration, or white balance for linear DNGs.
fn supported(raw: &FlashRaw<'_>) -> bool {
    use Compression::*;
    let meta = raw.metadata();
    let info = raw.frame_info();
    let bayer = info.cpp == 1 && info.layout == SensorLayout::Bayer && info.cfa.is_some();
    if info.color_matrices.color.is_empty() || info.white_balance.is_none() {
        return false;
    }
    match raw.format() {
        RawFormat::Arw
            if meta.make.trim().eq_ignore_ascii_case("Sony")
                && info.color_matrices.source == ColorSource::CameraDb =>
        {
            match (meta.model.trim(), info.compression) {
                ("DSLR-A100", SonyArw1)
                | ("ILCE-5000" | "ILCE-7M2", SonyArw2)
                | ("ILCE-7M3" | "ILCE-7M4" | "ILCE-7CR", SonyArw2 | Uncompressed)
                | ("ILCE-7RM5", SonyArw2 | SonyLossless) => bayer,
                ("ILCE-7M4" | "ILCE-7CR", SonyLossless) => {
                    bayer
                        || (info.cpp == 3
                            && info.layout == SensorLayout::Linear
                            && info.white_balance_applied)
                }
                _ => false,
            }
        }
        RawFormat::Raf => {
            bayer
                && meta.make.trim().eq_ignore_ascii_case("FUJIFILM")
                && meta.model.trim() == "GFX100S"
                && info.color_matrices.source == ColorSource::CameraDb
                && info.compression == FujiCompressed
        }
        RawFormat::Dng => {
            let model = meta.model.trim();
            bayer
                && meta.make.trim().to_ascii_uppercase().starts_with("RICOH")
                && matches!(
                    model.strip_prefix("RICOH ").unwrap_or(model),
                    "GR" | "GR II" | "GR III" | "GR IIIx" | "GR IV"
                )
                && info.compression == LosslessJpeg
                && info.color_matrices.source == ColorSource::File
        }
        _ => false,
    }
}

fn develop(
    raw: &FlashRaw<'_>,
    budget: usize,
    viewport: (u32, u32),
    limits: Limits,
    token: &CancelToken,
    delivery: Option<Delivery<'_>>,
) -> Result<Photo, String> {
    if !supported(raw) {
        return Err(unsupported());
    }
    let info = raw.frame_info();
    let original = oriented(info.crop.width, info.crop.height, info.orientation);
    let (w, h) = original;
    let max_pixels = if raw.format() == RawFormat::Raf {
        decode::MAX_PIXELS
    } else {
        MAX_PIXELS
    };
    if !(1..=max_pixels).contains(&(u64::from(w) * u64::from(h))) {
        return Err(damaged());
    }
    let ratio = fit(original, viewport);
    // HalfSize works in complete Bayer pairs. A crop with an odd edge
    // would lose its last column or row when switching to 1:1.
    let half = info.cpp == 1 && (w | h) & 1 == 0 && ratio > 0.0 && ratio <= 0.40;
    let size = if half { (w / 2, h / 2) } else { original };
    let background = budget != usize::MAX;
    let bytes = size.0 as usize * size.1 as usize * 4;
    if bytes > budget || (background && !half) {
        return Err(memory());
    }
    let options = options(raw, half, limits, token, background);
    if raw.estimated_memory(&options) > limits.max_memory.unwrap_or(u64::MAX) {
        return Err(memory());
    }
    if !half
        && !background
        && let Some(d) = delivery
        && let Some(rect) = d.area.region(original)
        && let Some(crop) = region::develop(raw, &options, rect)
        && let Some(part) = d.area.with_photo(crop)
    {
        (d.send)(part);
    }
    if token.is_cancelled() {
        return Err(String::new());
    }
    let frame = raw.decode(options).map_err(|_| damaged())?;
    if frame.source != FrameSource::Sensor
        || frame.is_incomplete()
        || !frame.warnings().is_empty()
        || (frame.width, frame.height) != size
    {
        return Err(damaged());
    }
    let RawPixelData::U8(mut pixels) = frame.data else {
        return Err(damaged());
    };
    if pixels.len() != bytes {
        return Err(damaged());
    }
    // Opaque sRGB RGBA -> premultiplied BGRA. Keep one full raster.
    for chunk in pixels.chunks_mut(4 * 1024 * 1024) {
        if token.is_cancelled() {
            return Err(String::new());
        }
        for px in chunk.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
    }
    Ok(Photo {
        source: Source::Sensor,
        width: size.0,
        height: size.1,
        pixels,
        original,
    })
}

fn options(
    raw: &FlashRaw<'_>,
    half: bool,
    limits: Limits,
    token: &CancelToken,
    background: bool,
) -> DecodeOptions {
    let info = raw.frame_info();
    let cap = if cfg!(test) {
        2
    } else if background {
        4
    } else {
        8
    };
    let threads = thread::available_parallelism()
        .map_or(1, usize::from)
        .min(cap);
    let mut options = DecodeOptions::new(OutputFormat::Rgba8).with_cancel(token.clone());
    options.backend = Backend::CpuSimd;
    options.threads = Some(threads);
    options.limits = limits;
    options.corruption_policy = CorruptionPolicy::Strict;
    options.preview_fallback = false;
    options.demosaic = if half {
        Demosaic::HalfSize
    } else {
        Demosaic::Auto
    };
    // Follow explicitly enabled Sony geometry at both resolutions. Do not
    // resample a whole frame for CA alone, guess at shading, or process a
    // reduced YCbCr file as Bayer. Required DNG operations stay independent.
    if raw.format() == RawFormat::Arw && info.layout == SensorLayout::Bayer {
        let mut lens = LensCorrectionOptions {
            policy: LensPolicy::Camera,
            vignetting: false,
            ..Default::default()
        };
        let calibration = raw.lens_corrections(&lens);
        if calibration.source == Some(LensSource::Sony)
            && calibration.distortion.status == CorrectionStatus::Available
            && calibration.distortion.camera_setting == Some(true)
        {
            let ca = calibration.chromatic_aberration;
            lens.chromatic_aberration =
                ca.status == CorrectionStatus::Available && ca.camera_setting == Some(true);
            options.lens_correction = Some(lens);
        }
    }
    options
}
