//! On-demand information for the photo overlay. Read only the main IFD and
//! its Exif directory. Never walk GPS, maker notes, other pages or thumbnails.
use std::{
    fs::File,
    io::{BufReader, Read, Seek},
    path::Path,
};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Info {
    pub size: String,
    pub camera: String,
    pub lens: String,
    pub settings: String,
    pub taken: String,
}

/// For a background worker only. Missing or damaged Exif is not a file error.
pub fn read(path: &Path) -> Option<Info> {
    let file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    meta.is_file().then(|| describe(file, meta.len()))
}

/// WIC has identified a PNG but does not expose its eXIf orientation. Stay
/// before IDAT on the decode path and inspect a single SHORT in IFD0.
pub fn png_orientation(path: &Path) -> Option<u32> {
    png_header(File::open(path).ok()?)
}

fn png_header(file: impl Read + Seek) -> Option<u32> {
    let mut input = Reader::new(file, u64::MAX);
    if &input.bytes::<8>(0)? != PNG {
        return None;
    }
    input.chunks(Chunks::Png)?;
    input.end = input.end.min(input.base + 65_536);
    Exif::root(input)?.orientation()
}

#[cfg(test)]
pub fn ifd_orientation(data: &[u8]) -> Option<u32> {
    let input = Reader::new(std::io::Cursor::new(data), data.len() as u64);
    Exif::root(input)?.orientation()
}

fn describe(file: impl Read + Seek, len: u64) -> Info {
    let mut info = Info {
        size: size(len),
        ..Info::default()
    };
    if let Some(mut exif) = Exif::open(file, len) {
        info.camera = camera(&exif.text(0x010f), &exif.text(0x0110));
        info.lens = exif.text(0xa434);
        info.settings = exif.settings();
        // DateTime often records an edit. Never present it as capture time.
        info.taken = date(&exif.text(0x9003)).unwrap_or_default();
    }
    info
}

fn size(bytes: u64) -> String {
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut n = bytes as f64 / 1000.;
    let mut unit = "kB";
    for next in ["MB", "GB", "TB", "PB", "EB"] {
        if n < 999.95 {
            break;
        }
        n /= 1000.;
        unit = next;
    }
    format!("{n:.1} {unit}")
}

fn camera(make: &str, model: &str) -> String {
    // "RICOH IMAGING COMPANY, LTD." and "RICOH GR III" already overlap.
    match (
        make.split_whitespace().next(),
        model.split_whitespace().next(),
    ) {
        (None, _) => model.into(),
        (_, None) => make.into(),
        (Some(a), Some(b)) if a.eq_ignore_ascii_case(b) => model.into(),
        _ => format!("{make} {model}"),
    }
}

fn date(s: &str) -> Option<String> {
    // Accept only the camera's original wall clock, with no time zone guess.
    if s.len() != 19 || s.as_bytes()[10] != b' ' || s.matches(':').count() != 4 {
        return None;
    }
    let mut parts = s.split([':', ' ']);
    let mut part = |len| {
        let p = parts.next()?;
        (p.len() == len && p.bytes().all(|c| c.is_ascii_digit())).then(|| p.parse::<u16>().ok())?
    };
    let (y, m, d) = (part(4)?, part(2)?, part(2)?);
    let (h, min, sec) = (part(2)?, part(2)?, part(2)?);
    let end = match m {
        2 => 28 + u16::from(y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)),
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    (y > 0 && (1..=end).contains(&d) && h < 24 && min < 60 && sec < 60)
        .then(|| format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{sec:02}"))
}

// Limit both I/O and iterations even on sparse files with adversarial offsets.
// Each request fits a 1 KiB buffer except at most two 3 KiB directory reads.
const REQUESTS: u8 = 160;
const ENTRIES: usize = 256;
const PNG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

#[derive(PartialEq)]
enum Chunks {
    Png,
    WebP,
}

struct Reader<R> {
    input: BufReader<R>,
    pos: u64,
    base: u64,
    end: u64,
    left: u8,
}

impl<R: Read + Seek> Reader<R> {
    fn new(file: R, len: u64) -> Self {
        Self {
            input: BufReader::with_capacity(1024, file),
            pos: 0,
            base: 0,
            end: len.min(i64::MAX as u64),
            left: REQUESTS,
        }
    }

    fn read_at(&mut self, offset: u64, dest: &mut [u8]) -> Option<()> {
        let at = self.base.checked_add(offset)?;
        let end = at.checked_add(dest.len() as u64)?;
        if end > self.end || self.left == 0 {
            return None;
        }
        self.left -= 1;
        let delta = at as i64 - self.pos as i64;
        if self.input.seek_relative(delta).is_err() || self.input.read_exact(dest).is_err() {
            // The file may have changed. The cursor is no longer reliable.
            self.left = 0;
            return None;
        }
        self.pos = end;
        Some(())
    }

    fn bytes<const N: usize>(&mut self, offset: u64) -> Option<[u8; N]> {
        let mut b = [0; N];
        self.read_at(offset, &mut b)?;
        Some(b)
    }

    fn narrow(&mut self, offset: u64, len: u64) -> Option<()> {
        let base = self.base.checked_add(offset)?;
        let end = base.checked_add(len)?;
        if end > self.end {
            return None;
        }
        self.base = base;
        self.end = end;
        Some(())
    }

    // Narrow all subsequent offsets to the Exif payload, never the following
    // image data. A TIFF, ARW or DNG uses the whole file as its address space.
    fn locate(&mut self) -> Option<()> {
        let h = self.bytes::<16>(0)?;
        if matches!(&h[..4], b"II*\0" | b"MM\0*") {
            return Some(());
        }
        if &h == b"FUJIFILMCCD-RAW " {
            let (offset, len) = crate::raf::preview_span(&self.bytes::<92>(0)?, self.end)?;
            self.narrow(offset, len)?;
            if self.bytes::<2>(0)? != [0xff, 0xd8] {
                return None;
            }
            return self.jpeg();
        }
        if h.starts_with(&[0xff, 0xd8]) {
            self.jpeg()
        } else if h.starts_with(b"RIFF") && &h[8..12] == b"WEBP" {
            self.narrow(
                0,
                u64::from(u32::from_le_bytes(h[4..8].try_into().ok()?)) + 8,
            )?;
            self.chunks(Chunks::WebP)
        } else if h.starts_with(PNG) {
            self.chunks(Chunks::Png)
        } else {
            None
        }
    }

    fn jpeg(&mut self) -> Option<()> {
        let mut at = 2;
        loop {
            let [0xff, marker, a, b] = self.bytes(at)? else {
                return None;
            };
            match marker {
                0x00 | 0xd8..=0xda => return None, // stop before entropy data
                0xff => at += 1,                   // fill byte
                0x01 | 0xd0..=0xd7 => at += 2,
                _ => {
                    let n = u64::from(u16::from_be_bytes([a, b]));
                    if n < 2 || at + 2 + n > self.end - self.base {
                        return None;
                    }
                    if marker == 0xe1 && n >= 8 && &self.bytes::<6>(at + 4)? == b"Exif\0\0" {
                        return self.narrow(at + 10, n - 8);
                    }
                    at += 2 + n;
                }
            }
        }
    }

    fn chunks(&mut self, kind: Chunks) -> Option<()> {
        let webp = kind == Chunks::WebP;
        let mut at = if webp { 12 } else { 8 };
        for _ in 0..128 {
            let start = at + 8;
            let h = self.bytes::<8>(at)?;
            let (len, found) = if webp {
                (
                    u32::from_le_bytes(h[4..].try_into().ok()?),
                    &h[..4] == b"EXIF",
                )
            } else {
                // PNG 3 §5.6 puts eXIf before IDAT. Don't walk every
                // compressed data chunk just to find no metadata.
                if matches!(&h[4..], b"IDAT" | b"IEND") || h[0] >= 128 {
                    return None;
                }
                (
                    u32::from_be_bytes(h[..4].try_into().ok()?),
                    &h[4..] == b"eXIf",
                )
            };
            let end = start + u64::from(len);
            at = end + if webp { u64::from(len & 1) } else { 4 };
            if at > self.end {
                return None;
            }
            if found {
                self.narrow(start, u64::from(len))?;
                // Some WebP writers include JPEG's six-byte Exif identifier.
                if webp && &self.bytes::<6>(0)? == b"Exif\0\0" {
                    self.base += 6;
                }
                return Some(());
            }
        }
        None
    }
}

struct Exif<R> {
    input: Reader<R>,
    little: bool,
    entries: Vec<[u8; 12]>,
}

impl<R: Read + Seek> Exif<R> {
    fn open(file: R, len: u64) -> Option<Self> {
        let mut input = Reader::new(file, len);
        input.locate()?;
        let mut exif = Self::root(input)?;
        // Exactly one optional Exif pointer, never a chain of directories.
        if let Some((4 | 13, 1, ptr)) = exif.tag(0x8769) {
            let _ = exif.directory(exif.long(ptr));
        }
        Some(exif)
    }

    fn root(mut input: Reader<R>) -> Option<Self> {
        let little = match &input.bytes::<4>(0)? {
            b"II*\0" => true,
            b"MM\0*" => false,
            _ => return None,
        };
        let mut exif = Self {
            input,
            little,
            entries: Vec::new(),
        };
        let offset = exif.input.bytes(4)?;
        exif.directory(exif.long(offset))?;
        Some(exif)
    }

    fn orientation(&self) -> Option<u32> {
        let (3, 1, value) = self.tag(0x0112)? else {
            return None;
        };
        let n = self.short(&value);
        (1..=8).contains(&n).then_some(n.into())
    }

    fn short(&self, b: &[u8]) -> u16 {
        let pair = [b[0], b[1]];
        if self.little {
            u16::from_le_bytes(pair)
        } else {
            u16::from_be_bytes(pair)
        }
    }

    fn long(&self, b: [u8; 4]) -> u32 {
        if self.little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        }
    }

    fn directory(&mut self, at: u32) -> Option<()> {
        if at < 8 {
            return None;
        }
        let count = self.input.bytes::<2>(at.into())?;
        let n = usize::from(self.short(&count)).min(ENTRIES);
        let mut entries = [[0; 12]; ENTRIES];
        self.input
            .read_at(u64::from(at) + 2, entries[..n].as_flattened_mut())?;
        self.entries.extend_from_slice(&entries[..n]);
        Some(())
    }

    fn tag(&self, id: u16) -> Option<(u16, u32, [u8; 4])> {
        let e = self.entries.iter().find(|e| self.short(&e[..2]) == id)?;
        Some((
            self.short(&e[2..4]),
            self.long(e[4..8].try_into().ok()?),
            e[8..].try_into().ok()?,
        ))
    }

    fn integer(&self, id: u16) -> Option<u32> {
        match self.tag(id)? {
            (3, 1, b) => Some(self.short(&b).into()),
            (4, 1, b) => Some(self.long(b)),
            _ => None,
        }
    }

    fn ratio(&mut self, id: u16) -> Option<f64> {
        let (kind @ (5 | 10), 1, ptr) = self.tag(id)? else {
            return None;
        };
        let offset = self.long(ptr);
        if offset < 8 {
            return None;
        }
        let data = self.input.bytes::<8>(offset.into())?;
        let number = |b| {
            let v = self.long(b);
            if kind == 10 {
                f64::from(v as i32)
            } else {
                f64::from(v)
            }
        };
        let n = number(data[..4].try_into().ok()?);
        let d = number(data[4..].try_into().ok()?);
        if d == 0. { None } else { Some(n / d) }
    }

    fn text(&mut self, id: u16) -> String {
        let Some((2 | 129, n @ 1..=256, value)) = self.tag(id) else {
            return String::new();
        };
        let mut buf = [0; 256];
        let bytes = if n <= 4 {
            &value[..n as usize]
        } else {
            let data = &mut buf[..n as usize];
            let offset = self.long(value);
            if offset < 8 || self.input.read_at(offset.into(), data).is_none() {
                return String::new();
            }
            data
        };
        let first = bytes.split(|&b| b == 0).next().unwrap_or_default();
        let mut out = String::with_capacity(first.len());
        let mut space = false;
        for c in std::str::from_utf8(first).unwrap_or_default().chars() {
            if c.is_whitespace() {
                space = !out.is_empty();
            } else if !c.is_control()
                && !matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
            {
                if space {
                    out.push(' ');
                    space = false;
                }
                out.push(c);
            }
        }
        // Cameras without an electronic lens often leave a row of hyphens.
        if !out
            .chars()
            .any(|c| !c.is_ascii() || c.is_ascii_alphanumeric())
            || ["unknown", "none", "n/a"]
                .iter()
                .any(|s| out.eq_ignore_ascii_case(s))
        {
            out.clear();
        }
        out
    }

    fn settings(&mut self) -> String {
        let mut parts = Vec::with_capacity(5);
        let decimal = |v| {
            format!("{v:.2}")
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_owned()
        };
        if let Some(mm) = self.ratio(0x920a).filter(|v| (0.01..=100_000.).contains(v)) {
            parts.push(format!("{} mm", decimal(mm)));
        }
        if let Some(f) = self.ratio(0x829d).filter(|v| (0.1..=1000.).contains(v)) {
            parts.push(format!("ƒ/{}", decimal(f)));
        }
        if let Some(s) = self.ratio(0x829a).filter(|v| (1e-7..=86_400.).contains(v)) {
            let rate = s.recip();
            if rate >= 2. && (s < 0.1 || (rate - rate.round()).abs() < 0.01) {
                parts.push(format!("1/{rate:.0} s"));
            } else {
                parts.push(format!("{} s", decimal(s)));
            }
        }
        // 0xffff signals a sensitivity too high for the original SHORT tag.
        if let Some(iso) = self
            .integer(0x8827)
            .filter(|&v| v != 0 && v != 0xffff)
            .or_else(|| {
                [0x8833, 0x8832, 0x8831]
                    .into_iter()
                    .find_map(|id| self.integer(id).filter(|&v| v != 0))
            })
            .filter(|&v| v <= 10_000_000)
        {
            parts.push(format!("ISO {iso}"));
        }
        if let Some(ev) = self
            .ratio(0x9204)
            .filter(|v| (0.05..=32.).contains(&v.abs()))
        {
            let sign = if ev < 0. { "−" } else { "+" };
            parts.push(format!("{sign}{:.1} EV", ev.abs()));
        }
        parts.join("  ·  ")
    }
}

#[cfg(test)]
mod tests;
