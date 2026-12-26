//! All HWND operations and all painting stay on the window thread.
//! Images and destination rectangles use physical pixels, even on HiDPI screens.
mod rotation;
pub use rotation::Rotation;

use crate::decode::{Photo, half};
use std::{
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{E_INVALIDARG, HWND, LPARAM, WPARAM},
        Graphics::{
            Direct2D::{Common::*, *},
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
        },
        UI::WindowsAndMessaging::{PostMessageW, WM_APP},
    },
    core::{Interface, Result},
};

pub const DEVICE_READY: u32 = WM_APP + 2;
const SPARE_CROP_BYTES: u64 = 32 * 1024 * 1024;
const HANDOFF_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Copy)]
pub enum Layer {
    Fitted,
    Manual,
    // A full-density region with its own texture ID and a parent overview.
    Crop(u64),
}

#[derive(Clone, Copy)]
pub struct Image<'a> {
    pub photo: &'a Photo,
    pub id: u64,
    pub layer: Layer,
    pub rect: [f32; 4],
    pub goal: [f32; 4],
    // The immediately preceding generation, only for a same-photo refinement.
    pub preview: Option<&'a Photo>,
}

pub struct Renderer {
    target: ID2D1HwndRenderTarget,
    context: Option<ID2D1DeviceContext>,
    gpu: Warmup,
    light_matte: bool,
    rotation: Rotation,
    texture: Option<Texture>,
    staged: Option<Texture>,
    upgrade: Option<ID2D1HwndRenderTarget>,
    spare: Option<Texture>,
    uploads: Uploads,
}

enum Warmup {
    Cold,
    Pending(Receiver<Option<ID2D1Factory>>),
    Done,
}

#[derive(Default)]
struct Uploads {
    scratch: [Vec<u8>; 2],
    handoff: Option<Handoff>,
}

// Keep only the last filter pass of the initial software upload. A matching
// hardware target can consume those blocks once without reading the sensor-
// sized raster all over again. No copies and no cache for ordinary levels.
struct Handoff {
    id: u64,
    source: (u32, u32),
    step: u32,
    recording: bool,
    blocks: Vec<(D2D_RECT_U, Vec<u8>)>,
}

impl Handoff {
    fn first(layer: &Texture) -> Option<Self> {
        if layer.step < 4 || layer.source.0 * layer.source.1 < 16_000_000 {
            return None;
        }
        let mut remaining = HANDOFF_BYTES;
        let blocks = layer
            .tiles
            .iter()
            .map_while(|tile| {
                remaining = remaining.checked_sub(tile.bytes())?;
                Some((tile.padded, Vec::new()))
            })
            .collect();
        Some(Self {
            id: layer.id,
            source: layer.source,
            step: layer.step,
            recording: true,
            blocks,
        })
    }

    fn matches(&self, id: u64, source: (u32, u32), step: u32) -> bool {
        (self.id, self.source, self.step) == (id, source, step)
    }

    fn block(&mut self, i: usize, tile: &Tile) -> Option<&mut Vec<u8>> {
        let (padded, bytes) = self.blocks.get_mut(i)?;
        if *padded != tile.padded || (!self.recording && bytes.is_empty()) {
            return None;
        }
        if self.recording {
            // Optional retention must never turn an allocation miss into
            // a failed first paint. The ordinary scratch path still works.
            bytes.try_reserve_exact(tile.bytes() as usize).ok()?;
        }
        Some(bytes)
    }
}

const BGRA: D2D1_PIXEL_FORMAT = D2D1_PIXEL_FORMAT {
    format: DXGI_FORMAT_B8G8R8A8_UNORM,
    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
};

fn target(
    factory: &ID2D1Factory,
    kind: D2D1_RENDER_TARGET_TYPE,
    hwnd: HWND,
    size: D2D_SIZE_U,
) -> Result<ID2D1HwndRenderTarget> {
    // Fixed 96 DPI makes a render-target unit one physical pixel. The overlay
    // independently scales UI metrics with the current monitor's DPI.
    unsafe {
        factory.CreateHwndRenderTarget(
            &D2D1_RENDER_TARGET_PROPERTIES {
                r#type: kind,
                dpiX: 96.,
                dpiY: 96.,
                ..Default::default()
            },
            &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: size,
                presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
            },
        )
    }
}

impl Warmup {
    // Prime device creation on an unbound DC. Only a readiness notification
    // goes to the window, with all resources owned by the channel.
    // No worker waits on the message pump and the UI never joins this thread.
    fn start(hwnd: HWND) -> Self {
        let (tx, rx) = mpsc::channel();
        let window = hwnd.0 as usize;
        let worker = thread::Builder::new()
            .name("d2d".into())
            .spawn(move || unsafe {
                let props = D2D1_RENDER_TARGET_PROPERTIES {
                    r#type: D2D1_RENDER_TARGET_TYPE_HARDWARE,
                    pixelFormat: BGRA,
                    ..Default::default()
                };
                // Also signal an unavailable device so software-only hosts
                // retire the one-shot filter buffers immediately.
                let factory =
                    D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_MULTI_THREADED, None)
                        .ok()
                        .filter(|factory| factory.CreateDCRenderTarget(&props).is_ok());
                if tx.send(factory).is_ok() {
                    let _ =
                        PostMessageW(Some(HWND(window as _)), DEVICE_READY, WPARAM(0), LPARAM(0));
                }
            });
        if worker.is_ok() {
            Self::Pending(rx)
        } else {
            Self::Done
        }
    }
}

impl Renderer {
    pub fn new(hwnd: HWND, w: u32, h: u32, resume: bool) -> Result<Self> {
        let factory = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        // After minimization, a full-screen software copy can cost more than
        // the entire decoded photo. Let D2D restore the previous device class.
        let kind = if resume {
            D2D1_RENDER_TARGET_TYPE_DEFAULT
        } else {
            D2D1_RENDER_TARGET_TYPE_SOFTWARE
        };
        let target = target(
            &factory,
            kind,
            hwnd,
            D2D_SIZE_U {
                width: w.max(1),
                height: h.max(1),
            },
        )?;
        Ok(Self {
            context: target.cast().ok(),
            target,
            gpu: if resume { Warmup::Done } else { Warmup::Cold },
            light_matte: false,
            rotation: Rotation::default(),
            texture: None,
            staged: None,
            upgrade: None,
            spare: None,
            uploads: Default::default(),
        })
    }

    pub fn set_matte(&mut self, light: bool) {
        self.light_matte = light;
    }

    pub fn set_rotation(&mut self, rotation: Rotation) {
        self.rotation = rotation;
    }

    pub fn warmed(&self) -> bool {
        matches!(self.gpu, Warmup::Done)
    }

    pub fn warm(&mut self) {
        if matches!(self.gpu, Warmup::Cold) {
            self.gpu = Warmup::start(unsafe { self.target.GetHwnd() });
            if self.warmed() {
                self.uploads.handoff = None;
            }
        }
    }

    pub fn preparing(&self) -> bool {
        self.staged.is_some() || self.spare.as_ref().is_some_and(|t| !t.can_reuse())
    }

    // The worker used the same 2x2 filter as the first downsample pass.
    // Relabel the current overview in place so an idle trim can't flash
    // the image or force an upload on the next mouse movement.
    pub fn compact(&mut self, id: u64, photo: &Photo) {
        self.uploads.handoff = None;
        self.spare = None;
        self.staged = None;
        if let Some(layer) = self.texture.as_mut()
            && layer.id == id
            && layer.step >= 2
            && (layer.source.0.div_ceil(2), layer.source.1.div_ceil(2))
                == (photo.width, photo.height)
        {
            layer.source = (photo.width, photo.height);
            layer.step /= 2;
        }
    }

    pub fn displaying(&self, id: u64) -> bool {
        self.texture.as_ref().is_some_and(|t| t.id == id)
    }

    pub fn discard_spare(&mut self, id: u64) {
        if self.spare.as_ref().is_some_and(|t| t.id == id) {
            self.spare = None;
        }
    }

    fn check_device(&mut self, size: D2D_SIZE_U) {
        let Warmup::Pending(rx) = &self.gpu else {
            return;
        };
        let factory = match rx.try_recv() {
            Ok(Some(factory)) => factory,
            Err(TryRecvError::Empty) => return,
            Ok(None) | Err(TryRecvError::Disconnected) => {
                self.gpu = Warmup::Done;
                self.uploads.handoff = None;
                return;
            }
        };
        self.gpu = Warmup::Done;
        let hwnd = unsafe { self.target.GetHwnd() };
        if let Ok(rt) = target(&factory, D2D1_RENDER_TARGET_TYPE_HARDWARE, hwnd, size) {
            self.staged = None;
            self.upgrade = Some(rt);
        } else {
            self.uploads.handoff = None;
        }
    }

    fn switch_device(&mut self) {
        if let Some(rt) = self.upgrade.take() {
            self.uploads.handoff = None;
            self.spare = None;
            self.texture = None;
            self.context = rt.cast().ok();
            self.target = rt;
        }
    }

    // An idle device notification does not invalidate the visible photo.
    // Prepare the same level on the new device before asking for a paint.
    pub fn stage_device(&mut self, photo: &Photo, id: u64, [width, height]: [u32; 2]) -> bool {
        let Some(layer) = self.texture.as_ref().filter(|t| t.matches(id, photo)) else {
            return false;
        };
        let level = layer.step;
        self.check_device(D2D_SIZE_U { width, height });
        let Some(device) = &self.upgrade else {
            return false;
        };
        self.staged = Some(Texture::new(device, photo, id, level));
        true
    }

    fn select(&mut self, image: Image<'_>, size: D2D_SIZE_U, moving: bool) -> Result<()> {
        let Image {
            photo,
            id,
            layer,
            rect,
            goal,
            preview,
        } = image;
        let bytes = photo
            .width
            .checked_mul(photo.height)
            .and_then(|n| n.checked_mul(4));
        let Some(bytes) = bytes.filter(|&n| n != 0 && n as usize == photo.pixels.len()) else {
            return Err(E_INVALIDARG.into());
        };
        let current = self.texture.as_ref().filter(|t| t.matches(id, photo));
        let old = self.texture.as_ref().and_then(|t| {
            preview.filter(|p| t.id.checked_add(1) == Some(id) && t.matches(t.id, p))
        });
        let previous = current.map(|t| t.step);
        let span = goal[2] - goal[0];
        let scale = span / photo.width as f32;
        // A fit must look identical after a peek, a turn or a jump
        // back from 1:1. Only manual zoom needs a hysteresis band.
        let level = match layer {
            Layer::Fitted => fitted_step(photo, span),
            _ => sample_step(bytes / 4, scale, previous),
        };
        if self
            .uploads
            .handoff
            .as_ref()
            .is_some_and(|h| !h.matches(id, (photo.width, photo.height), level))
        {
            self.uploads.handoff = None;
        }
        if old.is_some() {
            self.spare = None;
        }
        let replace = previous != Some(level) || self.upgrade.is_some();
        if !replace {
            // Reversing before a level change cancels the speculative work.
            if let Some(cancelled) = self.staged.take() {
                self.spare = Some(cancelled);
            }
        } else if previous.is_none() && old.is_none() {
            // A different file/source must never show tiles from the old one.
            self.staged = None;
            self.switch_device();
            // The first Z frame shows the overview at 1:1. Its previous
            // fit texture is still valuable when the sharp crop arrives.
            // Texture IDs never cross files or different crops.
            let first = match self.spare.take() {
                Some(t) if t.step == level && t.matches(id, photo) => {
                    self.spare = self.texture.take().filter(Texture::can_reuse);
                    t
                }
                spare => {
                    if let Layer::Crop(parent) = layer {
                        self.spare = self
                            .texture
                            .take()
                            .into_iter()
                            .chain(spare)
                            .filter(|t| t.id == parent && t.can_reuse())
                            .max_by_key(|t| t.step);
                    }
                    Texture::new(&self.target, photo, id, level)
                }
            };
            if matches!(self.gpu, Warmup::Cold) {
                self.uploads.handoff = Handoff::first(&first);
            }
            self.texture = Some(first);
        } else if !moving && self.staged.is_none() && old.is_none() && self.upgrade.is_none() {
            // Z and the 0/1 shortcuts switch immediately. Reuse the last
            // crop or overview on this device and fill any holes before drawing.
            let next = self
                .spare
                .take()
                .filter(|t| t.matches(id, photo) && t.step == level)
                .unwrap_or_else(|| Texture::new(&self.target, photo, id, level));
            self.spare = self.texture.replace(next);
        } else {
            let wanted = |t: &Texture| t.matches(id, photo) && t.step == level;
            if !self.staged.as_ref().is_some_and(wanted) {
                self.staged = if self.upgrade.is_none() && self.spare.as_ref().is_some_and(wanted) {
                    self.spare.take()
                } else {
                    let device = self.upgrade.as_ref().unwrap_or(&self.target);
                    Some(Texture::new(device, photo, id, level))
                };
            }
            let staged = self.staged.as_ref().unwrap();
            let visible_scale = (rect[2] - rect[0]) / staged.extent.width;
            let ready = staged.covers(size, rect);
            let coarser = previous.is_some_and(|s| s < level);
            // A skipped animation frame can expose tens of megapixels in
            // the outgoing 1:1 layer. If the overview will cost much less,
            // finish its visible tiles below instead. Never mix partial
            // layers, and never apply this shortcut across generations.
            let exposed = coarser && visible_scale <= 1.5 && {
                let old = self.texture.as_ref().unwrap().missing_bytes(size, rect);
                (ready && old != 0)
                    || (old > 8 * 1024 * 1024 && staged.missing_bytes(size, rect) * 2 < old)
            };
            if exposed || (ready && (!moving || visible_scale <= 1. || !coarser)) {
                self.switch_device();
                self.spare = self.texture.take().filter(|t| t.id == id);
                self.texture = self.staged.take();
            }
        }

        let shown = self.texture.as_mut().unwrap();
        let source = if shown.id == id {
            photo
        } else {
            old.ok_or(E_INVALIDARG)?
        };
        shown.trim(size, rect, goal);
        shown.prepare(&self.target, source, size, rect, &mut self.uploads, None)
    }

    // Releasing a full layer can stall the driver just like creating one.
    // Reuse a small level on reversal. Drain larger ones in slices,
    // retaining the tile grid so even a partial level can be used again.
    fn trim_spare(&mut self, deadline: Instant) {
        if let Some(spare) = &mut self.spare
            && !spare.can_reuse()
        {
            let mut released = 0;
            let mut bytes = spare.resident_bytes();
            for tile in &mut spare.tiles {
                if tile.bitmap.is_some() {
                    bytes -= tile.bytes();
                    tile.bitmap = None;
                    released += 1;
                    // A 3x3 crop can be a single tile above the cap. Stop
                    // as soon as it fits so the next Z reuses the rest.
                    if bytes <= SPARE_CROP_BYTES || released == 6 || Instant::now() >= deadline {
                        return;
                    }
                }
            }
        }
    }

    pub fn fill_idle(
        &mut self,
        photo: &Photo,
        id: u64,
        screen: [u32; 2],
        rect: [f32; 4],
        period: Duration,
    ) -> Result<bool> {
        let rect = self.rotation.unproject(rect, screen);
        let [width, height] = self.rotation.viewport(screen);
        let size = D2D_SIZE_U { width, height };
        let deadline = Instant::now() + (period / 2).min(Duration::from_millis(5));
        let Some(next) = self
            .staged
            .as_mut()
            .filter(|t| t.matches(id, photo) && !t.covers(size, rect))
        else {
            self.trim_spare(deadline);
            return Ok(self.staged.is_none() && self.preparing());
        };
        let device = self.upgrade.as_ref().unwrap_or(&self.target);
        next.prepare(device, photo, size, rect, &mut self.uploads, Some(deadline))?;
        Ok(true)
    }

    // Spend only a fraction of a frame on future tiles, after submitting
    // the visible pose. Never synchronously drain the queue on mouse-up.
    fn prepare_next(&mut self, image: Image<'_>, size: D2D_SIZE_U, period: Duration) -> Result<()> {
        let Image {
            photo, rect, goal, ..
        } = image;
        let budget = (period / 3).min(Duration::from_millis(5));
        let deadline = Instant::now() + budget;
        let smaller = goal[2] - goal[0] < rect[2] - rect[0];
        let ahead = std::array::from_fn(|i| rect[i] + (goal[i] - rect[i]) * 0.35);
        if let Some(next) = &mut self.staged {
            let device = self.upgrade.as_ref().unwrap_or(&self.target);
            // On zoom-out the incoming layer must cover the *next* pose
            // before the corners of the final, much larger field of view.
            // On zoom-in avoid uploading the whole sensor for a tiny crop.
            let area = if smaller {
                ahead
            } else if rect[2] - rect[0] < next.extent.width * 0.35 {
                goal
            } else {
                rect
            };
            next.trim(size, area, goal);
            next.prepare(device, photo, size, area, &mut self.uploads, Some(deadline))?;
            if smaller && Instant::now() < deadline {
                next.prepare(device, photo, size, goal, &mut self.uploads, Some(deadline))?;
            }
        }
        if smaller
            && Instant::now() < deadline
            && let Some(shown) = self.texture.as_mut().filter(|t| t.matches(image.id, photo))
        {
            shown.prepare(
                &self.target,
                photo,
                size,
                ahead,
                &mut self.uploads,
                Some(deadline),
            )?;
        }
        if Instant::now() < deadline {
            self.trim_spare(deadline);
        }
        Ok(())
    }

    pub fn draw(
        &mut self,
        w: u32,
        h: u32,
        image: Option<Image<'_>>,
        moving: bool,
        period: Duration,
        overlay: impl FnOnce(&ID2D1HwndRenderTarget),
    ) -> Result<()> {
        if w == 0 || h == 0 {
            return Ok(());
        }
        let physical = D2D_SIZE_U {
            width: w,
            height: h,
        };
        let screen = [w, h];
        let [width, height] = self.rotation.viewport(screen);
        let size = D2D_SIZE_U { width, height };
        let image = image.map(|frame| Image {
            rect: self.rotation.unproject(frame.rect, screen),
            goal: self.rotation.unproject(frame.goal, screen),
            ..frame
        });
        if let Some(frame) = image {
            self.check_device(physical);
            self.select(frame, size, moving)?;
        } else {
            self.uploads.handoff = None;
            self.texture = None;
            self.staged = None;
            self.spare = None;
            // A failed open can interrupt a staged device upload. There
            // is no old image to preserve and warmup only runs once.
            self.switch_device();
        }
        // Finish every fallible upload before BeginDraw. EndDraw propagates
        // device loss to the caller, which discards this entire renderer.
        unsafe {
            if self.target.GetPixelSize() != physical {
                self.target.Resize(&physical)?;
            }
            self.target.BeginDraw();
            self.target.Clear(Some(&D2D1_COLOR_F {
                a: 1.,
                ..Default::default()
            }));
            if let (Some(texture), Some(Image { rect, .. })) = (&self.texture, image) {
                let rotated = self.rotation != Rotation::default();
                if rotated {
                    self.target.SetTransform(&self.rotation.matrix(screen));
                }
                if self.light_matte {
                    let [left, top, right, bottom] = rect;
                    self.target.PushAxisAlignedClip(
                        &D2D_RECT_F {
                            left,
                            top,
                            right,
                            bottom,
                        },
                        D2D1_ANTIALIAS_MODE_ALIASED,
                    );
                    self.target.Clear(Some(&D2D1_COLOR_F {
                        r: 1.,
                        g: 1.,
                        b: 1.,
                        a: 1.,
                    }));
                    self.target.PopAxisAlignedClip();
                }
                texture.paint(&self.target, self.context.as_ref(), size, rect, moving);
                if rotated {
                    self.target
                        .SetTransform(&windows_numerics::Matrix3x2::identity());
                }
            }
            overlay(&self.target);
            self.target.EndDraw(None, None)?;
        }
        if let Some(frame) = image {
            self.prepare_next(frame, size, period)?;
        }
        Ok(())
    }
}

fn fitted_step(photo: &Photo, span: f32) -> u32 {
    if let Some((w, h)) = photo.half_canvas() {
        // Use the same original pixel grid and the same deepest level
        // whether the decoder has already done the first reduction or not.
        (sample_step(w * h, span / w as f32, None) / 2).max(1)
    } else {
        sample_step(photo.width * photo.height, span / photo.width as f32, None)
    }
}

// Separate promotion/demotion thresholds stop tiny wheel reversals and
// interactive window resizes from constantly rebuilding adjacent levels.
fn sample_step(area: u32, scale: f32, previous: Option<u32>) -> u32 {
    // On smaller photos let Direct2D keep more of the source. Very deep
    // minification still needs a low pass, especially during motion when
    // a handful of linear samples can alias fine lines into broad bands.
    let large = |step| area / (step * step) > 2_000_000;
    if let Some(step) = previous {
        let relative = scale * step as f32;
        let lower = if large(step) { 0.35 } else { 0.20 };
        let upper = if step > 1 && !large(step / 2) {
            0.52
        } else {
            0.94
        };
        if (lower..upper).contains(&relative) {
            return step;
        }
    }
    let mut step = 1;
    while step < 16 {
        let threshold = if large(step) { 0.45 } else { 0.24 };
        if scale * step as f32 >= threshold {
            break;
        }
        step *= 2;
    }
    step
}

struct Texture {
    id: u64,
    source: (u32, u32),
    step: u32,
    // Exact span in layer texels. A repeated edge texel covers only the
    // fraction inside the original image, never a stretch of every texel.
    extent: D2D_SIZE_F,
    tiles: Vec<Tile>,
}

struct Tile {
    core: D2D_RECT_U,
    padded: D2D_RECT_U,
    bitmap: Option<ID2D1Bitmap>,
}

impl Texture {
    fn new(target: &ID2D1HwndRenderTarget, photo: &Photo, id: u64, step: u32) -> Self {
        let (width, height) = (photo.width.div_ceil(step), photo.height.div_ceil(step));
        // Keep the same partition as the full raster. A different tile
        // origin changes the phase of Direct2D's high-quality filter, even
        // with identical texels. Include the first reduction done at load.
        let (span, divisor) = match photo.half_canvas() {
            Some(canvas) => (canvas, step * 2),
            None => ((photo.width, photo.height), step),
        };
        // A broken target reporting a tiny limit must not turn a large
        // picture into millions of descriptors. CreateBitmap still reports
        // any unsupported request through the normal device retry path.
        let limit = unsafe { target.GetMaximumBitmapSize() }.max(64);
        let tile_size = if width.max(height) <= limit && span.0 * span.1 <= 2_100_000 {
            width.max(height)
        } else {
            // The indivisible unit of a staged upload is about 1 MP of
            // source data, including the CPU downsample for coarse levels.
            limit.min(1024 / divisor).saturating_sub(8).max(1)
        };
        let mut tiles = Vec::new();
        for top in (0..height).step_by(tile_size as usize) {
            for left in (0..width).step_by(tile_size as usize) {
                let right = (left + tile_size).min(width);
                let bottom = (top + tile_size).min(height);
                let tile = Tile {
                    core: D2D_RECT_U {
                        left,
                        top,
                        right,
                        bottom,
                    },
                    padded: D2D_RECT_U {
                        left: left.saturating_sub(4),
                        top: top.saturating_sub(4),
                        right: (right + 4).min(width),
                        bottom: (bottom + 4).min(height),
                    },
                    bitmap: None,
                };
                tiles.push(tile);
            }
        }
        Self {
            id,
            source: (photo.width, photo.height),
            step,
            extent: D2D_SIZE_F {
                width: span.0 as f32 / divisor as f32,
                height: span.1 as f32 / divisor as f32,
            },
            tiles,
        }
    }

    fn matches(&self, id: u64, photo: &Photo) -> bool {
        self.id == id && self.source == (photo.width, photo.height)
    }

    // Keep at most one complete, inexpensive overview for a reversal. It
    // must fit the cap including filter padding, even with very thin tiles.
    fn small_overview(&self) -> bool {
        let mut bytes = 0;
        self.tiles.iter().all(|t| {
            bytes += t.bytes();
            t.bitmap.is_some() && bytes <= 64 * 1024 * 1024
        })
    }

    fn can_reuse(&self) -> bool {
        // Keep only one alternate level. A 1:1 crop is often just a few
        // resident tiles even when the entire photo is hundreds of MiB.
        self.small_overview() || self.resident_bytes() <= SPARE_CROP_BYTES
    }

    fn resident_bytes(&self) -> u64 {
        self.tiles
            .iter()
            .filter(|t| t.bitmap.is_some())
            .map(Tile::bytes)
            .sum()
    }

    fn covers(&self, viewport: D2D_SIZE_U, rect: [f32; 4]) -> bool {
        self.tiles
            .iter()
            .all(|t| t.bitmap.is_some() || !t.visible(self.extent, viewport, rect))
    }

    fn missing_bytes(&self, viewport: D2D_SIZE_U, rect: [f32; 4]) -> u64 {
        self.tiles
            .iter()
            .filter(|t| t.bitmap.is_none() && t.visible(self.extent, viewport, rect))
            .map(Tile::bytes)
            .sum()
    }

    fn trim(&mut self, viewport: D2D_SIZE_U, rect: [f32; 4], goal: [f32; 4]) {
        if !self.small_overview() {
            // A small pan can repeatedly cross the same tile edge. Keep
            // recently visible neighbors without uploading anything extra.
            let mut reserve = 16 * 1024 * 1024;
            for tile in &mut self.tiles {
                if tile.bitmap.is_some()
                    && !tile.visible(self.extent, viewport, rect)
                    && !tile.visible(self.extent, viewport, goal)
                {
                    let bytes = tile.bytes();
                    let area = project(self.extent, rect, tile.core);
                    if bytes <= reserve
                        && area.right > -32.
                        && area.bottom > -32.
                        && area.left < viewport.width as f32 + 32.
                        && area.top < viewport.height as f32 + 32.
                    {
                        reserve -= bytes;
                        continue;
                    }
                    tile.bitmap = None;
                }
            }
        }
    }

    fn prepare(
        &mut self,
        target: &ID2D1HwndRenderTarget,
        photo: &Photo,
        viewport: D2D_SIZE_U,
        rect: [f32; 4],
        uploads: &mut Uploads,
        deadline: Option<Instant>,
    ) -> Result<()> {
        let mut handoff = uploads
            .handoff
            .as_mut()
            .filter(|h| h.matches(self.id, self.source, self.step));
        for (i, tile) in self.tiles.iter_mut().enumerate() {
            if tile.bitmap.is_none() && tile.visible(self.extent, viewport, rect) {
                let block = handoff.as_deref_mut().and_then(|h| h.block(i, tile));
                tile.upload(target, photo, self.step, &mut uploads.scratch, block)?;
                if deadline.is_some_and(|end| Instant::now() >= end) {
                    break;
                }
            }
        }
        if let Some(handoff) = handoff {
            handoff.recording = false;
        }
        Ok(())
    }

    fn paint(
        &self,
        rt: &ID2D1HwndRenderTarget,
        context: Option<&ID2D1DeviceContext>,
        viewport: D2D_SIZE_U,
        rect: [f32; 4],
        moving: bool,
    ) {
        let zoom = (rect[2] - rect[0]) / self.extent.width;
        let exact = zoom == 1.
            && rect[3] - rect[1] == self.extent.height
            && rect[0].fract() == 0.
            && rect[1].fract() == 0.;
        let needs_clip = self.tiles.len() > 1
            || self.extent.width.fract() != 0.
            || self.extent.height.fract() != 0.;
        for tile in &self.tiles {
            let Some(bitmap) = &tile.bitmap else { continue };
            if !tile.visible(self.extent, viewport, rect) {
                continue;
            }
            let dest = project(self.extent, rect, tile.padded);
            // Duplicate border texels for filtering, but paint each output
            // pixel once. This also avoids doubling alpha at tile seams.
            unsafe {
                if needs_clip {
                    let mut clip = project(self.extent, rect, tile.core);
                    clip.right = clip.right.min(rect[2]);
                    clip.bottom = clip.bottom.min(rect[3]);
                    rt.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED);
                }
                if exact || zoom >= 8. {
                    rt.DrawBitmap(
                        bitmap,
                        Some(&dest),
                        1.,
                        D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                        None,
                    );
                } else if let Some(dc) = context {
                    let mode = match (moving, zoom < 1.) {
                        (true, true) => D2D1_INTERPOLATION_MODE_MULTI_SAMPLE_LINEAR,
                        (true, false) => D2D1_INTERPOLATION_MODE_LINEAR,
                        (false, true) => D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                        (false, false) => D2D1_INTERPOLATION_MODE_CUBIC,
                    };
                    dc.DrawBitmap(bitmap, Some(&dest), 1., mode, None, None);
                } else {
                    rt.DrawBitmap(
                        bitmap,
                        Some(&dest),
                        1.,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                }
                if needs_clip {
                    rt.PopAxisAlignedClip();
                }
            }
        }
    }
}

fn project(size: D2D_SIZE_F, rect: [f32; 4], area: D2D_RECT_U) -> D2D_RECT_F {
    let [left, top, right, bottom] = rect;
    let sx = (right - left) / size.width;
    let sy = (bottom - top) / size.height;
    D2D_RECT_F {
        left: left + sx * area.left as f32,
        top: top + sy * area.top as f32,
        // Preserve the independently rounded far edge during a deep pan.
        right: if area.right as f32 == size.width {
            right
        } else {
            left + sx * area.right as f32
        },
        bottom: if area.bottom as f32 == size.height {
            bottom
        } else {
            top + sy * area.bottom as f32
        },
    }
}

impl Tile {
    fn bytes(&self) -> u64 {
        let p = self.padded;
        u64::from(p.right - p.left) * u64::from(p.bottom - p.top) * 4
    }

    fn visible(&self, size: D2D_SIZE_F, viewport: D2D_SIZE_U, rect: [f32; 4]) -> bool {
        let area = project(size, rect, self.core);
        area.right > 0.
            && area.bottom > 0.
            && area.left < viewport.width as f32
            && area.top < viewport.height as f32
    }

    fn upload(
        &mut self,
        target: &ID2D1HwndRenderTarget,
        photo: &Photo,
        step: u32,
        scratch: &mut [Vec<u8>; 2],
        mut transfer: Option<&mut Vec<u8>>,
    ) -> Result<()> {
        let D2D_RECT_U {
            left,
            top,
            right,
            bottom,
        } = self.padded;
        if let Some(bytes) = transfer.as_deref_mut().filter(|v| !v.is_empty()) {
            return self.copy(target, &std::mem::take(bytes), (right - left) * 4);
        }
        let x = left * step;
        let y = top * step;
        let offset = ((y * photo.width + x) * 4) as usize;
        let source = &photo.pixels[offset..];
        let mut width = (right * step).min(photo.width) - x;
        let mut height = (bottom * step).min(photo.height) - y;
        let mut pitch = photo.width * 4;
        let passes = step.trailing_zeros();
        for i in 0..passes {
            let [a, b] = &mut *scratch;
            let input = if i == 0 { source } else { a.as_slice() };
            if i + 1 == passes
                && let Some(saved) = transfer.as_deref_mut()
            {
                half(
                    input,
                    width as usize,
                    height as usize,
                    pitch as usize,
                    saved,
                )?;
            } else {
                half(input, width as usize, height as usize, pitch as usize, b)?;
                std::mem::swap(a, b);
            }
            width = width.div_ceil(2);
            height = height.div_ceil(2);
            pitch = width * 4;
        }
        let pixels = if step == 1 {
            source
        } else if let Some(bytes) = transfer {
            bytes
        } else {
            scratch[0].as_slice()
        };
        self.copy(target, pixels, pitch)?;
        // The first pass of the next tile is always the largest and
        // writes to slot 1. An odd number of scratch passes swaps it out.
        if scratch[0].capacity() > scratch[1].capacity() {
            scratch.swap(0, 1);
        }
        Ok(())
    }

    fn copy(&mut self, target: &ID2D1HwndRenderTarget, pixels: &[u8], pitch: u32) -> Result<()> {
        let width = self.padded.right - self.padded.left;
        let height = self.padded.bottom - self.padded.top;
        if pitch < width * 4 || pixels.len() < ((height - 1) * pitch + width * 4) as usize {
            return Err(E_INVALIDARG.into());
        }
        // Bounds are clipped to the validated, tightly packed source. Direct2D
        // copies each row synchronously, advancing by the *source* stride.
        self.bitmap = Some(unsafe {
            target.CreateBitmap(
                D2D_SIZE_U { width, height },
                Some(pixels.as_ptr().cast()),
                pitch,
                &D2D1_BITMAP_PROPERTIES {
                    pixelFormat: BGRA,
                    dpiX: 96.,
                    dpiY: 96.,
                },
            )?
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests;
