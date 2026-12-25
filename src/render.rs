//! All HWND operations and all painting stay on the window thread.
//! Images and destination rectangles use physical pixels, even on HiDPI screens.
use crate::decode::Photo;
use std::{
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{E_INVALIDARG, E_OUTOFMEMORY, HWND, LPARAM, WPARAM},
        Graphics::{
            Direct2D::{Common::*, *},
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
        },
        UI::WindowsAndMessaging::{PostMessageW, WM_APP},
    },
    core::{Interface, Result},
};

pub const DEVICE_READY: u32 = WM_APP + 2;

#[derive(Clone, Copy)]
pub struct Image<'a> {
    pub photo: &'a Photo,
    pub id: u64,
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
    texture: Option<Texture>,
    staged: Option<Texture>,
    upgrade: Option<ID2D1HwndRenderTarget>,
    spare: Option<Texture>,
    scratch: [Vec<u8>; 2],
}

enum Warmup {
    Cold,
    Pending(Receiver<ID2D1Factory>),
    Done,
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
                let Ok(factory) =
                    D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_MULTI_THREADED, None)
                else {
                    return;
                };
                let props = D2D1_RENDER_TARGET_PROPERTIES {
                    r#type: D2D1_RENDER_TARGET_TYPE_HARDWARE,
                    pixelFormat: BGRA,
                    ..Default::default()
                };
                if factory.CreateDCRenderTarget(&props).is_ok() && tx.send(factory).is_ok() {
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
            texture: None,
            staged: None,
            upgrade: None,
            spare: None,
            scratch: Default::default(),
        })
    }

    pub fn set_matte(&mut self, light: bool) {
        self.light_matte = light;
    }

    pub fn warmed(&self) -> bool {
        matches!(self.gpu, Warmup::Done)
    }

    pub fn warm(&mut self) {
        if matches!(self.gpu, Warmup::Cold) {
            self.gpu = Warmup::start(unsafe { self.target.GetHwnd() });
        }
    }

    pub fn preparing(&self) -> bool {
        self.staged.is_some() || self.spare.as_ref().is_some_and(|t| !t.small_overview())
    }

    pub fn displaying(&self, id: u64) -> bool {
        self.texture.as_ref().is_some_and(|t| t.id == id)
    }

    fn check_device(&mut self, size: D2D_SIZE_U) {
        let Warmup::Pending(rx) = &self.gpu else {
            return;
        };
        let factory = match rx.try_recv() {
            Ok(factory) => factory,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.gpu = Warmup::Done;
                return;
            }
        };
        self.gpu = Warmup::Done;
        let hwnd = unsafe { self.target.GetHwnd() };
        if let Ok(rt) = target(&factory, D2D1_RENDER_TARGET_TYPE_HARDWARE, hwnd, size) {
            self.staged = None;
            self.upgrade = Some(rt);
        }
    }

    fn switch_device(&mut self) {
        if let Some(rt) = self.upgrade.take() {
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
        let scale = (goal[2] - goal[0]) / photo.width as f32;
        let level = sample_step(bytes / 4, scale, previous);
        if previous.is_none() {
            self.spare = None;
        }
        self.check_device(size);

        let replace = previous != Some(level) || self.upgrade.is_some();
        if !replace {
            // Reversing before a level change cancels the speculative work.
            if let Some(cancelled) = self.staged.take() {
                self.spare = Some(cancelled);
            }
        } else if (previous.is_none() && old.is_none())
            || (!moving && self.staged.is_none() && old.is_none() && self.upgrade.is_none())
        {
            // A different file/source must never show tiles from the old one.
            // Direct Fit/1:1 commands also keep their immediate response.
            self.staged = None;
            self.switch_device();
            self.texture = Some(Texture::new(&self.target, photo, id, level));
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
            let visible_scale = (rect[2] - rect[0]) / staged.size.width as f32;
            // Keep the sharper layer until the coarser pixels no longer
            // need enlargement, or until we would stall on exposed edges.
            // Never composite a partial layer, even over transparent images.
            if staged.covers(size, rect)
                && (!moving
                    || visible_scale <= 1.
                    || previous.is_none_or(|s| s >= level)
                    || (visible_scale <= 1.5 && !self.texture.as_ref().unwrap().covers(size, rect)))
            {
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
        shown.prepare(&self.target, source, size, rect, &mut self.scratch, None)
    }

    // Releasing a full layer can stall the driver just like creating one.
    // Reuse a small complete level on reversal. Drain larger ones in slices,
    // retaining the tile grid so even a partial level can be used again.
    fn trim_spare(&mut self, deadline: Instant) {
        if let Some(spare) = &mut self.spare
            && !spare.small_overview()
        {
            let mut released = 0;
            for tile in &mut spare.tiles {
                if tile.bitmap.is_some() {
                    tile.bitmap = None;
                    released += 1;
                    if released == 6 || Instant::now() >= deadline {
                        return;
                    }
                }
            }
            self.spare = None;
        }
    }

    pub fn fill_idle(
        &mut self,
        photo: &Photo,
        id: u64,
        [width, height]: [u32; 2],
        rect: [f32; 4],
        period: Duration,
    ) -> Result<bool> {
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
        next.prepare(device, photo, size, rect, &mut self.scratch, Some(deadline))?;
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
        if let Some(next) = &mut self.staged {
            let device = self.upgrade.as_ref().unwrap_or(&self.target);
            // Preload the larger field of view on zoom-out. On a long
            // zoom-in, avoid uploading the whole sensor for a tiny crop.
            let area = if smaller || (rect[2] - rect[0]) < next.size.width as f32 * 0.35 {
                goal
            } else {
                rect
            };
            next.trim(size, area, area);
            next.prepare(device, photo, size, area, &mut self.scratch, Some(deadline))?;
        }
        if smaller
            && Instant::now() < deadline
            && let Some(shown) = self.texture.as_mut().filter(|t| t.matches(image.id, photo))
        {
            // Fill the nearer ring first. During a fast zoom-out the final
            // viewport can be many times wider than the current one.
            let ahead = std::array::from_fn(|i| rect[i] + (goal[i] - rect[i]) * 0.35);
            shown.prepare(
                &self.target,
                photo,
                size,
                ahead,
                &mut self.scratch,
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
        let size = D2D_SIZE_U {
            width: w,
            height: h,
        };
        if let Some(frame) = image {
            self.select(frame, size, moving)?;
        } else {
            self.texture = None;
            self.staged = None;
            self.spare = None;
            self.upgrade = None;
        }
        // Finish every fallible upload before BeginDraw. EndDraw propagates
        // device loss to the caller, which discards this entire renderer.
        unsafe {
            if self.target.GetPixelSize() != size {
                self.target.Resize(&size)?;
            }
            self.target.BeginDraw();
            self.target.Clear(Some(&D2D1_COLOR_F {
                a: 1.,
                ..Default::default()
            }));
            if let (Some(texture), Some(Image { rect, .. })) = (&self.texture, image) {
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

// Separate promotion/demotion thresholds stop tiny wheel reversals and
// interactive window resizes from constantly rebuilding adjacent levels.
fn sample_step(area: u32, scale: f32, previous: Option<u32>) -> u32 {
    if let Some(step) = previous {
        let relative = scale * step as f32;
        if (0.35..0.94).contains(&relative) {
            return step;
        }
    }
    let mut step = 1;
    while scale * (step as f32) < 0.45 && area / (step * step) > 2_000_000 {
        step *= 2;
    }
    step
}

// Exact 2x2 average on premultiplied pixels. Replicate odd edges.
fn half(
    input: &[u8],
    width: usize,
    height: usize,
    pitch: usize,
    output: &mut Vec<u8>,
) -> Result<()> {
    let count = width.div_ceil(2) * height.div_ceil(2) * 4;
    if output.len() < count {
        output
            .try_reserve_exact(count - output.len())
            .map_err(|_| E_OUTOFMEMORY)?;
        output.resize(count, 0);
    }
    let stride = width * 4;
    for (y, dest) in output[..count]
        .chunks_exact_mut(width.div_ceil(2) * 4)
        .enumerate()
    {
        let top = &input[y * 2 * pitch..][..stride];
        let bottom = &input[(y * 2 + 1).min(height - 1) * pitch..][..stride];
        combine(top, bottom, dest);
        if width % 2 == 1 {
            let tail = dest.len() - 4;
            for ch in 0..4 {
                dest[tail + ch] =
                    ((top[stride - 4 + ch] as u16 + bottom[stride - 4 + ch] as u16 + 1) >> 1) as u8
            }
        }
    }
    Ok(())
}

// Keep the hot inner loop small enough for LLVM to vectorize.
#[inline(never)]
fn combine(top: &[u8], bottom: &[u8], dest: &mut [u8]) {
    for ((a, b), d) in top
        .as_chunks::<8>()
        .0
        .iter()
        .zip(bottom.as_chunks::<8>().0.iter())
        .zip(dest.as_chunks_mut::<4>().0.iter_mut())
    {
        for ch in 0..4 {
            d[ch] = ((a[ch] as u16 + b[ch] as u16 + a[ch + 4] as u16 + b[ch + 4] as u16 + 2) >> 2)
                as u8;
        }
    }
}

struct Texture {
    id: u64,
    source: (u32, u32),
    step: u32,
    size: D2D_SIZE_U,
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
        let limit = unsafe { target.GetMaximumBitmapSize() };
        let tile_size = if width.max(height) <= limit && photo.width * photo.height <= 2_100_000 {
            width.max(height)
        } else {
            // The indivisible unit of a staged upload is about 1 MP of
            // source data, including the CPU downsample for coarse levels.
            limit.min((1024 / step).max(128)).saturating_sub(8).max(1)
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
            size: D2D_SIZE_U { width, height },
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
            let r = t.padded;
            bytes += (r.right - r.left) * (r.bottom - r.top) * 4;
            t.bitmap.is_some() && bytes <= 64 * 1024 * 1024
        })
    }

    fn covers(&self, viewport: D2D_SIZE_U, rect: [f32; 4]) -> bool {
        self.tiles
            .iter()
            .all(|t| t.bitmap.is_some() || !t.visible(self.size, viewport, rect))
    }

    fn trim(&mut self, viewport: D2D_SIZE_U, rect: [f32; 4], goal: [f32; 4]) {
        if !self.small_overview() {
            // A small pan can repeatedly cross the same tile edge. Keep
            // recently visible neighbors without uploading anything extra.
            let mut reserve = 16 * 1024 * 1024;
            for tile in &mut self.tiles {
                if tile.bitmap.is_some()
                    && !tile.visible(self.size, viewport, rect)
                    && !tile.visible(self.size, viewport, goal)
                {
                    let p = tile.padded;
                    let bytes = (p.right - p.left) * (p.bottom - p.top) * 4;
                    let area = project(self.size, rect, tile.core);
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
        scratch: &mut [Vec<u8>; 2],
        deadline: Option<Instant>,
    ) -> Result<()> {
        for tile in &mut self.tiles {
            if tile.bitmap.is_none() && tile.visible(self.size, viewport, rect) {
                tile.upload(target, photo, self.step, scratch)?;
                if deadline.is_some_and(|end| Instant::now() >= end) {
                    break;
                }
            }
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
        let zoom = (rect[2] - rect[0]) / self.size.width as f32;
        let exact = zoom == 1.
            && rect[3] - rect[1] == self.size.height as f32
            && rect[0].fract() == 0.
            && rect[1].fract() == 0.;
        for tile in &self.tiles {
            let Some(bitmap) = &tile.bitmap else { continue };
            if !tile.visible(self.size, viewport, rect) {
                continue;
            }
            let dest = project(self.size, rect, tile.padded);
            let clip = project(self.size, rect, tile.core);
            // Duplicate border texels for filtering, but paint each output
            // pixel once. This also avoids doubling alpha at tile seams.
            unsafe {
                if self.tiles.len() > 1 {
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
                if self.tiles.len() > 1 {
                    rt.PopAxisAlignedClip();
                }
            }
        }
    }
}

fn project(size: D2D_SIZE_U, rect: [f32; 4], area: D2D_RECT_U) -> D2D_RECT_F {
    let [left, top, right, bottom] = rect;
    let sx = (right - left) / size.width as f32;
    let sy = (bottom - top) / size.height as f32;
    D2D_RECT_F {
        left: left + sx * area.left as f32,
        top: top + sy * area.top as f32,
        right: left + sx * area.right as f32,
        bottom: top + sy * area.bottom as f32,
    }
}

impl Tile {
    fn visible(&self, size: D2D_SIZE_U, viewport: D2D_SIZE_U, rect: [f32; 4]) -> bool {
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
    ) -> Result<()> {
        let D2D_RECT_U {
            left,
            top,
            right,
            bottom,
        } = self.padded;
        let x = left * step;
        let y = top * step;
        let offset = ((y * photo.width + x) * 4) as usize;
        let source = &photo.pixels[offset..];
        let mut width = (right * step).min(photo.width) - x;
        let mut height = (bottom * step).min(photo.height) - y;
        let mut pitch = photo.width * 4;
        for i in 0..step.trailing_zeros() {
            let [a, b] = &mut *scratch;
            let input = if i == 0 { source } else { a.as_slice() };
            half(input, width as usize, height as usize, pitch as usize, b)?;
            std::mem::swap(a, b);
            width = width.div_ceil(2);
            height = height.div_ceil(2);
            pitch = width * 4;
        }
        let pixels = if step == 1 {
            source
        } else {
            scratch[0].as_slice()
        };
        let size = D2D_SIZE_U { width, height };
        // Bounds are clipped to the validated, tightly packed source. Direct2D
        // copies each row synchronously, advancing by the *source* stride.
        self.bitmap = Some(unsafe {
            target.CreateBitmap(
                size,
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
mod tests {
    use super::*;
    use windows::{
        Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP},
        core::w,
    };

    fn image(photo: &Photo, id: u64, rect: [f32; 4]) -> Image<'_> {
        Image {
            photo,
            id,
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
    fn zoom_hysteresis_preserves_detail_at_one_to_one() {
        assert_eq!(sample_step(24_000_000, 0.18, None), 4);
        assert_eq!(sample_step(24_000_000, 0.43, Some(1)), 1);
        assert_eq!(sample_step(24_000_000, 0.46, Some(2)), 2);
        assert_eq!(sample_step(24_000_000, 1., Some(2)), 1);
        assert_eq!(sample_step(800_000, 0.02, None), 1);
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
                staged: None,
                upgrade: None,
                spare: None,
                scratch: Default::default(),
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
            }
        }
        Ok(())
    }
}
