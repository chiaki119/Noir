//! Software targets on hidden windows. Hardware timing is opt-in.
use super::*;
use windows::{
    Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP},
    core::w,
};

fn image(photo: &Photo, id: u64, rect: [f32; 4]) -> Image<'_> {
    Image {
        photo,
        id,
        layer: Layer::Manual,
        rect,
        goal: rect,
        preview: None,
    }
}

const PERIOD: Duration = Duration::from_micros(4167);

fn solid(width: u32, height: u32, value: u8) -> Photo {
    Photo {
        source: crate::decode::Source::Raster,
        width,
        height,
        pixels: vec![value; (width * height * 4) as usize],
        original: (width, height),
    }
}

#[test]
fn mip_handles_subrect_stride_odd_edges_and_premultiplication() {
    let mut source = Vec::new();
    for value in [1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9] {
        source.extend([0, value, 0, value]);
    }
    let mut out = Vec::new();
    half(&source, 3, 3, 16, &mut out).unwrap();
    assert_eq!(out, [0, 3, 0, 3, 0, 5, 0, 5, 0, 8, 0, 8, 0, 9, 0, 9]);
    half(&[0, 0, 255, 255, 0, 0, 0, 0], 2, 1, 8, &mut out).unwrap();
    assert_eq!(out[..4], [0, 0, 128, 128]);
}

#[test]
fn half_rasters_pick_the_same_fitted_level_at_extreme_and_odd_sizes() {
    for (w, h) in [(4001u32, 4003u32), (9504, 6336), (11648, 8736)] {
        let mut photo = solid(1, 1, 0);
        photo.original = (w, h);
        for span in [32., 317., 775., 900.25, 1160., w as f32 * 0.345] {
            (photo.width, photo.height) = (w, h);
            let full = fitted_step(&photo, span);
            (photo.width, photo.height) = (w.div_ceil(2), h.div_ceil(2));
            assert_eq!(fitted_step(&photo, span) * 2, full);
        }
    }
}

#[test]
fn zoom_hysteresis_preserves_detail_at_one_to_one() {
    assert_eq!(sample_step(24_000_000, 0.18, None), 4);
    assert_eq!(sample_step(24_000_000, 0.43, Some(1)), 1);
    assert_eq!(sample_step(24_000_000, 0.46, Some(2)), 2);
    assert_eq!(sample_step(24_000_000, 1., Some(2)), 1);
    assert_eq!(sample_step(800_000, 0.02, None), 16);
    assert_eq!(sample_step(800_000, 0.25, None), 1);
    assert_eq!(sample_step(800_000, 0.25, Some(2)), 2);
    assert_eq!(sample_step(800_000, 0.27, Some(2)), 1);
}

struct HiddenWindow(HWND);

impl HiddenWindow {
    fn new() -> Result<Self> {
        unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                1280,
                720,
                None,
                None,
                None,
                None,
            )
            .map(Self)
        }
    }
}

impl Drop for HiddenWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

// Read the actual render target before presentation, even if occluded.
fn bgr(rt: &ID2D1HwndRenderTarget, x: u32, y: u32) -> Result<[u8; 3]> {
    unsafe {
        let dc: ID2D1DeviceContext = rt.cast()?;
        let stage = dc.CreateBitmap(
            D2D_SIZE_U {
                width: 1,
                height: 1,
            },
            None,
            0,
            &D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: rt.GetPixelFormat(),
                bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            },
        )?;
        stage.CopyFromRenderTarget(
            None,
            rt,
            Some(&D2D_RECT_U {
                left: x,
                top: y,
                right: x + 1,
                bottom: y + 1,
            }),
        )?;
        let mapped = stage.Map(D2D1_MAP_OPTIONS_READ)?;
        let result = *mapped.bits.cast::<[u8; 3]>();
        stage.Unmap()?;
        Ok(result)
    }
}

#[test]
fn direct2d_composites_on_black_and_clips_the_white_matte() -> Result<()> {
    let window = HiddenWindow::new()?;
    let mut renderer = Renderer::new(window.0, 64, 64, false)?;
    let photo = Photo {
        source: crate::decode::Source::Raster,
        width: 3,
        height: 1,
        pixels: vec![0, 0, 0, 0, 20, 80, 120, 128, 7, 8, 255, 255],
        original: (3, 1),
    };
    for light in [false, true, false] {
        renderer.set_matte(light);
        renderer.draw(
            128,
            96,
            Some(image(&photo, 1, [8., 8., 11., 9.])),
            false,
            PERIOD,
            |rt| {
                assert_eq!(bgr(rt, 7, 8).unwrap(), [0; 3]);
                assert_eq!(bgr(rt, 8, 8).unwrap(), [if light { 255 } else { 0 }; 3]);
                assert_eq!(
                    bgr(rt, 9, 8).unwrap(),
                    if light {
                        [147, 207, 247]
                    } else {
                        [20, 80, 120]
                    }
                );
                assert_eq!(bgr(rt, 10, 8).unwrap(), [7, 8, 255]);
                assert_eq!(bgr(rt, 11, 8).unwrap(), [0; 3]);
            },
        )?;
        assert!(matches!(renderer.gpu, Warmup::Cold));
    }
    Ok(())
}

#[test]
fn quarter_turns_keep_pixels_matte_and_overlay_aligned_without_reupload() -> Result<()> {
    let window = HiddenWindow::new()?;
    let mut renderer = Renderer::new(window.0, 137, 95, false)?;
    let mut photo = solid(3, 2, 0);
    for (pixel, value) in photo
        .pixels
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip([10, 20, 0, 40, 50, 60])
    {
        if value != 0 {
            pixel.copy_from_slice(&[value, value, value, 255]);
        }
    }
    renderer.set_matte(true);
    let mut rotation = Rotation::default();
    let mut saved = None;
    for expected in [
        [10, 20, 255, 40, 50, 60],
        [40, 10, 50, 20, 60, 255],
        [60, 50, 40, 255, 20, 10],
        [255, 60, 20, 50, 10, 40],
    ] {
        renderer.set_rotation(rotation);
        let (w, h) = rotation.size(photo.original);
        let rect = [8., 15., (8 + w) as f32, (15 + h) as f32];
        renderer.draw(137, 95, Some(image(&photo, 1, rect)), false, PERIOD, |rt| {
            let mut transform = windows_numerics::Matrix3x2::default();
            unsafe { rt.GetTransform(&mut transform) };
            assert_eq!(transform, windows_numerics::Matrix3x2::identity());
            for (i, value) in (0..).zip(expected) {
                assert_eq!(bgr(rt, 8 + i % w, 15 + i / w).unwrap(), [value; 3]);
            }
            assert_eq!(bgr(rt, 7, 15).unwrap(), [0; 3]);
            assert_eq!(bgr(rt, 8 + w, 15).unwrap(), [0; 3]);
            assert_eq!(bgr(rt, 8, 15 + h).unwrap(), [0; 3]);
        })?;
        let bitmap = renderer.texture.as_ref().unwrap().tiles[0]
            .bitmap
            .as_ref()
            .unwrap();
        assert_eq!(saved.get_or_insert_with(|| bitmap.clone()), bitmap);
        rotation = rotation.turned(true);
    }
    Ok(())
}

#[test]
fn deep_minification_filters_fine_lines_and_clips_the_repeated_edge() -> Result<()> {
    let window = HiddenWindow::new()?;
    let mut renderer = Renderer::new(window.0, 64, 64, false)?;
    let mut photo = solid(513, 385, 255);
    for row in photo.pixels.as_chunks_mut::<{ 513 * 4 }>().0 {
        for pixel in row.as_chunks_mut::<4>().0.iter_mut().step_by(2) {
            pixel[..3].fill(0);
        }
    }
    let rect = [0.3, 0., 32.3625, 24.0625];
    for moving in [true, false] {
        renderer.draw(64, 64, Some(image(&photo, 1, rect)), moving, PERIOD, |rt| {
            for x in [5, 15, 23, 28] {
                assert!(bgr(rt, x, 12).unwrap()[0].abs_diff(128) <= 2);
            }
            // ceil(513/4) texels project past the actual right edge.
            assert_eq!(bgr(rt, 32, 12).unwrap(), [0; 3]);
        })?;
    }
    let grid = renderer.texture.as_ref().unwrap().extent;
    assert_eq!((grid.width, grid.height), (128.25, 96.25));
    let inner = project(
        grid,
        rect,
        D2D_RECT_U {
            right: 128,
            bottom: 96,
            ..Default::default()
        },
    );
    assert_eq!((inner.right, inner.bottom), (32.3, 24.));
    let compact = photo.overview(|| false).unwrap();
    renderer.compact(1, &compact);
    renderer.draw(
        64,
        64,
        Some(image(&compact, 1, rect)),
        false,
        PERIOD,
        |_| {},
    )?;
    assert_eq!(renderer.texture.as_ref().unwrap().extent, grid);
    Ok(())
}

#[test]
fn odd_line_patterns_keep_their_phase_on_compaction_and_rebuild() -> Result<()> {
    let window = HiddenWindow::new()?;
    let mut renderer = Renderer::new(window.0, 840, 384, false)?;
    let mut photo = solid(2201, 1001, 255);
    for row in photo.pixels.as_chunks_mut::<{ 2201 * 4 }>().0 {
        for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let bgr = match x % 12 {
                0 | 1 => [216, 94, 0],
                4 => [0, 0, 242],
                _ => [8, 14, 22],
            };
            pixel[..3].copy_from_slice(&bgr);
        }
    }
    let read = |r: &mut Renderer, p: &Photo| -> Result<_> {
        let mut colors = [[0; 3]; 12];
        let frame = image(p, 1, [0.25, 0.25, 825.625, 375.625]);
        r.draw(840, 384, Some(frame), false, PERIOD, |rt| {
            for (dst, x) in colors.iter_mut().zip((375..381).chain(753..759)) {
                *dst = bgr(rt, x, 40).unwrap();
            }
        })?;
        Ok(colors)
    };
    let original = read(&mut renderer, &photo)?;
    assert!(original.iter().any(|p| p[0] > 100));
    let overview = photo.overview(|| false).unwrap();
    renderer.compact(1, &overview);
    assert_eq!(read(&mut renderer, &overview)?, original);
    // A fresh target must use the same partition, down to the filter phase.
    drop(renderer);
    let mut fresh = Renderer::new(window.0, 840, 384, false)?;
    assert_eq!(read(&mut fresh, &overview)?, original);
    Ok(())
}

#[test]
fn rotated_fractional_tiles_paint_each_translucent_pixel_once() -> Result<()> {
    let window = HiddenWindow::new()?;
    let mut renderer = Renderer::new(window.0, 400, 870, false)?;
    renderer.set_rotation(Rotation::default().turned(true));
    let photo = solid(2201, 1001, 64);
    let rect = [6.25, 9.25, 381.625, 834.625];
    for moving in [false, true] {
        renderer.draw(
            400,
            870,
            Some(image(&photo, 1, rect)),
            moving,
            PERIOD,
            |rt| {
                for y in [386, 387, 388, 764, 765, 766] {
                    assert!(bgr(rt, 32, y).unwrap()[0].abs_diff(64) <= 2);
                }
                assert_eq!(bgr(rt, 32, 835).unwrap(), [0; 3]);
            },
        )?;
    }
    assert_eq!(renderer.texture.as_ref().unwrap().tiles.len(), 3);
    Ok(())
}

#[test]
fn a_late_zoom_out_frame_skips_uploading_the_outgoing_full_raster() -> Result<()> {
    let window = HiddenWindow::new()?;
    let mut renderer = Renderer::new(window.0, 512, 256, false)?;
    let photo = solid(4096, 2048, 160);
    let fit = image(&photo, 1, [0., 0., 512., 256.]);
    let actual = image(&photo, 1, [-1792., -896., 2304., 1152.]);
    let first = Image {
        goal: fit.rect,
        ..actual
    };
    renderer.draw(512, 256, Some(actual), false, PERIOD, |_| {})?;
    renderer.draw(512, 256, Some(first), true, Duration::ZERO, |_| {})?;
    let incoming = renderer.staged.as_ref().unwrap();
    assert_eq!(incoming.step, 4);
    assert!(incoming.tiles[0].bitmap.is_none());
    assert_eq!(
        incoming.tiles.iter().filter(|t| t.bitmap.is_some()).count(),
        1
    );
    // Simulate missed frames. The final pose must already be complete,
    // without turning the outgoing full-resolution crop into a whole level.
    renderer.draw(512, 256, Some(fit), true, Duration::ZERO, |rt| {
        for (x, y) in [(3, 3), (500, 3), (3, 250), (500, 250), (256, 128)] {
            assert!(bgr(rt, x, y).unwrap()[0].abs_diff(160) <= 2);
        }
    })?;
    let viewport = D2D_SIZE_U {
        width: 512,
        height: 256,
    };
    assert!(
        renderer
            .texture
            .as_ref()
            .unwrap()
            .covers(viewport, fit.rect)
    );
    assert!(
        renderer
            .spare
            .as_ref()
            .unwrap()
            .missing_bytes(viewport, fit.rect)
            > 8 * 1024 * 1024
    );
    Ok(())
}

#[test]
fn spare_crop_releases_only_enough_tiles_to_fit_the_limit() -> Result<()> {
    let window = HiddenWindow::new()?;
    let mut renderer = Renderer::new(window.0, 64, 64, false)?;
    let photo = solid(1, 1, 127);
    renderer.draw(
        64,
        64,
        Some(image(&photo, 1, [0., 0., 1., 1.])),
        false,
        PERIOD,
        |_| {},
    )?;
    let mut layer = renderer.texture.take().unwrap();
    // Only residency is under test. Share a tiny bitmap between virtual
    // 1 MP tiles instead of allocating another 36 MiB of pixels.
    let bitmap = layer.tiles.pop().unwrap().bitmap;
    let area = D2D_RECT_U {
        right: 1024,
        bottom: 1024,
        ..Default::default()
    };
    layer.tiles = (0..10)
        .map(|i| Tile {
            core: area,
            padded: area,
            bitmap: if i < 9 { bitmap.clone() } else { None },
        })
        .collect();
    renderer.spare = Some(layer);
    assert!(renderer.preparing());
    renderer.trim_spare(Instant::now() + Duration::from_secs(1));
    assert_eq!(
        renderer.spare.as_ref().unwrap().resident_bytes(),
        SPARE_CROP_BYTES
    );
    assert!(!renderer.preparing());
    Ok(())
}

#[test]
fn partial_detail_never_replaces_or_blends_with_the_preview() -> Result<()> {
    let window = HiddenWindow::new()?;
    let mut renderer = Renderer::new(window.0, 1280, 720, false)?;
    let mut preview = solid(1200, 512, 64);
    let photo = solid(2400, 1024, 160);
    preview.original = photo.original;
    let rect = [0., 0., 1200., 512.];
    let fit = image(&preview, 1, rect);
    let detail = Image {
        preview: Some(&preview),
        ..image(&photo, 2, rect)
    };
    renderer.draw(1280, 720, Some(fit), false, PERIOD, |_| {})?;
    // Even a zero budget makes bounded progress, one tile per call.
    renderer.draw(1280, 720, Some(detail), false, Duration::ZERO, |rt| {
        assert_eq!(bgr(rt, 50, 60).unwrap(), [64; 3]);
        assert_eq!(bgr(rt, 1100, 60).unwrap(), [64; 3]);
    })?;
    assert!(renderer.displaying(1) && renderer.preparing());
    let mut batches = 0;
    while renderer.fill_idle(&photo, 2, [1280, 720], rect, Duration::ZERO)? {
        batches += 1;
        assert!(batches < 10);
    }
    assert!(batches > 0 && renderer.displaying(1));
    renderer.draw(1280, 720, Some(detail), false, PERIOD, |rt| {
        for x in [50, 507, 508, 1100] {
            assert_eq!(bgr(rt, x, 60).unwrap(), [160; 3]);
        }
    })?;
    assert!(renderer.displaying(2) && !renderer.preparing());
    Ok(())
}

#[test]
fn instant_detail_and_fit_reuse_only_the_same_photo() -> Result<()> {
    let window = HiddenWindow::new()?;
    let mut renderer = Renderer::new(window.0, 1280, 720, false)?;
    let photo = solid(3200, 1600, 70);
    let overview = image(&photo, 1, [0., 0., 800., 400.]);
    let detail = image(&photo, 1, [0., 0., 3200., 1600.]);
    let bitmap = |r: &Renderer| r.texture.as_ref().unwrap().tiles[0].bitmap.clone().unwrap();
    renderer.draw(1280, 720, Some(overview), false, PERIOD, |_| {})?;
    let fit_bitmap = bitmap(&renderer);
    renderer.draw(1280, 720, Some(detail), false, PERIOD, |_| {})?;
    let detail_bitmap = bitmap(&renderer);
    assert_ne!(fit_bitmap, detail_bitmap);
    for (view, expected) in [(overview, fit_bitmap), (detail, detail_bitmap)] {
        renderer.draw(1280, 720, Some(view), false, PERIOD, |_| {})?;
        assert_eq!(bitmap(&renderer), expected);
        assert!(!renderer.preparing());
    }
    let other = solid(3200, 1600, 190);
    renderer.draw(
        1280,
        720,
        Some(image(&other, 2, overview.rect)),
        false,
        PERIOD,
        |rt| {
            assert_eq!(bgr(rt, 30, 30).unwrap(), [190; 3]);
        },
    )?;
    assert!(renderer.spare.is_none());
    Ok(())
}

#[test]
fn a_fitted_return_uses_one_level_regardless_of_the_previous_zoom() -> Result<()> {
    let window = HiddenWindow::new()?;
    let mut renderer = Renderer::new(window.0, 768, 512, false)?;
    let photo = solid(2400, 1024, 80);
    let manual = image(&photo, 1, [0., 0., 1200., 512.]);
    let fit = Image {
        layer: Layer::Fitted,
        ..image(&photo, 1, [0., 0., 960., 409.6])
    };
    renderer.draw(768, 512, Some(manual), false, PERIOD, |_| {})?;
    assert_eq!(renderer.texture.as_ref().unwrap().step, 1);
    renderer.draw(768, 512, Some(fit), false, PERIOD, |_| {})?;
    assert_eq!(renderer.texture.as_ref().unwrap().step, 2);
    let crop = solid(800, 520, 170);
    let peek = Image {
        layer: Layer::Crop(1),
        ..image(&crop, 99, [-16., -4., 784., 516.])
    };
    renderer.draw(768, 512, Some(peek), false, PERIOD, |_| {})?;
    assert!(
        renderer
            .spare
            .as_ref()
            .is_some_and(|t| t.id == 1 && t.step == 2)
    );
    renderer.draw(768, 512, Some(fit), false, PERIOD, |_| {})?;
    assert!(renderer.spare.as_ref().is_some_and(|t| t.id == 99));
    assert_eq!(renderer.texture.as_ref().unwrap().step, 2);
    renderer.discard_spare(99);
    assert!(renderer.spare.is_none());
    Ok(())
}

#[test]
fn a_reversal_or_new_selection_cancels_the_old_level() -> Result<()> {
    let window = HiddenWindow::new()?;
    let mut renderer = Renderer::new(window.0, 1280, 720, false)?;
    let photo = solid(2400, 1024, 80);
    let fit = image(&photo, 1, [0., 0., 600., 256.]);
    let zoom = Image {
        goal: [0., 0., 1200., 512.],
        ..fit
    };
    renderer.draw(1280, 720, Some(fit), false, PERIOD, |_| {})?;
    renderer.draw(1280, 720, Some(zoom), true, Duration::ZERO, |_| {})?;
    assert!(renderer.preparing());
    renderer.draw(1280, 720, Some(fit), true, PERIOD, |_| {})?;
    assert!(renderer.staged.is_none());
    assert_eq!(renderer.texture.as_ref().unwrap().step, 2);
    renderer.draw(1280, 720, Some(zoom), true, Duration::ZERO, |_| {})?;
    let other = solid(2400, 1024, 200);
    renderer.draw(
        1280,
        720,
        Some(image(&other, 2, fit.rect)),
        false,
        PERIOD,
        |rt| {
            assert_eq!(bgr(rt, 30, 30).unwrap(), [200; 3]);
        },
    )?;
    assert!(renderer.displaying(2) && !renderer.preparing());
    assert!(renderer.spare.is_none());
    Ok(())
}

#[test]
fn first_upload_has_a_hard_cap_and_retires_on_device_failure() -> Result<()> {
    let window = HiddenWindow::new()?;
    let mut renderer = Renderer::new(window.0, 640, 480, false)?;
    // Geometry only. Exercise a 100 MP grid without allocating a raster.
    let photo = Photo {
        width: 11520,
        height: 8640,
        original: (11520, 8640),
        source: crate::decode::Source::Raster,
        pixels: Vec::new(),
    };
    let layer = Texture::new(&renderer.target, &photo, 5, 4);
    let handoff = Handoff::first(&layer).unwrap();
    let held = handoff.blocks.len();
    assert!(held > 0 && held < layer.tiles.len());
    let used: u64 = layer.tiles[..held].iter().map(Tile::bytes).sum();
    assert!(used <= HANDOFF_BYTES && used + layer.tiles[held].bytes() > HANDOFF_BYTES);
    assert!(!handoff.matches(6, layer.source, 4));
    assert!(!handoff.matches(5, layer.source, 2));
    assert!(Handoff::first(&Texture::new(&renderer.target, &photo, 5, 2)).is_none());

    let (tx, rx) = mpsc::channel();
    renderer.uploads.handoff = Some(handoff);
    renderer.gpu = Warmup::Pending(rx);
    tx.send(None).unwrap();
    renderer.check_device(D2D_SIZE_U {
        width: 640,
        height: 480,
    });
    assert!(renderer.warmed() && renderer.uploads.handoff.is_none());
    Ok(())
}

#[test]
fn empty_frame_keeps_the_device_after_an_interrupted_upload() -> Result<()> {
    let window = HiddenWindow::new()?;
    let mut renderer = Renderer::new(window.0, 96, 64, false)?;
    let photo = solid(96, 64, 80);
    let rect = [0., 0., 96., 64.];
    renderer.draw(96, 64, Some(image(&photo, 1, rect)), false, PERIOD, |_| {})?;

    // Simulate a successful warmup with a second software target. A new
    // selection fails before the old photo's staged upload has finished.
    let next = Renderer::new(window.0, 96, 64, false)?.target;
    renderer.gpu = Warmup::Done;
    renderer.upgrade = Some(next.clone());
    assert!(renderer.stage_device(&photo, 1, [96, 64]));
    renderer.draw(96, 64, None, false, PERIOD, |rt| {
        assert_eq!(rt, &next);
        assert_eq!(bgr(rt, 30, 30).unwrap(), [0; 3]);
    })?;
    assert!(renderer.texture.is_none() && renderer.upgrade.is_none() && !renderer.preparing());
    let other = solid(96, 64, 155);
    renderer.draw(96, 64, Some(image(&other, 2, rect)), false, PERIOD, |rt| {
        assert_eq!(rt, &next);
        assert_eq!(bgr(rt, 30, 30).unwrap(), [155; 3]);
    })?;
    Ok(())
}

#[test]
fn a_matching_device_consumes_filtered_tiles_exactly_once() -> Result<()> {
    let window = HiddenWindow::new()?;
    let mut renderer = Renderer::new(window.0, 640, 640, false)?;
    let mut photo = solid(4000, 4000, 120);
    let rect = [0., 0., 640., 640.];
    let screen = [640, 640];
    renderer.draw(
        640,
        640,
        Some(image(&photo, 1, rect)),
        false,
        PERIOD,
        |_| {},
    )?;
    let handoff = renderer.uploads.handoff.as_ref().unwrap();
    assert!(!handoff.recording && handoff.blocks.iter().all(|(_, b)| !b.is_empty()));
    // A sentinel makes a second source read observable. Real delivered
    // photos are immutable. The second target is software in this test.
    photo.pixels.fill(64);
    renderer.gpu = Warmup::Done;
    renderer.upgrade = Some(Renderer::new(window.0, 640, 640, false)?.target);
    assert!(renderer.stage_device(&photo, 1, screen));
    let mut passes = 0;
    while renderer.fill_idle(&photo, 1, screen, rect, Duration::ZERO)? {
        passes += 1;
        assert!(passes < 40);
    }
    assert!(passes > 1);
    assert!(
        renderer
            .uploads
            .handoff
            .as_ref()
            .unwrap()
            .blocks
            .iter()
            .all(|(_, b)| b.is_empty())
    );
    renderer.draw(
        640,
        640,
        Some(image(&photo, 1, rect)),
        false,
        PERIOD,
        |rt| {
            for (x, y) in [(10, 10), (320, 320), (635, 635)] {
                assert!(bgr(rt, x, y).unwrap()[0].abs_diff(120) <= 2);
            }
        },
    )?;
    assert!(renderer.uploads.handoff.is_none());
    renderer.draw(
        640,
        640,
        Some(image(&photo, 2, rect)),
        false,
        PERIOD,
        |rt| {
            assert!(bgr(rt, 320, 320).unwrap()[0].abs_diff(64) <= 2);
        },
    )?;
    assert!(renderer.uploads.handoff.is_none());
    Ok(())
}

#[test]
#[ignore = "Manual single-threaded comparison of two software uploads"]
fn software_transfer_timing() -> Result<()> {
    let window = HiddenWindow::new()?;
    let replica = HiddenWindow::new()?;
    let first = Renderer::new(window.0, 640, 480, false)?;
    let second = Renderer::new(replica.0, 640, 480, false)?;
    for (w, h, step) in [
        (3072, 2048, 2),
        (6144, 4096, 4),
        (8192, 4096, 4),
        (8192, 4096, 8),
    ] {
        let photo = solid(w, h, 120);
        let mut samples: [Vec<[u128; 2]>; 2] = Default::default();
        let mut bytes = 0;
        for run in 0..6 {
            for n in 0..2 {
                let keep = (run + n) % 2;
                let mut source = Texture::new(&first.target, &photo, 1, step);
                let mut next = Texture::new(&second.target, &photo, 1, step);
                let mut uploads = Uploads::default();
                let viewport = D2D_SIZE_U {
                    width: 640,
                    height: 480,
                };
                let rect = [0., 0., 640., 480.];
                let t = Instant::now();
                if keep != 0 {
                    uploads.handoff = Handoff::first(&source);
                }
                source.prepare(&first.target, &photo, viewport, rect, &mut uploads, None)?;
                let first_time = t.elapsed().as_micros();
                if let Some(handoff) = &uploads.handoff {
                    bytes = handoff.blocks.iter().map(|(_, b)| b.len()).sum::<usize>();
                }
                let t = Instant::now();
                next.prepare(&second.target, &photo, viewport, rect, &mut uploads, None)?;
                let second_time = t.elapsed().as_micros();
                if run > 0 {
                    samples[keep].push([first_time, second_time]);
                }
            }
        }
        let medians = samples.map(|mut series| {
            series.sort_unstable_by_key(|s| s[0]);
            let first = series[2][0];
            series.sort_unstable_by_key(|s| s[1]);
            [first, series[2][1]]
        });
        println!(
            "{w}x{h} step={step} transient {bytes} bytes, [first, next] us cold vs transfer: {medians:?}"
        );
    }
    Ok(())
}

#[test]
#[ignore = "Manual hardware/software benchmark, up to 380 MiB of source pixels"]
fn render_timing() -> Result<()> {
    use std::time::Instant;
    let window = HiddenWindow::new()?;
    for kind in [
        D2D1_RENDER_TARGET_TYPE_SOFTWARE,
        D2D1_RENDER_TARGET_TYPE_HARDWARE,
    ] {
        let t = Instant::now();
        let factory = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let Ok(target) = target(
            &factory,
            kind,
            window.0,
            D2D_SIZE_U {
                width: 1280,
                height: 720,
            },
        ) else {
            println!("Target {kind:?} unavailable");
            continue;
        };
        println!("{kind:?} setup {:?}", t.elapsed());
        let mut renderer = Renderer {
            context: target.cast().ok(),
            target,
            gpu: Warmup::Done,
            texture: None,
            light_matte: false,
            rotation: Rotation::default(),
            staged: None,
            upgrade: None,
            spare: None,
            uploads: Default::default(),
        };
        println!("Fenced median µs (new fit, same fit, slight zoom, 38%, 100%)");
        let mut id = 0;
        for (width, height) in [
            (3840, 2160),
            (6000, 4000),
            (9504, 6336),
            (11520, 8640),
            (32768, 2097),
        ] {
            let photo = Photo {
                source: crate::decode::Source::Raster,
                width,
                height,
                pixels: vec![128; (width * height * 4) as usize],
                original: (width, height),
            };
            let fit = (1280. / width as f32).min(720. / height as f32);
            let mut timings = [const { Vec::new() }; 5];
            for _ in 0..7 {
                id += 1;
                for (k, scale) in [fit, fit, fit * 1.01, 0.38, 1.].into_iter().enumerate() {
                    let x = 640. - width as f32 * scale * 0.5;
                    let y = 360. - height as f32 * scale * 0.5;
                    let rect = [x, y, 1280. - x, 720. - y];
                    let start = Instant::now();
                    renderer.draw(
                        1280,
                        720,
                        Some(image(&photo, id, rect)),
                        k == 2 || k == 3,
                        PERIOD,
                        |rt| {
                            let pixel = bgr(rt, 640, 360).unwrap();
                            assert!(pixel[0].abs_diff(128) <= 2);
                        },
                    )?;
                    timings[k].push(start.elapsed().as_micros());
                }
            }
            let medians = timings.map(|mut values| {
                values.sort_unstable();
                values[3]
            });
            println!("{width}×{height} {medians:?}");
            if width == 6000 {
                // Repeated hold/release of Z after the full raster has arrived.
                id += 1;
                let mut times = [Vec::new(), Vec::new()];
                for pass in 0..16 {
                    for (samples, scale) in times.iter_mut().zip([fit, 1.]) {
                        let x = 640. - width as f32 * scale * 0.5;
                        let y = 360. - height as f32 * scale * 0.5;
                        let rect = [x, y, 1280. - x, 720. - y];
                        let start = Instant::now();
                        renderer.draw(
                            1280,
                            720,
                            Some(image(&photo, id, rect)),
                            false,
                            PERIOD,
                            |rt| assert!(bgr(rt, 640, 360).unwrap()[0].abs_diff(128) <= 2),
                        )?;
                        if pass > 0 {
                            samples.push(start.elapsed().as_micros());
                        }
                    }
                }
                let [overview, detail] = times.map(|mut values| {
                    values.sort_unstable();
                    values[7]
                });
                println!("24 MP repeated fit {overview} µs, actual pixels {detail} µs");
            }
        }
    }
    Ok(())
}
