//! WIC stays on the decode thread. Only tightly packed, oriented pixels cross
//! the worker boundary. Callers initialize COM for the lifetime of that thread.
use crate::{
    lang::tr,
    raw::{self, Mode},
};
use flashraw::CancelToken;
use std::path::Path;
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Imaging::*,
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, StructuredStorage::*},
    },
    core::{Error, HSTRING, Interface, Result as WinResult, w},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Raster,
    Sensor,
    Camera,
}

pub struct Photo {
    pub source: Source,
    pub width: u32,
    pub height: u32,
    /// Premultiplied BGRA8 in the sRGB output space used by the renderer.
    pub pixels: Vec<u8>,
    /// Dimensions after EXIF orientation, before the oversized-image limit.
    pub original: (u32, u32),
}

impl Photo {
    /// The stable coordinate space for zoom and pan, even on a smaller preview.
    pub fn canvas_size(&self) -> (u32, u32) {
        raster_size(self.original.0, self.original.1).unwrap_or((self.width, self.height))
    }

    pub fn is_preview(&self) -> bool {
        self.canvas_size() != (self.width, self.height)
    }

    pub fn needs_detail(&self, scale: f64) -> bool {
        let (w, h) = self.canvas_size();
        if (w, h) == (self.width, self.height) {
            return false;
        }
        // Fit may stretch an intermediate camera JPEG slightly. At actual
        // pixels always request the largest JPEG, even for near-equal sizes.
        let density = (self.width as f64 / w as f64).min(self.height as f64 / h as f64);
        let threshold = if self.source == Source::Camera {
            1.20
        } else {
            0.80
        };
        scale >= 1.0 || scale > threshold * density
    }
}

#[cfg(test)]
fn load_image(path: &Path) -> Result<Photo, String> {
    load_cancellable(path, usize::MAX, (0, 0), || false)
}

#[cfg(test)]
fn load_cancellable(
    path: &Path,
    budget: usize,
    viewport: (u32, u32),
    cancelled: impl FnMut() -> bool,
) -> Result<Photo, String> {
    load(
        path,
        budget,
        viewport,
        Mode::Develop,
        &CancelToken::new(),
        cancelled,
    )
}

pub const FORMATS: &[&str] = &[
    "jpg", "jpeg", "jpe", "jfif", "png", "bmp", "dib", "tif", "tiff", "gif", "ico", "wdp", "jxr",
    "hdp", "webp", "heic", "heif", "avif", "arw", "dng",
];

pub fn supported(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| FORMATS.iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

/// The foreground request passes usize::MAX. For prefetch we check the header
/// against the remaining budget before allocating any output pixels. A zero
/// viewport requests all available detail, regardless of the current window.
pub fn load(
    path: &Path,
    budget: usize,
    viewport: (u32, u32),
    mode: Mode,
    token: &CancelToken,
    mut cancelled: impl FnMut() -> bool,
) -> Result<Photo, String> {
    if !supported(path) {
        return Err(tr("Unsupported file type", "暂不支持这种文件类型").into());
    }
    // A malformed file must not permanently stop the sole decoding worker.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if raw::is_raw(path) {
            raw::load(path, budget, viewport, mode, token, &mut cancelled)
        } else {
            decode(path, budget, viewport, &mut cancelled).map_err(message)
        }
    }))
    .unwrap_or_else(|_| Err(tr("Could not decode this file", "无法解码此文件").into()))
}

fn message(err: Error) -> String {
    match err.code() {
        WINCODEC_ERR_UNKNOWNIMAGEFORMAT | WINCODEC_ERR_COMPONENTNOTFOUND => tr(
            "Unknown format or missing Windows codec",
            "无法识别图片格式，或系统缺少对应的解码器",
        )
        .into(),
        WINCODEC_ERR_BADHEADER
        | WINCODEC_ERR_BADIMAGE
        | WINCODEC_ERR_BADSTREAMDATA
        | WINCODEC_ERR_FRAMEMISSING
        | WINCODEC_ERR_STREAMREAD => {
            tr("Damaged or incomplete image", "图片文件可能已损坏或不完整").into()
        }
        WINCODEC_ERR_IMAGESIZEOUTOFRANGE => {
            tr("Image exceeds the size limit", "图片尺寸超出安全范围").into()
        }
        E_OUTOFMEMORY => tr(
            "Not enough memory to open this photo",
            "内存不足，无法打开这张图片",
        )
        .into(),
        _ => err.to_string(),
    }
}

const MAX_PIXELS: u64 = 384 * 1024 * 1024 / 4;
const MAX_EDGE: u32 = 32_768;

fn raster_size(w: u32, h: u32) -> WinResult<(u32, u32)> {
    let pixels = u64::from(w) * u64::from(h);
    // A scaler can reduce our buffer, but cannot bound a third-party codec's
    // internal allocations. Reject implausibly large headers before CopyPixels.
    if pixels == 0 || pixels > 512_000_000 || w.max(h) > 262_144 {
        return Err(WINCODEC_ERR_IMAGESIZEOUTOFRANGE.into());
    }
    let scale = (MAX_PIXELS as f64 / pixels as f64)
        .sqrt()
        .min(f64::from(MAX_EDGE) / f64::from(w.max(h)))
        .min(1.0);
    let scaled = |n| ((f64::from(n) * scale) as u32).max(1);
    Ok((scaled(w), scaled(h)))
}

fn jpeg_size((w, h): (u32, u32), canvas: (u32, u32), (vw, vh): (u32, u32)) -> (u32, u32) {
    let pixels = u64::from(w) * u64::from(h);
    if vw == 0 || vh == 0 || pixels < 16_000_000 {
        return canvas;
    }
    // WIC's JPEG decoder can downscale during the inverse DCT. Prefer the
    // smallest native level that still oversamples the fitted photo by 45%.
    let (cw, ch) = canvas;
    let fit = (f64::from(vw) / f64::from(cw)).min(f64::from(vh) / f64::from(ch));
    for divisor in [8, 4, 2] {
        if divisor == 8 && pixels <= 100_000_000 {
            continue;
        }
        let (x, y) = (w.div_ceil(divisor), h.div_ceil(divisor));
        if x <= cw
            && y <= ch
            && f64::from(x) >= f64::from(cw) * fit * 1.45
            && f64::from(y) >= f64::from(ch) * fit * 1.45
        {
            return (x, y);
        }
    }
    canvas
}

/// Progressive JPEG can hold the entire image's 16-bit DCT coefficients
/// even for a tiny preview. Reserve room for those during speculative loads.
fn jpeg_scratch(frame: &IWICBitmapFrameDecode) -> u64 {
    let mut header = WICJpegFrameHeader::default();
    // SAFETY: this optional WIC interface and its output remain on the worker.
    let result = frame
        .cast::<IWICJpegFrameDecode>()
        .and_then(|jpeg| unsafe { jpeg.GetFrameHeader(&mut header) });
    if result.is_err() || header.ScanType == WICJpegScanTypeInterleaved {
        return 0;
    }
    let bytes_per_pixel = match header.SampleFactors {
        WIC_JPEG_SAMPLE_FACTORS_ONE => 2,
        WIC_JPEG_SAMPLE_FACTORS_THREE_420 => 3,
        WIC_JPEG_SAMPLE_FACTORS_THREE_422 | WIC_JPEG_SAMPLE_FACTORS_THREE_440 => 4,
        WIC_JPEG_SAMPLE_FACTORS_THREE_444 => 6,
        _ => 8,
    };
    let blocks = |n| u64::from(n).next_multiple_of(16);
    blocks(header.Width)
        .saturating_mul(blocks(header.Height))
        .saturating_mul(bytes_per_pixel)
}

fn decode(
    path: &Path,
    budget: usize,
    viewport: (u32, u32),
    cancelled: &mut dyn FnMut() -> bool,
) -> WinResult<Photo> {
    // SAFETY: all WIC objects are local to the initialized apartment. The file
    // name remains alive throughout the call and each out parameter is valid.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        // WIC may still apply MAX_PATH to ordinary absolute names. Rust's
        // canonicalize supplies a verbatim DOS/UNC path for the long case.
        let mut filename = HSTRING::from(path.as_os_str());
        if filename.len() >= MAX_PATH as usize
            && let Ok(full) = path.canonicalize()
        {
            filename = HSTRING::from(full.as_os_str());
        }
        let decoder = factory.CreateDecoderFromFilename(
            &filename,
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )?;
        let container = decoder.GetContainerFormat()?;
        let mut frame = decoder.GetFrame(0)?;
        let (mut w, mut h) = (0, 0);
        frame.GetSize(&mut w, &mut h)?;
        // Icon directories often put the 16px variant first.
        if container == GUID_ContainerFormatIco {
            for i in 1..decoder.GetFrameCount()?.min(128) {
                let Ok(icon) = decoder.GetFrame(i) else {
                    continue;
                };
                let (mut x, mut y) = (0, 0);
                if icon.GetSize(&mut x, &mut y).is_ok()
                    && u64::from(x) * u64::from(y) > u64::from(w) * u64::from(h)
                {
                    (frame, w, h) = (icon, x, y);
                }
            }
        }
        let orientation = if container == GUID_ContainerFormatPng {
            png_orientation(path).unwrap_or_else(|| orientation(&frame))
        } else {
            orientation(&frame)
        };
        read_frame(
            &factory,
            &frame,
            Raster {
                size: (w, h),
                jpeg: container == GUID_ContainerFormatJpeg,
                orientation,
            },
            budget,
            viewport,
            cancelled,
        )
    }
}

// Only a bounded JPEG slice reaches the system JPEG decoder. No RAW path,
// container stream, codec discovery or filename is available to it.
pub fn camera_jpeg(
    bytes: &[u8],
    expected: (u32, u32),
    orientation: u32,
    budget: usize,
    viewport: (u32, u32),
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<Photo, String> {
    let mut read = || -> WinResult<Photo> {
        // SAFETY: both the borrowed JPEG and its stream outlive the decoder
        // and frame. No COM object escapes this worker's apartment.
        unsafe {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let stream = factory.CreateStream()?;
            stream.InitializeFromMemory(bytes)?;
            let decoder: IWICBitmapDecoder =
                CoCreateInstance(&CLSID_WICJpegDecoder, None, CLSCTX_INPROC_SERVER)?;
            decoder.Initialize(&stream, WICDecodeMetadataCacheOnDemand)?;
            let frame = decoder.GetFrame(0)?;
            let (mut w, mut h) = (0, 0);
            frame.GetSize(&mut w, &mut h)?;
            if expected != (w, h) || !(1..=8).contains(&orientation) {
                return Err(WINCODEC_ERR_BADIMAGE.into());
            }
            read_frame(
                &factory,
                &frame,
                Raster {
                    size: (w, h),
                    jpeg: true,
                    orientation,
                },
                budget,
                viewport,
                cancelled,
            )
        }
    };
    let mut photo = read().map_err(message)?;
    photo.source = Source::Camera;
    Ok(photo)
}

struct Raster {
    size: (u32, u32),
    jpeg: bool,
    orientation: u32,
}

fn read_frame(
    factory: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
    Raster {
        size: (w, h),
        jpeg,
        orientation,
    }: Raster,
    budget: usize,
    viewport: (u32, u32),
    cancelled: &mut dyn FnMut() -> bool,
) -> WinResult<Photo> {
    let canvas = raster_size(w, h)?;
    if cancelled() {
        return Err(E_ABORT.into());
    }
    // SAFETY: COM state, frame and transformations remain worker-local.
    unsafe {
        let oriented = |x, y| if orientation >= 5 { (y, x) } else { (x, y) };
        let (width, height) = if jpeg {
            jpeg_size((w, h), canvas, oriented(viewport.0, viewport.1))
        } else {
            canvas
        };
        let bytes = width as usize * height as usize * 4;
        if bytes > budget
            || (budget != usize::MAX && jpeg && jpeg_scratch(frame) > (budget - bytes) as u64)
        {
            return Err(E_OUTOFMEMORY.into());
        }
        let mut source: IWICBitmapSource = frame.clone().into();
        if (w, h) != (width, height) {
            let scaler = factory.CreateBitmapScaler()?;
            scaler.Initialize(&source, width, height, WICBitmapInterpolationModeFant)?;
            source = scaler.into();
        }
        let mut pixels = buffer(bytes)?;
        let mut read = |src: &IWICBitmapSource| {
            let premul = WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, src)?;
            copy_oriented(&premul, width, height, orientation, &mut pixels, cancelled)
        };
        // A broken embedded profile must not prevent an otherwise valid photo
        // from opening. Some codecs defer errors until the first CopyPixels.
        match to_srgb(factory, frame, &source).map(|rgb| read(&rgb)) {
            Some(Ok(())) => (),
            Some(Err(e)) if e.code() == E_ABORT => return Err(e),
            _ => read(&source)?,
        }
        let (width, height) = oriented(width, height);
        Ok(Photo {
            source: Source::Raster,
            width,
            height,
            pixels,
            original: oriented(w, h),
        })
    }
}

fn buffer(len: usize) -> WinResult<Vec<u8>> {
    let mut data = Vec::new();
    data.try_reserve_exact(len)
        .map_err(|_| Error::from(E_OUTOFMEMORY))?;
    data.resize(len, 0);
    Ok(data)
}

fn orientation(frame: &IWICBitmapFrameDecode) -> u32 {
    // SAFETY: WIC populates a fresh PROPVARIANT, cleared on every path.
    unsafe {
        let Ok(reader) = frame.GetMetadataQueryReader() else {
            return 1;
        };
        for key in [
            w!("/app1/ifd/{ushort=274}"),
            w!("/ifd/{ushort=274}"),
            w!("/xmp/tiff:Orientation"),
            w!("/ifd/xmp/tiff:Orientation"),
        ] {
            let mut value = PROPVARIANT::default();
            let result = reader
                .GetMetadataByName(key, &mut value)
                .and_then(|_| PropVariantToUInt32(&value));
            let _ = PropVariantClear(&mut value);
            if let Ok(tag @ 1..=8) = result {
                return tag;
            }
        }
    }
    1
}

/// The Windows PNG codec doesn't expose eXIf via IWICMetadataQueryReader.
/// Inspect only pre-IDAT metadata, with hard limits on chunks and bytes.
fn png_orientation(path: &Path) -> Option<u32> {
    use std::io::{BufReader, Read};
    let mut file = BufReader::new(std::fs::File::open(path).ok()?);
    file.seek_relative(8).ok()?; // WIC has already identified the PNG signature.
    for _ in 0..128 {
        let mut header = [0; 8];
        file.read_exact(&mut header).ok()?;
        let len = u32::from_be_bytes(header[..4].try_into().ok()?);
        match &header[4..] {
            b"IDAT" | b"IEND" => return None,
            b"eXIf" => {
                let mut exif = vec![0; len.min(65_536) as usize];
                file.read_exact(&mut exif).ok()?;
                return ifd_orientation(&exif);
            }
            _ => file.seek_relative(i64::from(len) + 4).ok()?, // payload + CRC
        }
    }
    None
}

/// Read just the single SHORT in IFD0. Never follow nested TIFF offsets.
fn ifd_orientation(data: &[u8]) -> Option<u32> {
    let little = match data.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let short = |b| {
        if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        }
    };
    let long = |b| {
        if little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        }
    };
    let offset = long(data.get(4..8)?.try_into().ok()?) as usize;
    let ifd = data.get(offset..)?;
    let count = short(ifd.get(..2)?.try_into().ok()?);
    for entry in ifd[2..].as_chunks::<12>().0.iter().take(count as usize) {
        if short([entry[0], entry[1]]) == 274
            && short([entry[2], entry[3]]) == 3
            && long(entry[4..8].try_into().ok()?) == 1
        {
            let value = short([entry[8], entry[9]]);
            return (1..=8).contains(&value).then_some(value.into());
        }
    }
    None
}

/// The same sRGB profile is often embedded verbatim by Windows applications.
/// Skip that expensive, lossy round trip only on exact byte equality.
fn is_system_srgb(context: &IWICColorContext) -> bool {
    use std::{ffi::OsString, io::Read, os::windows::ffi::OsStringExt, sync::OnceLock};
    use windows::{
        Win32::UI::ColorSystem::{GetStandardColorSpaceProfileW, LCS_sRGB},
        core::PWSTR,
    };
    static SRGB: OnceLock<Option<Vec<u8>>> = OnceLock::new();
    // SAFETY: GetStandardColorSpaceProfileW takes a byte count, not a character
    // count. Both destination slices remain alive for the duration of each call.
    unsafe {
        let Some(profile) = SRGB.get_or_init(|| {
            let mut path = [0u16; 1024];
            let mut size = size_of_val(&path) as u32;
            GetStandardColorSpaceProfileW(
                None,
                LCS_sRGB.0 as u32,
                Some(PWSTR(path.as_mut_ptr())),
                &mut size,
            )
            .ok()
            .ok()?;
            let end = path.iter().position(|&c| c == 0)?;
            let file = std::fs::File::open(OsString::from_wide(&path[..end])).ok()?;
            let mut bytes = Vec::new();
            file.take(65_537).read_to_end(&mut bytes).ok()?;
            (128..=65_536).contains(&bytes.len()).then_some(bytes)
        }) else {
            return false;
        };
        let mut embedded = vec![0; profile.len()];
        let mut count = 0;
        context.GetProfileBytes(&mut embedded, &mut count).is_ok()
            && count as usize == profile.len()
            && embedded == *profile
    }
}

fn to_srgb(
    factory: &IWICImagingFactory,
    frame: &IWICBitmapFrameDecode,
    source: &IWICBitmapSource,
) -> Option<IWICBitmapSource> {
    // SAFETY: each color context starts uninitialized. WIC may return both
    // an ICC profile and an EXIF color space. The explicit ICC takes priority.
    unsafe {
        let mut contexts = [
            Some(factory.CreateColorContext().ok()?),
            Some(factory.CreateColorContext().ok()?),
        ];
        let mut count = 0;
        frame.GetColorContexts(&mut contexts, &mut count).ok()?;
        let input = contexts
            .into_iter()
            .take(count as usize)
            .flatten()
            .filter_map(|c| {
                let kind = c.GetType().ok()?;
                if kind == WICColorContextProfile {
                    Some((1, c))
                } else if kind == WICColorContextExifColorSpace && c.GetExifColorSpace().ok()? == 2
                {
                    Some((0, c))
                } else {
                    None // Already sRGB or uncalibrated.
                }
            })
            .max_by_key(|(priority, _)| *priority)?
            .1;
        if is_system_srgb(&input) {
            return None;
        }
        // The color transformer accepts actual channels, not palette indices.
        // Expand only indexed sources so CMYK and high-depth data stay native.
        let indexed = [
            GUID_WICPixelFormat1bppIndexed,
            GUID_WICPixelFormat2bppIndexed,
            GUID_WICPixelFormat4bppIndexed,
            GUID_WICPixelFormat8bppIndexed,
        ];
        let expanded;
        let source = if indexed.contains(&source.GetPixelFormat().ok()?) {
            expanded = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, source).ok()?;
            &expanded
        } else {
            source
        };
        let output = factory.CreateColorContext().ok()?;
        output.InitializeFromExifColorSpace(1).ok()?;
        let transform = factory.CreateColorTransformer().ok()?;
        transform
            .Initialize(source, &input, &output, &GUID_WICPixelFormat32bppBGRA)
            .ok()?;
        Some(transform.into())
    }
}

fn copy_oriented(
    source: &IWICBitmapSource,
    w: u32,
    h: u32,
    tag: u32,
    pixels: &mut [u8],
    cancelled: &mut dyn FnMut() -> bool,
) -> WinResult<()> {
    // SAFETY: validated dimensions bound every rectangle and stride. Each
    // CopyPixels receives a full destination slice for exactly those rows.
    if tag <= 4 {
        // Bounded strips let a newer selection preempt a long JPEG/PNG load.
        let stride = w as usize * 4;
        let rows = 128.min(4 * 1024 * 1024 / stride);
        for (i, bytes) in pixels.chunks_mut(rows * stride).enumerate() {
            if cancelled() {
                return Err(E_ABORT.into());
            }
            let rect = WICRect {
                X: 0,
                Y: (i * rows) as i32,
                Width: w as i32,
                Height: (bytes.len() / stride) as i32,
            };
            unsafe { source.CopyPixels(&rect, w * 4, bytes)? };
        }
        let (px, _) = pixels.as_chunks_mut::<4>();
        match tag {
            2 => px
                .chunks_exact_mut(w as usize)
                .for_each(|row| row.reverse()),
            3 => px.reverse(),
            4 => {
                let width = w as usize;
                let (top, bottom) = px.split_at_mut((h / 2) as usize * width);
                for (a, b) in top
                    .chunks_exact_mut(width)
                    .zip(bottom.chunks_exact_mut(width).rev())
                {
                    a.swap_with_slice(b);
                }
            }
            _ => {}
        }
        return Ok(());
    }
    // Rotating the WIC source directly can repeatedly decode the same rows.
    // Read consecutive strips once instead, using at most 4 MiB of scratch.
    const STRIP: usize = 32;
    let mut scratch = buffer(w as usize * 4 * STRIP.min(h as usize))?;
    let (out, _) = pixels.as_chunks_mut::<4>();
    for y in (0..h as usize).step_by(STRIP) {
        if cancelled() {
            return Err(E_ABORT.into());
        }
        let rows = STRIP.min(h as usize - y);
        let rect = WICRect {
            X: 0,
            Y: y as i32,
            Width: w as i32,
            Height: rows as i32,
        };
        let bytes = &mut scratch[..rows * w as usize * 4];
        unsafe { source.CopyPixels(&rect, w * 4, bytes)? };
        let (strip, _) = bytes.as_chunks::<4>();
        let first = if matches!(tag, 6 | 7) {
            h as usize - y - rows
        } else {
            y
        };
        for (row, dst) in out.chunks_exact_mut(h as usize).enumerate() {
            let x = if matches!(tag, 7 | 8) {
                w as usize - 1 - row
            } else {
                row
            };
            let dst = &mut dst[first..first + rows];
            for (dy, p) in dst.iter_mut().enumerate() {
                let sy = if matches!(tag, 6 | 7) {
                    rows - 1 - dy
                } else {
                    dy
                };
                *p = strip[sy * w as usize + x];
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

    struct Apartment;
    impl Apartment {
        fn new() -> Self {
            unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap() };
            Self
        }
    }
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    #[test]
    fn bounded_rasters_preserve_normal_photos_and_handle_extremes() {
        assert_eq!(raster_size(9504, 6336).unwrap(), (9504, 6336));
        assert_eq!(raster_size(131_072, 1).unwrap(), (32_768, 1));
        for (w, h) in [(13_000, 8_800), (22_000, 22_000), (65_000, 7_800)] {
            let (x, y) = raster_size(w, h).unwrap();
            assert!(u64::from(x) * u64::from(y) <= MAX_PIXELS);
            assert!(x.max(y) <= MAX_EDGE);
            assert!((x as f64 / w as f64 - y as f64 / h as f64).abs() <= 1.0 / w.min(h) as f64);
        }
        for (w, h) in [
            (0, 1),
            (1, 0),
            (u32::MAX, u32::MAX),
            (200_000, 3000),
            (1, u32::MAX),
        ] {
            assert!(raster_size(w, h).is_err());
        }
    }

    #[test]
    fn actual_pixels_never_stop_at_a_smaller_camera_jpeg() {
        let mut photo = Photo {
            source: Source::Camera,
            original: (2000, 1500),
            width: 1920,
            height: 1440,
            pixels: Vec::new(),
        };
        assert!(!photo.needs_detail(0.97));
        assert!(photo.needs_detail(1.0));
        photo.original = (1920, 1440);
        assert!(!photo.needs_detail(2.0));

        photo.source = Source::Sensor;
        photo.original = (3840, 2880);
        assert!(!photo.needs_detail(0.40));
        assert!(photo.needs_detail(0.41));
    }

    #[test]
    fn jpeg_levels_oversample_the_fitted_view_in_both_axes() {
        let size = |(w, h), view| jpeg_size((w, h), raster_size(w, h).unwrap(), view);
        let source = (6000, 4000);
        assert_eq!(size(source, (0, 0)), source);
        assert_eq!(size(source, (3840, 2160)), source);
        assert_eq!(size(source, (1600, 960)), (3000, 2000));
        assert_eq!(size(source, (960, 1600)), (1500, 1000)); // same viewport, EXIF 6
        assert_eq!(size(source, (2068, 1380)), (3000, 2000));
        assert_eq!(size(source, (2069, 1380)), source);
        assert_eq!(size((6001, 4001), (1000, 700)), (1501, 1001));
        assert_eq!(size((3840, 2400), (960, 540)), (3840, 2400));
        assert_eq!(size((10000, 10000), (640, 480)), (2500, 2500));
        assert_eq!(size((13000, 8800), (960, 540)), (1625, 1100));
    }

    #[test]
    fn permanent_raster_cap_is_distinct_from_a_preview() {
        let mut photo = Photo {
            source: Source::Raster,
            width: 1625,
            height: 1100,
            original: (13000, 8800),
            pixels: Vec::new(),
        };
        let canvas = photo.canvas_size();
        assert!(photo.is_preview());
        assert_ne!(canvas, photo.original);
        (photo.width, photo.height) = canvas;
        assert!(!photo.is_preview());
    }

    #[test]
    fn ifd_accepts_both_byte_orders_and_rejects_truncation() {
        let little = b"II*\x00\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0";
        let big = b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x07\0\0";
        assert_eq!(ifd_orientation(little), Some(6));
        assert_eq!(ifd_orientation(big), Some(7));
        for len in 0..little.len() {
            assert_eq!(ifd_orientation(&little[..len]), None);
        }
        let mut malformed = *little;
        malformed[18] = 9;
        assert_eq!(ifd_orientation(&malformed), None);
        malformed[4..8].fill(255);
        assert_eq!(ifd_orientation(&malformed), None);
    }

    #[test]
    fn eight_orientations_across_multiple_scanline_strips() {
        let _apartment = Apartment::new();
        let (w, h) = (3, 67);
        let original: Vec<_> = (0..w * h).flat_map(|i| [i as u8, 0, 0, 255]).collect();
        let bitmap = unsafe {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
            factory
                .CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat32bppPBGRA, w * 4, &original)
                .unwrap()
        };
        for tag in 1..=8 {
            let mut output = vec![0; original.len()];
            copy_oriented(&bitmap, w, h, tag, &mut output, &mut || false).unwrap();
            let width = if tag <= 4 { w } else { h };
            for y in 0..h {
                for x in 0..w {
                    let (rx, ry) = (w - 1 - x, h - 1 - y);
                    let (dx, dy) = match tag {
                        1 => (x, y),
                        2 => (rx, y),
                        3 => (rx, ry),
                        4 => (x, ry),
                        5 => (y, x),
                        6 => (ry, x),
                        7 => (ry, rx),
                        _ => (y, rx),
                    };
                    let i = ((dy * width + dx) * 4) as usize;
                    assert_eq!(
                        &output[i..i + 4],
                        &[(y * w + x) as u8, 0, 0, 255],
                        "EXIF {tag}"
                    );
                }
            }
        }
        let mut output = vec![0; original.len()];
        let mut seen = 0;
        let cancelled = copy_oriented(&bitmap, w, h, 6, &mut output, &mut || {
            seen += 1;
            seen == 2
        });
        assert_eq!(cancelled.unwrap_err().code(), E_ABORT);
        assert_eq!(seen, 2);
    }

    #[test]
    fn transparent_png_is_premultiplied_and_respects_prefetch_budget() {
        let _apartment = Apartment::new();
        // Two RGBA pixels [255,64,0,128], [0,64,255,0]. Hidden RGB must
        // disappear before interpolation to avoid bright transparent edges.
        let png: &[u8] = &[
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 1,
            8, 6, 0, 0, 0, 244, 34, 127, 138, 0, 0, 0, 17, 73, 68, 65, 84, 120, 156, 99, 248, 239,
            192, 208, 192, 224, 240, 159, 1, 0, 14, 255, 2, 255, 31, 177, 168, 225, 0, 0, 0, 0, 73,
            69, 78, 68, 174, 66, 96, 130,
        ];
        let path = std::env::temp_dir().join(format!("noir-透明-{}.png", std::process::id()));
        std::fs::write(&path, png).unwrap();
        let photo = load_image(&path).unwrap();
        let skipped = load_cancellable(&path, 7, (0, 0), || false).is_err();
        let allowed = load_cancellable(&path, 8, (0, 0), || false).is_ok();
        std::fs::remove_file(path).unwrap();
        assert!(skipped && allowed);
        assert_eq!(photo.original, (2, 1));
        assert_eq!(photo.pixels, [0, 32, 128, 128, 0, 0, 0, 0]);
    }

    #[test]
    #[ignore = "Set NOIR_BENCH_IMAGE to a local image and run with --release --ignored --nocapture"]
    fn decode_timing() {
        let path = std::env::var_os("NOIR_BENCH_IMAGE").expect("Set NOIR_BENCH_IMAGE");
        let viewport = std::env::var("NOIR_BENCH_VIEWPORT").map_or((0, 0), |size| {
            let (w, h) = size
                .split_once('x')
                .expect("Expected WIDTHxHEIGHT in physical pixels");
            (w.parse().unwrap(), h.parse().unwrap())
        });
        let _apartment = Apartment::new();
        let mut times = [0.0_f64; 11];
        for i in 0..=times.len() {
            let start = std::time::Instant::now();
            let photo = load_cancellable(Path::new(&path), usize::MAX, viewport, || false).unwrap();
            let ms = start.elapsed().as_secs_f64() * 1000.;
            if i == 0 {
                println!(
                    "{}×{} → {}×{} ({} B), first decode {ms:.2} ms",
                    photo.original.0,
                    photo.original.1,
                    photo.width,
                    photo.height,
                    photo.pixels.len()
                );
            } else {
                times[i - 1] = ms;
            }
        }
        times.sort_unstable_by(f64::total_cmp);
        println!(
            "Warm decode, 11 iterations. Median {:.2} ms, range {:.2}–{:.2} ms",
            times[5], times[0], times[10]
        );
    }
}
