//! Small, original in-memory DNG. No fixture downloads or system codecs.
use super::*;

fn dng(make: &[u8; 6]) -> Vec<u8> {
    // 96 x 64 RGGB sites, packed as two JPEG components. With predictor 1,
    // zero differences start at 2048. Raise both components by 1024 at row 32.
    let mut jpeg = vec![0xff, 0xd8, 0xff, 0xc4, 0, 21, 0, 1, 1];
    jpeg.extend([0; 14]);
    jpeg.extend([0, 11]); // DC Huffman codes: 0 = no change, 10 = 11 extra bits.
    jpeg.extend([
        0xff, 0xc3, 0, 14, 12, 0, 64, 0, 48, 2, 1, 0x11, 0, 2, 0x11, 0,
    ]);
    jpeg.extend([0xff, 0xda, 0, 10, 2, 1, 0, 2, 0, 1, 0, 0]);
    let scan = jpeg.len();
    // Two 13-bit codes (10 + 10000000000) replace two one-bit zero codes.
    jpeg.resize(scan + 96 * 64 / 8 + 3, 0);
    let step = scan + 96 * 32 / 8;
    jpeg[step..step + 2].copy_from_slice(&[0xa0, 0x05]);
    jpeg.extend([0xff, 0xd9]);

    let mut buf = b"II*\0\0\0\0\0".to_vec();
    let make_offset = buf.len() as u32;
    buf.extend(make);
    let model = buf.len() as u32;
    buf.extend(b"RICOH GR III\0\0");
    let matrix = buf.len() as u32;
    // Nine signed rationals for the identity matrix, then a neutral white.
    for n in [1_i32, 0, 0, 0, 1, 0, 0, 0, 1, 1, 1, 1] {
        buf.extend(n.to_le_bytes());
        buf.extend(1_i32.to_le_bytes());
    }
    let neutral = matrix + 9 * 8;
    let pair = |x: u32, y: u32| x | (y << 16);
    // One TIFF IFD. Each entry is (tag, type, count, inline value or offset).
    let entries = [
        (254_u16, 4_u16, 1_u32, 0_u32),
        (256, 4, 1, 96),
        (257, 4, 1, 64),
        (258, 3, 1, 12),
        (259, 3, 1, 7),     // Lossless JPEG
        (262, 3, 1, 32803), // CFA
        (271, 2, 6, make_offset),
        (272, 2, 13, model),
        (273, 4, 1, 0), // Strip follows the directory.
        (274, 3, 1, 6), // Rotate clockwise.
        (277, 3, 1, 1),
        (278, 4, 1, 64),
        (279, 4, 1, jpeg.len() as u32),
        (33421, 3, 2, pair(2, 2)),
        (33422, 1, 4, u32::from_le_bytes([0, 1, 1, 2])),
        (50706, 1, 4, u32::from_le_bytes([1, 4, 0, 0])),
        (50708, 2, 13, model),
        (50717, 4, 1, 4095),
        (50719, 3, 2, pair(8, 8)),
        (50720, 3, 2, pair(80, 48)),
        (50721, 10, 9, matrix),
        (50728, 5, 3, neutral),
        (50778, 3, 1, 21), // D65
    ];
    let ifd = buf.len() as u32;
    let strip = ifd + 6 + 12 * entries.len() as u32;
    buf[4..8].copy_from_slice(&ifd.to_le_bytes());
    buf.extend((entries.len() as u16).to_le_bytes());
    for (tag, kind, count, value) in entries {
        let value = if tag == 273 { strip } else { value };
        buf.extend(tag.to_le_bytes());
        buf.extend(kind.to_le_bytes());
        buf.extend(count.to_le_bytes());
        buf.extend(value.to_le_bytes());
    }
    buf.extend(0_u32.to_le_bytes());
    buf.extend(jpeg);
    buf
}

#[test]
fn develop_crops_and_rotates_the_sensor_at_both_resolutions() {
    let bytes = dng(b"RICOH\0");
    let limits = Limits::default();
    let raw = FlashRaw::open_with(&bytes, limits).unwrap();
    let token = CancelToken::new();
    assert!(raw.previews().is_empty());
    for (viewport, size) in [((0, 0), (48, 80)), ((16, 16), (24, 40))] {
        let photo = develop(&raw, usize::MAX, viewport, limits, &token, None).unwrap();
        assert_eq!(photo.source, Source::Sensor);
        assert_eq!(photo.original, (48, 80));
        assert_eq!((photo.width, photo.height), size);
        assert_eq!(photo.is_preview(), size != photo.original);
        assert_eq!(
            photo.pixels.len(),
            (4 * photo.width * photo.height) as usize
        );
        assert!(photo.pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        // Orientation 6 moves the brighter bottom half to the left.
        let width = photo.width as usize;
        let mid = (photo.height / 2) as usize * width;
        let green = |x| photo.pixels[4 * (mid + x) + 1];
        assert!(green(width / 4) > green(3 * width / 4));
    }
    assert_eq!(
        camera(&raw, usize::MAX, (0, 0), None, &mut || false).err(),
        Some(no_preview())
    );
}

#[test]
fn odd_crop_preserves_the_last_row_and_column() {
    let mut bytes = dng(b"RICOH\0");
    let pair = [80, 0, 48, 0];
    let i = bytes.windows(4).position(|p| p == pair).unwrap();
    bytes[i..i + 4].copy_from_slice(&[79, 0, 47, 0]);
    let limits = Limits::default();
    let raw = FlashRaw::open_with(&bytes, limits).unwrap();
    let photo = develop(
        &raw,
        usize::MAX,
        (16, 16),
        limits,
        &CancelToken::new(),
        None,
    )
    .unwrap();
    assert_eq!(photo.original, (47, 79));
    assert_eq!((photo.width, photo.height), photo.original);
}

#[test]
fn speculative_limit_applies_to_full_sensor_reads_only() {
    for ext in ["RAF", "arw", "Dng"] {
        let file = Path::new("photo").with_extension(ext);
        assert!(may_prefetch(&file, Mode::Develop, READ_AHEAD));
        assert!(!may_prefetch(&file, Mode::Develop, READ_AHEAD + 1));
        assert!(may_prefetch(&file, Mode::Camera, READ_AHEAD + 1));
    }
    assert!(may_prefetch(
        Path::new("file.tif"),
        Mode::Develop,
        MAX_INPUT
    ));
}

#[test]
fn prefetch_obeys_budget_and_cancellation() {
    let bytes = dng(b"RICOH\0");
    let limits = Limits::default();
    let raw = FlashRaw::open_with(&bytes, limits).unwrap();
    let token = CancelToken::new();
    let half = |budget| develop(&raw, budget, (16, 16), limits, &token, None);
    let required = 24 * 40 * 4;
    assert!(half(required).is_ok());
    assert_eq!(half(required - 1).err(), Some(memory()));
    assert_eq!(
        develop(&raw, 48 * 80 * 4, (0, 0), limits, &token, None).err(),
        Some(memory())
    );
    token.cancel();
    assert!(half(required).is_err());
}

#[test]
fn reject_truncated_sensor_data_and_unverified_cameras() {
    let decode = |bytes: &[u8]| {
        let limits = Limits::default();
        let raw = FlashRaw::open_with(bytes, limits).map_err(|_| damaged())?;
        develop(&raw, usize::MAX, (0, 0), limits, &CancelToken::new(), None)
    };
    let mut short = dng(b"RICOH\0");
    short.truncate(short.len() - 256);
    assert_eq!(decode(&short).err(), Some(damaged()));
    assert_eq!(decode(&dng(b"OTHER\0")).err(), Some(unsupported()));
}

#[test]
#[ignore = "Set NOIR_RAW_CHECK to a semicolon-separated list of supported camera files"]
fn sensor_crops_match_full_development() {
    use std::time::Instant;
    let list = std::env::var_os("NOIR_RAW_CHECK").expect("specify NOIR_RAW_CHECK");
    let mut verified = 0;
    for (i, path) in std::env::split_paths(&list).enumerate() {
        let data = read(&path, false, &mut || false).unwrap();
        let limits = limits(available_memory(), false);
        let raw = FlashRaw::open_with(&data, limits).unwrap();
        let token = CancelToken::new();
        let options = options(&raw, false, limits, &token, false);
        let start = Instant::now();
        let full = develop(&raw, usize::MAX, (0, 0), limits, &token, None).unwrap();
        let ms = start.elapsed().as_millis();
        let (w, h) = full.original;
        let mut times = Vec::new();
        for rect @ (x, y, width, height) in [
            ((w - 1714) / 2, (h - 1171) / 2, 1714, 1171),
            (0, 0, 751, 681),
            (w - 737, h - 611, 737, 611),
            (w / 5 + 1, h / 3, 819, 812),
        ] {
            let start = Instant::now();
            let Some(part) = region::develop(&raw, &options, rect) else {
                assert!(times.is_empty(), "partial applicability for sample {i}");
                break;
            };
            times.push(start.elapsed().as_millis());
            assert_eq!((part.width, part.height), (width, height));
            for (j, row) in part.pixels.chunks_exact(width as usize * 4).enumerate() {
                let at = ((j + y as usize) * w as usize + x as usize) * 4;
                if let Some(k) = row.iter().zip(&full.pixels[at..]).position(|(a, b)| a != b) {
                    panic!("crop mismatch in sample {i} rect {rect:?}, row {j}, byte {k}");
                }
            }
            verified += 1;
        }
        println!("sample {i} {w}x{h} full {ms} ms, exact crops (ms) {times:?}");
    }
    assert!(
        verified > 0,
        "none of the samples qualified for region decoding"
    );
}

#[test]
#[ignore = "Set NOIR_RAW_CHECK to ARW/DNG files to compare both camera preview readers"]
fn camera_fast_path_matches_whole_file() {
    use std::time::Instant;
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
    let list = std::env::var_os("NOIR_RAW_CHECK").expect("specify NOIR_RAW_CHECK");
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap() };
    let mut verified = 0;
    let mut total = 0;
    for (i, path) in std::env::split_paths(&list).enumerate() {
        if !path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("arw") || s.eq_ignore_ascii_case("dng"))
        {
            continue;
        }
        for viewport in [(1650, 1107), (0, 0)] {
            total += 1;
            let start = Instant::now();
            let Some(fast) = embedded::camera(&path, usize::MAX, viewport, None, &mut || false)
            else {
                println!("sample {i} {viewport:?} fallback");
                continue;
            };
            let fast_ms = start.elapsed().as_millis();
            let start = Instant::now();
            let data = read(&path, false, &mut || false).unwrap();
            let raw = FlashRaw::open_with(&data, limits(available_memory(), false)).unwrap();
            let reference = camera(&raw, usize::MAX, viewport, None, &mut || false).unwrap();
            let full_ms = start.elapsed().as_millis();
            assert_eq!(fast.source, Source::Camera);
            assert_eq!(fast.original, reference.original);
            assert_eq!(
                (fast.width, fast.height),
                (reference.width, reference.height)
            );
            assert!(
                fast.pixels == reference.pixels,
                "different pixels for sample {i}"
            );
            println!(
                "sample {i} {viewport:?} exact {}×{}, seek {fast_ms} ms, whole {full_ms} ms",
                fast.width, fast.height
            );
            verified += 1;
        }
    }
    unsafe { CoUninitialize() };
    println!(
        "byte-exact {verified}/{total}, fallbacks {}",
        total - verified
    );
    assert!(verified > 0);
}
