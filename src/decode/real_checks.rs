//! Optional end-to-end checks on local raster fixtures. No window or writes.
use super::*;
use crate::detail::Area;
use std::{fs, path::PathBuf, time::Instant};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: constructed only after a successful call on this test thread.
        unsafe { CoUninitialize() };
    }
}

fn samples() -> Vec<PathBuf> {
    let root = std::env::var_os("NOIR_RASTER_CHECK").expect("set NOIR_RASTER_CHECK");
    let root = fs::canonicalize(root).unwrap();
    let mut files = if root.is_dir() {
        fs::read_dir(root)
            .unwrap()
            .map(Result::unwrap)
            .filter(|e| e.file_type().unwrap().is_file())
            .map(|e| e.path())
            .collect()
    } else {
        vec![root]
    };
    files.retain(|p| {
        p.extension().is_some_and(|ext| {
            [
                "png", "bmp", "dib", "tif", "tiff", "jpg", "jpeg", "jpe", "jfif",
            ]
            .iter()
            .any(|s| ext.eq_ignore_ascii_case(s))
        })
    });
    files.sort();
    assert!(!files.is_empty(), "no PNG, BMP, TIFF or JPEG samples");
    files
}

// Determine eligibility independently of whether the fast path fired. An
// unexpected full decode on an eligible image must fail the test.
fn classify(path: &Path) -> WinResult<(bool, bool)> {
    // SAFETY: local objects and filename stay in the initialized apartment.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let decoder = factory.CreateDecoderFromFilename(
            &HSTRING::from(path.as_os_str()),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )?;
        let container = decoder.GetContainerFormat()?;
        let jpeg = container == GUID_ContainerFormatJpeg;
        assert!(
            jpeg || [
                GUID_ContainerFormatPng,
                GUID_ContainerFormatTiff,
                GUID_ContainerFormatBmp
            ]
            .contains(&container),
            "unexpected WIC container"
        );
        let frame = decoder.GetFrame(0)?;
        let source: IWICBitmapSource = frame.clone().into();
        Ok((jpeg, to_srgb(&factory, &frame, &source).is_some()))
    }
}

fn compare(sample: usize, label: &str, got: &Photo, reference: &Photo, x: u32, y: u32) {
    assert_eq!(got.source, Source::Raster);
    assert_eq!(got.pixels.len(), (got.width * got.height * 4) as usize);
    assert!(x + got.width <= reference.width && y + got.height <= reference.height);
    for (j, row) in got.pixels.chunks_exact(got.width as usize * 4).enumerate() {
        let at = ((y as usize + j) * reference.width as usize + x as usize) * 4;
        let expected = &reference.pixels[at..at + row.len()];
        if row != expected {
            let k = row.iter().zip(expected).position(|(a, b)| a != b).unwrap();
            panic!(
                "sample {sample} {label} at ({}, {}), BGRA channel {}: {} != {}",
                x as usize + k / 4,
                y as usize + j,
                k % 4,
                row[k],
                expected[k]
            );
        }
    }
}

fn check_crop(sample: usize, path: &Path, full: &Photo, area: Area) {
    let (x, y, w, h) = area.region(full.original).unwrap();
    let mut crop = None;
    let mut calls = 0;
    let result = load(
        path,
        usize::MAX,
        (0, 0),
        Mode::Develop,
        &CancelToken::new(),
        Some(Delivery {
            area,
            only: true,
            send: &mut |detail| {
                calls += 1;
                crop = Some(detail.photo);
            },
        }),
        || false,
    );
    assert_eq!(
        calls, 1,
        "sample {sample} at ({x}, {y}), expected one Z crop"
    );
    assert_eq!(
        result.err(),
        Some(message(E_ABORT.into())),
        "sample {sample}, Z must stop"
    );
    let crop = crop.unwrap();
    assert_eq!((crop.width, crop.height), (w, h));
    assert_eq!(crop.original, (w, h));
    compare(sample, "Z", &crop, full, x, y);
}

#[test]
#[ignore = "Set NOIR_RASTER_CHECK to a local file or a directory of raster samples"]
fn fit_and_peek_match_full_wic() {
    // SAFETY: all decodes and the matching uninitialize run on this thread.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap() };
    let _apartment = Apartment;
    let mut halves = 0;
    let mut crops = 0;
    for (i, path) in samples().into_iter().enumerate() {
        let (jpeg, managed) = classify(&path).unwrap();
        let start = Instant::now();
        let full = load_image(&path).unwrap();
        let full_ms = start.elapsed().as_millis();
        let (w, h) = full.original;
        assert_eq!(full.source, Source::Raster);
        if (w, h) != (full.width, full.height) {
            println!("sample {i} {w}×{h} skipped because the canvas was capped");
            continue;
        }
        let start = Instant::now();
        // This window always enables a half-size fit at 16 MP and above.
        let fit = load_cancellable(&path, usize::MAX, (1123, 797), || false).unwrap();
        let fit_ms = start.elapsed().as_millis();
        assert_eq!(fit.source, full.source);
        assert_eq!(fit.original, full.original);
        let alpha = !jpeg && full.pixels.as_chunks::<4>().0.iter().any(|p| p[3] != 255);
        println!(
            "sample {i} {w}×{h}, alpha {alpha}, full {full_ms} ms, fit {}×{} {fit_ms} ms",
            fit.width, fit.height
        );
        if jpeg {
            println!("sample {i} JPEG fit exempt from 2x2 comparison");
        } else if u64::from(w) * u64::from(h) >= 16_000_000 {
            let expected = full.overview(|| false).unwrap();
            assert_eq!(
                (fit.width, fit.height),
                (expected.width, expected.height),
                "sample {i}"
            );
            compare(i, "fit", &fit, &expected, 0, 0);
            halves += 1;
        } else {
            println!("sample {i} uses native fit for a small image");
            assert_eq!((fit.width, fit.height), (w, h));
            compare(i, "native fit", &fit, &full, 0, 0);
        }
        drop(fit);
        if managed {
            println!("sample {i} Z skipped because the colour transform may need a retry");
            continue;
        }

        // Ask the real viewport code for its normal overscan on all sides.
        let vw = (w / 4).saturating_sub(64).clamp(1, 911);
        let vh = (h / 4).saturating_sub(64).clamp(1, 603);
        let (r, b) = (w - vw, h - vh);
        let mut times = Vec::new();
        for (x, y) in [(0, 0), (r, 0), (0, b), (r, b), (r / 2, b / 2)] {
            let rect = [-(x as f32), -(y as f32), (w - x) as f32, (h - y) as f32];
            let Some(area) = Area::visible((w, h), rect, [vw, vh]) else {
                assert!(w.min(h) < 256, "sample {i} rejected a valid viewport");
                println!("sample {i} too small for a Z crop at ({x}, {y})");
                continue;
            };
            let start = Instant::now();
            check_crop(i, &path, &full, area);
            times.push(start.elapsed().as_millis());
            crops += 1;
        }
        println!("sample {i} exact Z crops (ms): {times:?}");
    }
    println!("verified {halves} streamed overviews and {crops} exact Z crops");
}
