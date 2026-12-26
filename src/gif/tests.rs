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

// A 3x2 screen with global black, red, green and blue. The background
// index is blue. All four compressed rectangles are smaller than the screen.
const HEADER: &[u8] = b"GIF89a\x03\0\x02\0\x81\x03\0\0\0\0\xff\0\0\0\xff\0\0\0\xff";
const RED: &[u8] = b"!\xf9\x04\x05\0\0\0\0,\x01\0\x01\0\x01\0\x01\0\0\x02\x02\x4c\x01\0";

fn fixture(restarts: Option<u16>) -> Vec<u8> {
    let mut bytes = HEADER.to_vec();
    if let Some(n) = restarts {
        bytes.extend(b"!\xff\x0bNETSCAPE2.0\x03\x01");
        bytes.extend(n.to_le_bytes());
        bytes.push(0);
    }
    bytes.extend(RED);
    // Transparent then green. The hole at (1,1) must leave red visible.
    bytes.extend(b"!\xf9\x04\x0d\x02\0\0\0,\x01\0\x01\0\x02\0\x01\0\0\x02\x02\x84\x0a\0");
    // A local two-color palette maps index one to yellow instead of red.
    bytes.extend(
        b"!\xf9\x04\x08\x03\0\0\0,\x01\0\x01\0\x01\0\x01\0\x80\0\0\0\xff\xff\0\x02\x02\x4c\x01\0",
    );
    bytes.extend(b"!\xf9\x04\x04\x04\0\0\0,\0\0\0\0\x01\0\x01\0\0\x02\x02\x54\x01\0;");
    bytes
}

fn pixel(photo: &Photo, x: u32, y: u32) -> Color {
    photo.pixels.as_chunks::<4>().0[(y * photo.width + x) as usize]
}

#[test]
fn wic_composites_offsets_holes_local_palette_and_disposal_across_loops() {
    let _apartment = Apartment::new();
    let mut decoder = Decoder::from_bytes(fixture(Some(1)), &mut || false).unwrap();
    assert!(matches!(
        still(&decoder.source, 23, &mut || false),
        Some(Err(e)) if e.code() == E_OUTOFMEMORY
    ));
    let poster = still(&decoder.source, 24, &mut || false).unwrap().unwrap();
    assert_eq!(poster.original, (3, 2));
    assert_eq!(pixel(&poster, 1, 1), [0, 0, 255, 255]);
    assert_eq!(pixel(&poster, 0, 0), [0; 4]);
    let mut next = || decoder.next(&mut || false).unwrap();
    for _ in 0..2 {
        let a = next().unwrap();
        assert_eq!((a.index, a.count), (1, 4));
        assert_eq!(a.delay, Duration::from_millis(100));
        assert_eq!(a.photo.pixels, poster.pixels);
        let b = next().unwrap();
        assert_eq!(b.delay, Duration::from_millis(20));
        assert_eq!(pixel(&b.photo, 1, 1), [0, 0, 255, 255]);
        assert_eq!(pixel(&b.photo, 2, 1), [0, 255, 0, 255]);
        let c = next().unwrap();
        assert_eq!(pixel(&c.photo, 2, 1), [0; 4]);
        assert_eq!(pixel(&c.photo, 1, 1), [0, 255, 255, 255]);
        let d = next().unwrap();
        assert_eq!(d.index, 4);
        assert_eq!(pixel(&d.photo, 1, 1), [255, 0, 0, 255]);
        assert_eq!(pixel(&d.photo, 0, 0), [0, 255, 0, 255]);
        assert_eq!(pixel(&d.photo, 2, 1), [0; 4]);
    }
    assert!(next().is_none());
}

#[test]
fn opaque_full_width_rows_keep_their_vertical_offsets() {
    let _apartment = Apartment::new();
    let mut bytes = HEADER.to_vec();
    bytes[6] = 1; // A 1x2 screen with a blue background.
    bytes.extend(b"!\xf9\x04\x04\x01\0\0\0,\0\0\x01\0\x01\0\x01\0\0\x02\x02\x4c\x01\0");
    bytes.extend(b",\0\0\0\0\x01\0\x01\0\0\x02\x02\x54\x01\0;");
    let mut d = Decoder::from_bytes(bytes, &mut || false).unwrap();
    let first = d.next(&mut || false).unwrap().unwrap();
    assert_eq!(first.delay, Duration::from_millis(100));
    assert_eq!(pixel(&first.photo, 0, 0), [255, 0, 0, 255]);
    assert_eq!(pixel(&first.photo, 0, 1), [0, 0, 255, 255]);
    let second = d.next(&mut || false).unwrap().unwrap();
    assert_eq!(pixel(&second.photo, 0, 0), [0, 255, 0, 255]);
    assert_eq!(pixel(&second.photo, 0, 1), [0, 0, 255, 255]);
}

#[test]
fn missing_extension_plays_once_zero_loops_and_cancel_is_retryable() {
    let _apartment = Apartment::new();
    for loops in [None, Some(0)] {
        let mut d = Decoder::from_bytes(fixture(loops), &mut || false).unwrap();
        let mut checks = 0;
        let result = d.next(&mut || {
            checks += 1;
            checks == 3
        });
        assert!(matches!(result, Err(e) if e.is_empty()));
        for i in 1..=4 {
            assert_eq!(d.next(&mut || false).unwrap().unwrap().index, i);
        }
        assert_eq!(d.next(&mut || false).unwrap().is_some(), loops.is_some());
    }
}

#[test]
fn playback_rejects_single_frame_oversized_and_invalid_inputs() {
    let _apartment = Apartment::new();
    let single = [HEADER, RED, b";"].concat();
    assert!(Decoder::from_bytes(single, &mut || false).is_err());
    assert!(Decoder::from_bytes(b"GIF".to_vec(), &mut || false).is_err());
    for (width, height) in [(0u16, 2u16), (16_385, 2), (4096, 2049)] {
        let mut bytes = fixture(None);
        bytes[6..8].copy_from_slice(&width.to_le_bytes());
        bytes[8..10].copy_from_slice(&height.to_le_bytes());
        assert!(Decoder::from_bytes(bytes, &mut || false).is_err());
    }
}

#[test]
fn disposal_changes_only_the_previous_rectangle() {
    let frame = Photo {
        source: Source::Raster,
        width: 3,
        height: 2,
        original: (3, 2),
        pixels: vec![99; 24],
    };
    let mut patch = Patch {
        x: 1,
        y: 1,
        w: 1,
        h: 1,
        delay: Duration::ZERO,
        disposal: 0,
        transparent: true,
    };
    for (mode, expected) in [(0, 99), (1, 99), (2, 0), (3, 27)] {
        let mut base = [27; 24];
        patch.disposal = mode;
        patch.commit(&frame, &mut base, [0; 4]);
        assert_eq!(base[..16], [27; 16]);
        assert_eq!(base[16..20], [expected; 4]);
        assert_eq!(base[20..], [27; 4]);
    }
}
