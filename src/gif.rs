//! On-demand GIF playback on a COM-initialized worker. WIC decodes the raw
//! rectangles. Only one canvas survives between calls, after frame disposal.
use crate::{
    decode::{Photo, Source},
    lang::tr,
};
use std::{fs::File, io::Read, path::Path, time::Duration};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Imaging::*,
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, StructuredStorage::*},
    },
    core::{Error, HSTRING, PCWSTR, Result as WinResult, w},
};

const MAX_FILE: u64 = 32 << 20;
const MAX_PIXELS: u64 = 8 << 20;
const MAX_FRAMES: u32 = 4096;
const BLOCK: usize = 1 << 20;
type Color = [u8; 4];

pub struct Frame {
    pub photo: Photo,
    pub delay: Duration,
    pub index: u32, // One-based, within this cycle.
    pub count: u32,
}

pub struct Decoder {
    // Field order matters. The stream borrows the allocation until the
    // decoder is released. Neither the bytes nor the COM objects escape.
    source: IWICBitmapDecoder,
    _encoded: Vec<u8>,
    size: (u32, u32),
    background: Color,
    base: Vec<u8>,
    repeats: Option<u16>,
    index: u32,
    count: u32,
}

fn message(e: Error) -> String {
    match e.code() {
        E_ABORT => "",
        WINCODEC_ERR_FRAMEMISSING => tr("Single-frame GIF", "这张 GIF 只有一帧"),
        WINCODEC_ERR_IMAGESIZEOUTOFRANGE | E_OUTOFMEMORY => {
            tr("GIF exceeds playback limits", "GIF 超出播放限制")
        }
        _ => tr("Cannot play this GIF", "无法播放这张 GIF"),
    }
    .into()
}

fn check(cancelled: &mut dyn FnMut() -> bool) -> WinResult<()> {
    if cancelled() {
        return Err(E_ABORT.into());
    }
    Ok(())
}

fn reserve(data: &mut Vec<u8>, len: usize) -> WinResult<()> {
    data.try_reserve_exact(len)
        .map_err(|_| E_OUTOFMEMORY.into())
}

fn property<T>(
    reader: &IWICMetadataQueryReader,
    name: PCWSTR,
    get: impl FnOnce(&PROPVARIANT) -> WinResult<T>,
) -> WinResult<T> {
    // SAFETY: convert to an owned value and release even on a failed query.
    unsafe {
        let mut value = PROPVARIANT::default();
        let result = reader
            .GetMetadataByName(name, &mut value)
            .and_then(|_| get(&value));
        let _ = PropVariantClear(&mut value);
        result
    }
}

fn number(reader: &IWICMetadataQueryReader, key: PCWSTR) -> WinResult<u32> {
    property(reader, key, |v| unsafe { PropVariantToUInt32(v) })
}

fn prefix<const N: usize>(reader: &IWICMetadataQueryReader, key: String) -> Option<[u8; N]> {
    let key = HSTRING::from(key);
    property(reader, PCWSTR(key.as_ptr()), |v| {
        let mut bytes = [0; N];
        // SAFETY: the conversion rejects short vectors and copies exactly N bytes.
        unsafe { PropVariantToBuffer(v, bytes.as_mut_ptr().cast(), N as u32)? };
        Ok(bytes)
    })
    .ok()
}

// The Netscape value counts restarts. Missing means play once, zero forever.
fn repeats(reader: &IWICMetadataQueryReader) -> Option<u16> {
    for i in 0..16 {
        let path = if i == 0 {
            "/appext".into()
        } else {
            format!("/[{i}]appext")
        };
        let Some(app) = prefix::<11>(reader, format!("{path}/Application")) else {
            break;
        };
        if matches!(&app, b"NETSCAPE2.0" | b"ANIMEXTS1.0")
            && let Some([3, 1, lo, hi]) = prefix::<4>(reader, format!("{path}/Data"))
        {
            let n = u16::from_le_bytes([lo, hi]);
            return (n != 0).then_some(n);
        }
    }
    Some(0)
}

fn background(source: &IWICBitmapDecoder, reader: &IWICMetadataQueryReader) -> WinResult<Color> {
    let index = number(reader, w!("/logscrdesc/BackgroundColorIndex"))? as usize;
    // SAFETY: WIC supplies the global palette, independent of local frame tables.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let palette = factory.CreatePalette()?;
        source.CopyPalette(&palette)?;
        let mut colors = [0u32; 256];
        let mut count = 0;
        palette.GetColors(&mut colors, &mut count)?;
        let color = colors
            .get(index)
            .filter(|_| index < count as usize)
            .ok_or(WINCODEC_ERR_BADIMAGE)?;
        Ok((*color | 0xff00_0000).to_le_bytes())
    }
}

fn screen(reader: &IWICMetadataQueryReader) -> WinResult<(u32, u32)> {
    let w = number(reader, w!("/logscrdesc/Width"))?;
    let h = number(reader, w!("/logscrdesc/Height"))?;
    if w.max(h) > 16_384 || !(1..=MAX_PIXELS).contains(&(u64::from(w) * u64::from(h))) {
        return Err(WINCODEC_ERR_IMAGESIZEOUTOFRANGE.into());
    }
    Ok((w, h))
}

struct Patch {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    delay: Duration,
    disposal: u32,
    transparent: bool,
}

impl Patch {
    fn read(frame: &IWICBitmapFrameDecode, size: (u32, u32)) -> WinResult<Self> {
        let (mut w, mut h) = (0, 0);
        unsafe { frame.GetSize(&mut w, &mut h)? };
        let meta = unsafe { frame.GetMetadataQueryReader()? };
        let x = number(&meta, w!("/imgdesc/Left"))?;
        let y = number(&meta, w!("/imgdesc/Top"))?;
        if w == 0 || h == 0 || x.saturating_add(w) > size.0 || y.saturating_add(h) > size.1 {
            return Err(WINCODEC_ERR_BADIMAGE.into());
        }
        let cs = number(&meta, w!("/grctlext/Delay")).unwrap_or(0);
        Ok(Self {
            x,
            y,
            w,
            h,
            delay: Duration::from_millis(if cs < 2 { 100 } else { u64::from(cs) * 10 }),
            disposal: number(&meta, w!("/grctlext/Disposal")).unwrap_or(0),
            transparent: property(&meta, w!("/grctlext/TransparencyFlag"), |v| unsafe {
                // Some WIC decoders return VT_BOOL with raw value 1.
                // PropVariantToBoolean recognizes -1 but rejects that 1.
                // SAFETY: check the union discriminator before reading boolVal.
                let value = &v.Anonymous.Anonymous;
                Ok(value.vt == windows::Win32::System::Variant::VT_BOOL
                    && value.Anonymous.boolVal.0 != 0)
            })
            .unwrap_or(false),
        })
    }

    fn row(&self, width: u32, y: u32) -> std::ops::Range<usize> {
        let start = (((self.y + y) * width + self.x) * 4) as usize;
        start..start + self.w as usize * 4
    }

    fn paint(
        &self,
        frame: &IWICBitmapFrameDecode,
        photo: &mut Photo,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> WinResult<()> {
        // WIC applies each frame's local palette, interlace and transparent
        // index. GIF alpha is binary. Transparent cells leave the canvas intact.
        let source = unsafe { WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, frame)? };
        let pitch = self.w as usize * 4;
        let rows = (BLOCK / pitch).min(self.h as usize);
        let mut strip = Vec::new();
        for y in (0..self.h as usize).step_by(rows) {
            check(cancelled)?;
            let n = rows.min(self.h as usize - y);
            let rect = WICRect {
                X: 0,
                Y: y as i32,
                Width: self.w as i32,
                Height: n as i32,
            };
            // Opaque, full-width frames can go straight into the output,
            // without an extra allocation or a second full-frame copy.
            let dst = if !self.transparent && self.w == photo.width {
                let start = (self.y as usize + y) * pitch;
                &mut photo.pixels[start..start + n * pitch]
            } else {
                if strip.is_empty() {
                    reserve(&mut strip, n * pitch)?;
                }
                strip.resize(n * pitch, 0);
                &mut strip[..]
            };
            // SAFETY: the rectangle and destination cover exactly n complete rows.
            unsafe { source.CopyPixels(&rect, self.w * 4, dst)? };
            for (j, src) in strip.chunks_exact(pitch).enumerate() {
                let dst = &mut photo.pixels[self.row(photo.width, (y + j) as u32)];
                if self.transparent {
                    let src = src.as_chunks::<4>().0;
                    for (a, b) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src) {
                        if b[3] != 0 {
                            *a = *b;
                        }
                    }
                } else {
                    dst.copy_from_slice(src);
                }
            }
        }
        check(cancelled)
    }

    fn commit(&self, photo: &Photo, base: &mut [u8], bg: Color) {
        // The old base already is the restore-previous result. Commit only
        // after successful composition so a cancelled frame leaves it intact.
        if self.disposal != 3 {
            for y in 0..self.h {
                let row = self.row(photo.width, y);
                if self.disposal == 2 {
                    base[row].as_chunks_mut::<4>().0.fill(bg);
                } else {
                    base[row.clone()].copy_from_slice(&photo.pixels[row]);
                }
            }
        }
    }

    fn compose(
        &self,
        frame: &IWICBitmapFrameDecode,
        (width, height): (u32, u32),
        background: Color,
        mut base: Option<&mut Vec<u8>>,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> WinResult<Photo> {
        let bg = if self.transparent { [0; 4] } else { background };
        let len = (width * height * 4) as usize;
        let mut pixels = Vec::new();
        reserve(&mut pixels, len)?;
        for start in (0..len).step_by(BLOCK) {
            check(cancelled)?;
            let end = (start + BLOCK).min(len);
            if let Some(old) = base.as_ref().filter(|p| !p.is_empty()) {
                pixels.extend_from_slice(&old[start..end]);
            } else {
                pixels.resize(end, 0);
                if bg != [0; 4] {
                    pixels[start..].as_chunks_mut::<4>().0.fill(bg);
                }
            }
        }
        if let Some(old) = base.as_mut().filter(|p| p.is_empty()) {
            reserve(old, len)?;
            old.extend_from_slice(&pixels);
        }
        let mut photo = Photo {
            width,
            height,
            original: (width, height),
            pixels,
            source: Source::Raster,
        };
        self.paint(frame, &mut photo, cancelled)?;
        if let Some(base) = base {
            self.commit(&photo, base, bg);
        }
        Ok(photo)
    }
}

/// Reuse the normal decoder for offset first frames. Full-canvas GIFs,
/// including ordinary still images, continue through the normal raster path.
pub fn still(
    decoder: &IWICBitmapDecoder,
    budget: usize,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<WinResult<Photo>> {
    let reader = unsafe { decoder.GetMetadataQueryReader().ok()? };
    let size = screen(&reader).ok()?;
    let frame = unsafe { decoder.GetFrame(0).ok()? };
    let patch = Patch::read(&frame, size).ok()?;
    if size == (patch.w, patch.h) {
        return None;
    }
    // Falling through here could cache a tiny raw rectangle in place of
    // the full logical screen when speculative decoding is over budget.
    if (size.0 * size.1 * 4) as usize > budget {
        return Some(Err(E_OUTOFMEMORY.into()));
    }
    let bg = background(decoder, &reader).unwrap_or_default();
    Some(patch.compose(&frame, size, bg, None, cancelled))
}

impl Decoder {
    pub fn open(path: &Path, cancelled: &mut dyn FnMut() -> bool) -> Result<Self, String> {
        let mut load = || -> WinResult<Self> {
            check(cancelled)?;
            let mut file = File::open(path).map_err(|_| WINCODEC_ERR_STREAMREAD)?;
            let meta = file.metadata().map_err(|_| WINCODEC_ERR_STREAMREAD)?;
            if !meta.is_file() || meta.len() > MAX_FILE {
                return Err(WINCODEC_ERR_IMAGESIZEOUTOFRANGE.into());
            }
            let len = meta.len() as usize;
            let mut bytes = Vec::new();
            reserve(&mut bytes, len)?;
            for start in (0..len).step_by(BLOCK) {
                check(cancelled)?;
                bytes.resize((start + BLOCK).min(len), 0);
                file.read_exact(&mut bytes[start..])
                    .map_err(|_| WINCODEC_ERR_STREAMREAD)?;
            }
            Self::from_bytes(bytes, cancelled)
        };
        load().map_err(message)
    }

    fn from_bytes(bytes: Vec<u8>, cancelled: &mut dyn FnMut() -> bool) -> WinResult<Self> {
        check(cancelled)?;
        if !matches!(bytes.get(..6), Some(b"GIF87a" | b"GIF89a")) {
            return Err(WINCODEC_ERR_BADHEADER.into());
        }
        // SAFETY: the GIF codec and its in-memory stream remain on this
        // worker. The caller's COM apartment outlives the returned Decoder.
        let source: IWICBitmapDecoder = unsafe {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let stream = factory.CreateStream()?;
            stream.InitializeFromMemory(&bytes)?;
            let source: IWICBitmapDecoder =
                CoCreateInstance(&CLSID_WICGifDecoder, None, CLSCTX_INPROC_SERVER)?;
            source.Initialize(&stream, WICDecodeMetadataCacheOnDemand)?;
            source
        };
        let count = unsafe { source.GetFrameCount()? };
        if count < 2 {
            return Err(WINCODEC_ERR_FRAMEMISSING.into());
        }
        if count > MAX_FRAMES {
            return Err(WINCODEC_ERR_IMAGESIZEOUTOFRANGE.into());
        }
        check(cancelled)?;
        let reader = unsafe { source.GetMetadataQueryReader()? };
        let size = screen(&reader)?;
        let background = background(&source, &reader).unwrap_or_default();
        let repeats = repeats(&reader);
        Ok(Self {
            source,
            _encoded: bytes,
            size,
            background,
            base: Vec::new(),
            repeats,
            index: 0,
            count,
        })
    }

    pub fn next(&mut self, cancelled: &mut dyn FnMut() -> bool) -> Result<Option<Frame>, String> {
        check(cancelled).map_err(message)?;
        if self.index == self.count {
            match &mut self.repeats {
                Some(0) => return Ok(None),
                Some(n) => *n -= 1,
                None => {}
            }
            self.index = 0;
            self.base.clear();
        }
        let frame = unsafe { self.source.GetFrame(self.index) }.map_err(message)?;
        let patch = Patch::read(&frame, self.size).map_err(message)?;
        let base = Some(&mut self.base);
        let photo = patch
            .compose(&frame, self.size, self.background, base, cancelled)
            .map_err(message)?;
        self.index += 1;
        Ok(Some(Frame {
            photo,
            delay: patch.delay,
            index: self.index,
            count: self.count,
        }))
    }
}

#[cfg(test)]
mod tests;
