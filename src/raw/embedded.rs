//! Camera JPEGs in camera-written Sony ARW and Ricoh GR DNG. A miss, including
//! an unfamiliar arrangement of pages, leaves the whole-file path in charge.
use super::{MAX_INPUT, MIB, available_memory, camera_jpeg, choose, limits, oriented, supported};
use crate::decode::Photo;
use crate::detail::Delivery;
use flashraw::{FlashRaw, PreviewEncoding, PreviewInfo, PreviewKind, RawFormat};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    ops::Range,
    path::Path,
};

// One contiguous metadata read, at most three JPEG header probes, then
// one selected JPEG in at most 96 cancellable chunks. No sensor seek.
// The GR IV's last directory extends a few hundred bytes past 160 KiB.
const HEADER: usize = 164 << 10;
const PROBE: usize = 2048;
const MAX_JPEG: usize = 96 << 20;

pub(super) fn camera(
    path: &Path,
    budget: usize,
    viewport: (u32, u32),
    delivery: Option<Delivery<'_>>,
    cancelled: &mut dyn FnMut() -> bool,
) -> Option<Photo> {
    if cancelled() {
        return None;
    }
    let ext = path.extension()?;
    let format = if ext.eq_ignore_ascii_case("arw") {
        RawFormat::Arw
    } else if ext.eq_ignore_ascii_case("dng") {
        RawFormat::Dng
    } else {
        return None;
    };
    let mut file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    let available = available_memory();
    if !meta.is_file()
        || !(HEADER as u64..=MAX_INPUT).contains(&meta.len())
        || available / 4 < HEADER as u64
        || cancelled()
    {
        return None;
    }
    let mut header = vec![0; HEADER];
    file.read_exact(&mut header).ok()?;
    let index = index(&header, meta.len() as usize, format)?;
    // Every directory and every non-image TIFF value must be in the prefix.
    // Let the same parser resolve the format, body, sensor and orientation.
    // In 0.7.1 both formats give every JPEG the sensor orientation.
    let raw =
        FlashRaw::open_with(header.as_slice(), limits(available, budget != usize::MAX)).ok()?;
    // A body inferred from a maker note or another page needs the full file.
    let meta = raw.metadata();
    if raw.format() != format
        || index.camera != [meta.make.trim(), meta.model.trim()]
        || !supported(&raw)
        || cancelled()
    {
        return None;
    }
    // Sony lossless M/S describes its sensor twice: the whole strip and
    // individual JPEG tiles. None of these are viewable camera previews.
    let units = raw.units();
    if units
        .first()
        .is_some_and(|u| u.offset != index.sensor.start as u64)
        || units.iter().any(|u| {
            u.length == 0
                || u.offset < index.sensor.start as u64
                || u.offset.saturating_add(u.length) > index.sensor.end as u64
        })
    {
        return None;
    }
    let mut previews = Vec::new();
    for span in index.jpeg {
        if cancelled() {
            return None;
        }
        let mut buf = [0; PROBE];
        let n = span.len().min(PROBE);
        let bytes = if let Some(b) = header.get(span.start..span.start + n) {
            b
        } else {
            file.seek(SeekFrom::Start(span.start as u64)).ok()?;
            file.read_exact(&mut buf[..n]).ok()?;
            &buf[..n]
        };
        let (w, h) = dimensions(bytes)?;
        previews.push(PreviewInfo::new(
            span.start as u64,
            span.len() as u64,
            w,
            h,
            PreviewEncoding::Jpeg,
            raw.frame_info().orientation,
            PreviewKind::Preview,
        ));
    }
    let (pick, largest) = choose(&previews, viewport)?;
    if pick.length + HEADER as u64 > available / 4 || cancelled() {
        return None;
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(pick.length as usize).ok()?;
    file.seek(SeekFrom::Start(pick.offset)).ok()?;
    while bytes.len() < pick.length as usize {
        if cancelled() {
            return None;
        }
        let p = bytes.len();
        bytes.resize((p + MIB as usize).min(pick.length as usize), 0);
        file.read_exact(&mut bytes[p..]).ok()?;
    }
    if !bytes.starts_with(&[0xff, 0xd8, 0xff]) || !bytes.ends_with(&[0xff, 0xd9]) || cancelled() {
        return None;
    }
    let expected = Some(((pick.width, pick.height), pick.orientation.exif()));
    let mut photo = camera_jpeg(&bytes, expected, budget, viewport, delivery, cancelled).ok()?;
    photo.original = oriented(largest.width, largest.height, largest.orientation);
    Some(photo)
}

// Only baseline, eight-bit, three-component JPEG. WIC independently
// verifies the selected frame dimensions before allocating its output.
fn dimensions(b: &[u8]) -> Option<(u32, u32)> {
    if !b.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let mut b = &b[2..];
    while let [0xff, marker, hi, lo, ..] = b {
        let n = usize::from(u16::from_be_bytes([*hi, *lo]));
        let body = b.get(4..2 + n)?;
        match *marker {
            0xc0 if body.len() == 15 && body[0] == 8 && body[5] == 3 => {
                let word = |i: usize| u32::from(u16::from_be_bytes([body[i], body[i + 1]]));
                let (w, h) = (word(3), word(1));
                return (w != 0 && h != 0).then_some((w, h));
            }
            0xc4 | 0xdb | 0xdd | 0xe0..=0xef | 0xfe => b = &b[2 + n..],
            _ => return None,
        }
    }
    None
}

struct Index<'a> {
    camera: [&'a str; 2],
    sensor: Range<usize>,
    jpeg: Vec<Range<usize>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Root,
    Sensor,
    Preview,
    Auxiliary,
}

// A deliberately narrow check on the complete IFD graph, including the
// NextIFD chain. Missing a late page could silently select a smaller JPEG.
fn index(header: &[u8], size: usize, format: RawFormat) -> Option<Index<'_>> {
    let little = match header.get(..8)? {
        b"II*\0\x08\0\0\0" => true,
        b"MM\0*\0\0\0\x08" => false,
        _ => return None,
    };
    let number = |b: &[u8]| {
        let push = |n: usize, x: &u8| (n << 8) | usize::from(*x);
        if little {
            b.iter().rev().fold(0, push)
        } else {
            b.iter().fold(0, push)
        }
    };
    let sony = format == RawFormat::Arw;
    let mut pages = vec![(8, Page::Root)];
    let mut occupied = Vec::new();
    let mut jpeg = Vec::new();
    let mut camera = ["", ""];
    let mut sensor = None;
    let mut i = 0;
    while let Some(&(at, page)) = pages.get(i) {
        if i >= 8 || at < 8 || pages[..i].iter().any(|&(p, _)| p == at) {
            return None;
        }
        i += 1;
        let data = header.get(at..)?;
        let count = number(data.get(..2)?);
        if count > 128 {
            return None;
        }
        let end = 2 + count * 12;
        let entries = data.get(2..end)?.as_chunks::<12>().0;
        let next = number(data.get(end..end + 4)?);
        occupied.push(at..at + end + 4);
        let mut image = None;
        let mut length = None;
        let mut compression = None;
        let mut photo = None;
        let mut reduced = None;
        let mut orientation = None;
        let interchange = sony && matches!(page, Page::Root | Page::Preview);
        for (j, e) in entries.iter().enumerate() {
            if entries[..j].iter().any(|a| a[..2] == e[..2]) {
                return None;
            }
            let tag = number(&e[..2]);
            let kind = number(&e[2..4]);
            let n = number(&e[4..8]);
            let unit = match kind {
                1 | 2 | 6 | 7 => 1,
                3 | 8 => 2,
                4 | 9 | 11 | 13 => 4,
                5 | 10 | 12 => 8,
                _ => return None,
            };
            let len = n.checked_mul(unit)?;
            let value = if len <= 4 {
                &e[8..8 + len]
            } else {
                let pos = number(&e[8..]);
                let range = pos..pos.checked_add(len)?;
                occupied.push(range.clone());
                header.get(range)?
            };
            let scalar = || (n == 1 && matches!(kind, 3 | 4 | 13)).then(|| number(value));
            match tag {
                0x00fe => reduced = Some(scalar()?),
                0x0103 => compression = Some(scalar()?),
                0x0106 => photo = Some(scalar()?),
                0x010f | 0x0110 if page == Page::Root => {
                    if kind != 2 || n > 128 || !value.is_ascii() {
                        return None;
                    }
                    camera[tag - 0x010f] = std::str::from_utf8(value)
                        .ok()?
                        .trim_end_matches('\0')
                        .trim();
                }
                0x0112 => orientation = Some(scalar()?),
                0x0201 | 0x0202 if !interchange => return None,
                0x0111 | 0x0117 if interchange => return None,
                0x0201 | 0x0111 => image = Some(scalar()?),
                0x0202 | 0x0117 => length = Some(scalar()?),
                0x0144 | 0x0145 if page != Page::Sensor || n > 1024 => return None,
                0x014a | 0x8769 | 0x8825 if page != Page::Root => return None,
                0x014a => {
                    if kind != 4 || !matches!((sony, n), (true, 1) | (false, 2..=3)) {
                        return None;
                    }
                    for (k, ptr) in value.as_chunks::<4>().0.iter().enumerate() {
                        pages.push((
                            number(ptr),
                            if k == 0 { Page::Sensor } else { Page::Preview },
                        ));
                    }
                }
                0x8769 | 0x8825 => pages.push((scalar()?, Page::Auxiliary)),
                0xc612 if sony || page != Page::Root || kind != 1 || n != 4 => return None,
                _ => {}
            }
        }
        if next != 0 {
            if !interchange {
                return None;
            }
            pages.push((next, Page::Preview));
        }
        if page == Page::Auxiliary {
            if image.is_some() || length.is_some() || orientation.is_some() {
                return None;
            }
            continue;
        }
        if page == Page::Root && (camera.contains(&"") || !matches!(orientation, Some(1..=8))) {
            return None;
        }
        let start = image?;
        let span = start..start.checked_add(length?)?;
        if start < 8 || span.is_empty() || span.end > size {
            return None;
        }
        match (page, reduced?, compression?, photo) {
            (Page::Sensor, 0, _, Some(32803)) => sensor = Some(span),
            (Page::Sensor, 0, 7, Some(6)) if sony => sensor = Some(span),
            (Page::Root, 1, 1, Some(2)) if !sony => occupied.push(span),
            (Page::Root | Page::Preview, 1, 6 | 7, _) if interchange => jpeg.push(span),
            (Page::Preview, 1, 7, Some(6)) if !sony => jpeg.push(span),
            _ => return None,
        }
    }
    let sensor = sensor?;
    if jpeg.is_empty() || jpeg.len() > 3 {
        return None;
    }
    if jpeg.iter().any(|s| s.len() > MAX_JPEG) {
        return None;
    }
    for span in std::iter::once(&sensor).chain(&jpeg) {
        if occupied
            .iter()
            .any(|r| span.start < r.end && r.start < span.end)
        {
            return None;
        }
        occupied.push(span.clone());
    }
    Some(Index {
        camera,
        sensor,
        jpeg,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Only enough of a baseline JPEG to identify its stored dimensions.
    const JPEG: &[u8] = &[
        0xff, 0xd8, 0xff, 0xe1, 0, 4, 0, 1, 0xff, 0xc0, 0, 17, 8, 4, 56, 6, 80, 3, 1, 0x11, 0, 2,
        0x11, 1, 3, 0x11, 1, 0xff, 0xd9,
    ];

    // Single LONGs except where a camera writes text, DNGVersion, or a
    // list of SubIFDs. Keep the image payloads out of the directory buffer.
    fn directory(b: &mut [u8], at: usize, fields: &[(u16, u32)], next: u32) {
        let little = b[0] == b'I';
        let short = |v: u16| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let long = |v: u32| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let mut data = short(fields.len() as u16).to_vec();
        for &(tag, v) in fields {
            let (ty, count) = match tag {
                0x10f => (2, if little { 5 } else { 6 }),
                0x110 => (2, 9),
                0x14a if !little => (4, 3),
                0xc612 => (1, 4),
                _ => (4, 1),
            };
            data.extend(short(tag));
            data.extend(short(ty));
            data.extend(long(count));
            data.extend(long(v));
        }
        data.extend(long(next));
        b[at..at + data.len()].copy_from_slice(&data);
    }

    fn sony() -> Vec<u8> {
        let mut b = vec![0; 1600];
        b[..8].copy_from_slice(b"II*\0\x08\0\0\0");
        b[800..805].copy_from_slice(b"SONY\0");
        b[810..819].copy_from_slice(b"ILCE-7M3\0");
        let n = JPEG.len() as u32;
        directory(
            &mut b,
            8,
            &[
                (254, 1),
                (259, 6),
                (271, 800),
                (272, 810),
                (274, 6),
                (330, 180),
                (513, 1024),
                (514, n),
            ],
            360,
        );
        directory(
            &mut b,
            180,
            &[
                (254, 0),
                (256, 6048),
                (257, 4024),
                (258, 14),
                (259, 32767),
                (262, 32803),
                (273, 2000),
                (277, 1),
                (279, 6048 * 4024),
            ],
            0,
        );
        directory(
            &mut b,
            360,
            &[(254, 1), (259, 6), (274, 1), (513, 1200), (514, n)],
            0,
        );
        for p in [1024, 1200] {
            b[p..p + JPEG.len()].copy_from_slice(JPEG);
        }
        b
    }

    #[test]
    fn sony_prefix_agrees_with_flashraw_on_orientation_and_preview_ranges() {
        let data = sony();
        let header = &data[..900];
        let prefix = FlashRaw::open_with(header, Default::default()).unwrap();
        let full = FlashRaw::open_with(data.as_slice(), Default::default()).unwrap();
        let spans = index(header, 25_000_000, RawFormat::Arw).unwrap();
        assert_eq!(prefix.format(), RawFormat::Arw);
        assert_eq!(spans.camera, ["SONY", "ILCE-7M3"]);
        assert_eq!(prefix.frame_info().orientation.exif(), 6);
        assert_eq!(spans.jpeg.len(), 2);
        assert_eq!(spans.jpeg.len(), full.previews().len());
        for (span, p) in spans.jpeg.iter().zip(full.previews()) {
            assert_eq!(span.start as u64, p.offset);
            assert_eq!(span.len() as u64, p.length);
            assert_eq!(p.orientation, prefix.frame_info().orientation);
            assert_eq!(dimensions(&data[span.clone()]), Some((p.width, p.height)));
        }
    }

    #[test]
    fn big_endian_gr_ii_keeps_both_jpegs_after_the_sensor() {
        let mut b = vec![0; 800];
        b[..8].copy_from_slice(b"MM\0*\0\0\0\x08");
        b[730..736].copy_from_slice(b"RICOH\0");
        b[740..749].copy_from_slice(b"GR II  \0\0");
        directory(
            &mut b,
            8,
            &[
                (254, 1),
                (259, 1),
                (262, 2),
                (271, 730),
                (272, 740),
                (273, 900),
                (274, 8),
                (279, 100),
                (330, 700),
                (50706, 0x01010000),
            ],
            0,
        );
        for (k, pos) in [180_u32, 360, 480].into_iter().enumerate() {
            b[700 + k * 4..704 + k * 4].copy_from_slice(&pos.to_be_bytes());
            let (small, color, off) = [(0, 32803, 1000), (1, 6, 1200), (1, 6, 1400)][k];
            directory(
                &mut b,
                pos as usize,
                &[(254, small), (259, 7), (262, color), (273, off), (279, 200)],
                0,
            );
        }
        let out = index(&b, 1600, RawFormat::Dng).unwrap();
        assert_eq!(out.camera, ["RICOH", "GR II"]);
        assert_eq!(out.sensor, 1000..1200);
        assert_eq!(out.jpeg, [1200..1400, 1400..1600]);
        assert!(index(&b, 1599, RawFormat::Dng).is_none());
        assert!(index(&b, 1600, RawFormat::Arw).is_none());
        assert!(index(&b[..711], 1600, RawFormat::Dng).is_none());
    }

    #[test]
    fn reject_ambiguous_ranges_and_incomplete_chains() {
        let data = sony();
        for end in 0..819 {
            assert!(index(&data[..end], 25_000_000, RawFormat::Arw).is_none());
        }
        // First JPEG points into the sensor, another JPEG, a directory,
        // or past EOF. Last case cycles through NextIFD.
        for (at, v) in [
            (90, 2000u32),
            (90, 1201),
            (90, 180),
            (90, u32::MAX),
            (106, 8),
        ] {
            let mut b = data.clone();
            b[at..at + 4].copy_from_slice(&v.to_le_bytes());
            assert!(index(&b, 25_000_000, RawFormat::Arw).is_none());
        }
    }

    #[test]
    fn probe_rejects_lossless_sensor_jpegs_and_short_or_broken_segments() {
        assert_eq!(dimensions(JPEG), Some((1616, 1080)));
        for end in 0..JPEG.len() - 2 {
            assert!(dimensions(&JPEG[..end]).is_none());
        }
        for (i, v) in [(5, 1), (9, 0xc3), (11, 16), (12, 14), (17, 1)] {
            let mut b = JPEG.to_vec();
            b[i] = v;
            assert!(dimensions(&b).is_none());
        }
    }
}
