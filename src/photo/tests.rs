use super::*;
use std::io::Cursor;

fn info(data: &[u8]) -> Info {
    describe(Cursor::new(data), data.len() as u64)
}

// IFD0 holds the camera model and a pointer to the Exif directory at 50.
// Numeric entry values are already in the chosen byte order.
fn tiff(little: bool, fields: &[(u16, u16, &[u8])]) -> Vec<u8> {
    let short = if little {
        u16::to_le_bytes
    } else {
        u16::to_be_bytes
    };
    let long = if little {
        u32::to_le_bytes
    } else {
        u32::to_be_bytes
    };
    let mut b = if little { b"II*\0" } else { b"MM\0*" }.to_vec();
    b.extend(long(8));
    b.extend(short(3));
    let mut payload = Vec::new();
    for (tag, kind, value) in [
        (0x010f, 2, b"SONY"),
        (0x0110, 2, b"RX1\0"),
        (0x8769, 4, &long(50)),
    ] {
        b.extend(short(tag));
        b.extend(short(kind));
        b.extend(long(if kind == 4 { 1 } else { 4 }));
        b.extend(value);
    }
    b.extend(long(0));
    assert_eq!(b.len(), 50);
    b.extend(short(fields.len() as u16));
    let start = b.len() + 12 * fields.len() + 4;
    for &(tag, kind, bytes) in fields {
        let stride = match kind {
            3 => 2,
            4 => 4,
            5 | 10 => 8,
            _ => 1,
        };
        b.extend(short(tag));
        b.extend(short(kind));
        b.extend(long((bytes.len() / stride) as u32));
        if bytes.len() > 4 {
            b.extend(long((start + payload.len()) as u32));
            payload.extend_from_slice(bytes);
        } else {
            b.extend(bytes);
            b.resize(b.len() + 4 - bytes.len(), 0);
        }
    }
    b.extend(long(0));
    b.extend(payload);
    b
}

fn sample(little: bool) -> Vec<u8> {
    let long = if little {
        i32::to_le_bytes
    } else {
        i32::to_be_bytes
    };
    let ratio = |a, b| [long(a), long(b)].concat();
    tiff(
        little,
        &[
            (0x829a, 5, &ratio(4, 1000)),
            (0x829d, 5, &ratio(28, 10)),
            (0x8827, 3, if little { b"\x90\x01" } else { b"\x01\x90" }),
            (0x9003, 2, b"2024:02:29 23:10:09\0"),
            (0x9204, 10, &ratio(-1, 3)),
            (0x920a, 5, &ratio(35, 1)),
            (0xa434, 129, "镜头  35mm  ƒ/2\0".as_bytes()),
        ],
    )
}

fn jpeg(data: &[u8]) -> Vec<u8> {
    // Skip APP0, a non-Exif APP1, and a marker fill byte.
    let mut b = b"\xff\xd8\xff\xe0\0\x06JFIF\xff\xe1\0\x08Ignore\xff\xff\xe1".to_vec();
    b.extend((data.len() as u16 + 8).to_be_bytes());
    b.extend(b"Exif\0\0");
    b.extend(data);
    b.extend(b"\xff\xda");
    b
}

#[test]
fn camera_settings_in_both_byte_orders() {
    for little in [true, false] {
        let tiff = sample(little);
        for photo in [info(&tiff), info(&jpeg(&tiff))] {
            assert_eq!(photo.camera, "SONY RX1");
            assert_eq!(photo.lens, "镜头 35mm ƒ/2");
            assert_eq!(photo.taken, "2024-02-29 23:10:09");
            assert_eq!(
                photo.settings,
                "35 mm  ·  ƒ/2.8  ·  1/250 s  ·  ISO 400  ·  −0.3 EV"
            );
        }
    }
}

#[test]
fn raf_reads_only_the_declared_camera_jpeg() {
    let tiff = sample(true);
    let jpeg = jpeg(&tiff);
    let mut raf = vec![0; 108];
    raf[..16].copy_from_slice(b"FUJIFILMCCD-RAW ");
    raf[84..88].copy_from_slice(&108u32.to_be_bytes());
    raf[88..92].copy_from_slice(&(jpeg.len() as u32).to_be_bytes());
    raf.extend(&jpeg);
    assert_eq!(info(&raf).settings, info(&tiff).settings);
    assert_eq!(info(&raf).size, size(raf.len() as u64));
    raf[88..92].copy_from_slice(&(jpeg.len() as u32 - 3).to_be_bytes());
    assert!(info(&raf).camera.is_empty());
    raf[88..92].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(info(&raf).camera.is_empty());
    raf[88..92].copy_from_slice(&(jpeg.len() as u32).to_be_bytes());
    raf[108..110].copy_from_slice(b"II");
    assert!(info(&raf).camera.is_empty());
    raf[108..].copy_from_slice(&jpeg);
    raf[84..88].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(info(&raf).camera.is_empty());
}

#[test]
fn png_orientation_is_one_short_in_the_header_only() {
    let tiff = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0";
    let orientation = |data: &[u8]| png_header(Cursor::new(data));
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x03testabc....".to_vec();
    png.extend((tiff.len() as u32).to_be_bytes());
    png.extend(b"eXIf");
    png.extend(tiff);
    png.extend(b"....");
    assert_eq!(orientation(&png), Some(6));
    png[12..16].copy_from_slice(b"IDAT");
    assert_eq!(orientation(&png), None);
    png[12..16].copy_from_slice(b"tEXt");
    png[0] = 0x42;
    assert_eq!(orientation(&png), None);
    let mut wrong = *tiff;
    wrong[12] = 4; // LONG
    assert_eq!(ifd_orientation(&wrong), None);
    let nested = self::tiff(true, &[(0x0112, 3, &6u16.to_le_bytes())]);
    assert_eq!(ifd_orientation(&nested), None);
}

#[test]
fn png_and_webp_skip_other_chunks_and_respect_bounds() {
    let tiff = sample(true);
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x03tEXtabc....".to_vec();
    png.extend((tiff.len() as u32).to_be_bytes());
    png.extend(b"eXIf");
    png.extend(&tiff);
    png.extend(b"....");
    assert_eq!(info(&png).settings, info(&tiff).settings);
    png[12..16].copy_from_slice(b"IDAT");
    assert!(info(&png).settings.is_empty());
    png[12..16].copy_from_slice(b"tEXt");
    png.pop();
    assert!(info(&png).camera.is_empty());
    for prefix in [b"Exif\0\0".as_slice(), b""] {
        let mut webp = b"RIFF....WEBPVP8L\x03\0\0\0abc\0EXIF".to_vec();
        webp.extend(((tiff.len() + prefix.len()) as u32).to_le_bytes());
        webp.extend(prefix);
        webp.extend(&tiff);
        webp.push(0);
        webp.truncate(webp.len() & !1);
        let n = (webp.len() - 8) as u32;
        webp[4..8].copy_from_slice(&n.to_le_bytes());
        assert_eq!(info(&webp).lens, info(&tiff).lens);
        webp[4..8].copy_from_slice(&(n - 1).to_le_bytes());
        assert!(info(&webp).camera.is_empty());
    }
}

#[test]
fn invalid_and_private_fields_never_reach_the_overlay() {
    let tiff = tiff(
        true,
        &[
            (0x0132, 2, b"2000:01:01 00:00:00\0"),
            (0x829a, 5, b"\x01\0\0\0\0\0\0\0"),
            (0x829d, 5, b"\0\0\0\0\x01\0\0\0"),
            (0x8825, 4, &8_u32.to_le_bytes()),
            (0x9003, 2, b"2023:02:29 12:00:00\0"),
            (0x9204, 10, b"\0\0\0\0\x01\0\0\0"),
            (0xa430, 2, b"Owner\0"),
            (0xa431, 2, b"Serial\0"),
            (
                0xa434,
                2,
                "  FE\t50\nmm\u{202e} \u{2066}F\u{1b}2\0Private".as_bytes(),
            ),
            (0xa435, 2, b"Lens serial\0"),
        ],
    );
    assert_eq!(
        info(&tiff),
        Info {
            size: size(tiff.len() as u64),
            camera: "SONY RX1".into(),
            lens: "FE 50 mm F2".into(),
            ..Info::default()
        }
    );
}

#[test]
fn precise_aperture_long_exposure_and_high_iso() {
    let sample = tiff(
        false,
        &[
            (
                0x829a,
                5,
                &[5u32.to_be_bytes(), 2u32.to_be_bytes()].concat(),
            ),
            (
                0x829d,
                5,
                &[178u32.to_be_bytes(), 100u32.to_be_bytes()].concat(),
            ),
            (0x8827, 3, b"\xff\xff"),
            (0x8833, 4, &102_400u32.to_be_bytes()),
            (
                0x9204,
                10,
                &[1u32.to_be_bytes(), 2u32.to_be_bytes()].concat(),
            ),
        ],
    );
    assert_eq!(
        info(&sample).settings,
        "ƒ/1.78  ·  2.5 s  ·  ISO 102400  ·  +0.5 EV"
    );
    let sample = tiff(true, &[(0x8827, 3, b"\xff\xff")]);
    assert!(info(&sample).settings.is_empty());
}

#[test]
fn all_truncations_and_bad_offsets_fail_locally() {
    let data = sample(true);
    for n in 0..data.len() {
        let _ = info(&data[..n]);
        let mut cut = jpeg(&data[..n]);
        // Deliberately leave the missing bytes after the APP1 segment.
        cut.extend(&data[n..]);
        assert!(info(&cut).lens.is_empty());
    }
    let mut data = data;
    data[42..46].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(info(&data).settings.is_empty());
    data[42..46].copy_from_slice(&8_u32.to_le_bytes());
    assert!(info(&data).settings.is_empty());
    data[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(info(&data).camera.is_empty());
}

#[test]
fn bounded_reads_and_text_even_with_hostile_lengths() {
    let mut data = tiff(true, &[(0xa434, 2, &[b'x'; 257])]);
    assert!(info(&data).lens.is_empty());
    data[56..60].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(info(&data).lens.is_empty());
    data[56..60].copy_from_slice(&8u32.to_le_bytes());
    data[60..64].fill(0);
    assert!(info(&data).lens.is_empty());
    for placeholder in [b"----".as_slice(), b" \t ", b"Unknown", b"\xff\xfe"] {
        assert!(
            info(&tiff(true, &[(0xa434, 2, placeholder)]))
                .lens
                .is_empty()
        );
    }
}

#[test]
fn io_is_independent_of_file_size_and_bounded_on_sparse_headers() {
    struct Meter {
        data: Cursor<Vec<u8>>,
        bytes: usize,
    }
    impl Read for Meter {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.data.read(buf)?;
            self.bytes += n;
            Ok(n)
        }
    }
    impl Seek for Meter {
        fn seek(&mut self, from: std::io::SeekFrom) -> std::io::Result<u64> {
            self.data.seek(from)
        }
    }
    let mut complete = jpeg(&sample(true));
    complete.resize(4096, 0);
    let mut file = Meter {
        data: Cursor::new(complete),
        bytes: 0,
    };
    let result = describe(&mut file, 4_200_000_000);
    assert_eq!(result.size, "4.2 GB");
    assert_eq!(result.camera, "SONY RX1");
    assert!(file.bytes <= 1024);

    // One APP0 segment per 4 KiB block defeats the read-ahead buffer.
    let mut data = b"\xff\xd8".to_vec();
    for _ in 0..REQUESTS {
        data.extend(b"\xff\xe0\x0f\xfe");
        data.resize(data.len() + 4092, 0);
    }
    data.extend(&jpeg(&sample(true))[2..]);
    let mut file = Meter {
        data: Cursor::new(data),
        bytes: 0,
    };
    let result = describe(&mut file, 4_200_000_000);
    assert!(result.camera.is_empty());
    assert!(file.bytes <= usize::from(REQUESTS) * 1024);
}

#[test]
fn concise_brands_dates_and_file_sizes() {
    assert_eq!(
        camera("RICOH IMAGING COMPANY, LTD.", "RICOH GR III"),
        "RICOH GR III"
    );
    assert_eq!(camera("Canon", "CANON EOS R5"), "CANON EOS R5");
    assert_eq!(camera("Apple", "iPhone 15 Pro"), "Apple iPhone 15 Pro");
    assert_eq!(
        date("2000:02:29 23:59:59").as_deref(),
        Some("2000-02-29 23:59:59")
    );
    for d in [
        "",
        "2024:02:29 24:00:00",
        "1900:02:29 12:00:00",
        "0000:00:00 00:00:00",
    ] {
        assert!(date(d).is_none());
    }
    for (bytes, expected) in [
        (17, "17 B"),
        (7_500, "7.5 kB"),
        (999_999, "1.0 MB"),
        (8_400_000, "8.4 MB"),
        (u64::MAX, "18.4 EB"),
    ] {
        assert_eq!(size(bytes), expected);
    }
}
