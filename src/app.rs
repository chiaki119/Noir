use crate::{
    decode::{Photo, Source},
    lang::tr,
    loader::Loader,
    raw::{self, Mode},
    render::Renderer,
    ui::{Action, Edge, Fonts, Layout, Overlay, percent},
    view::View,
};
use std::{path::PathBuf, sync::Arc, time::Instant};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::InvalidateRect,
        UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
    },
    core::{HSTRING, Result},
};

const ZOOM: usize = 1;
const TOAST: usize = 2;
const CHROME: usize = 3;
const BUSY: usize = 4;
const CURSOR: usize = 5;

#[derive(Clone, Copy, PartialEq)]
enum Load {
    Idle,
    Opening,
    // The target path is unchanged and the previous rendition is visible.
    Switching,
    Refining,
    // Leave a usable preview on screen if the source file disappeared.
    PreviewOnly,
}

pub struct App {
    hwnd: HWND,
    loader: Loader,
    photo: Option<Arc<Photo>>,
    generation: u64,
    renderer: Option<Renderer>,
    resume: bool,
    fonts: Option<Fonts>,
    retry: bool,
    pub view: View,
    pub restore: Option<WINDOWPLACEMENT>,
    pub drag: Option<[f64; 2]>,
    pub pressed: Option<Action>,
    pub hover: Option<Action>,
    pub edge: Edge,
    fade_start: Option<Instant>,
    pub hidden: bool,
    pub size: [u32; 2],
    pub dpi: f32,
    title: String,
    error: Option<String>,
    info: bool,
    busy: bool,
    load: Load,
    pub light: bool,
    toast: bool,
    show_source: bool,
    started: Instant,
    measured: Option<(std::fs::File, u64)>,
}

impl App {
    pub fn new(hwnd: HWND, started: Instant) -> Self {
        Self {
            hwnd,
            loader: Loader::new(hwnd),
            photo: None,
            generation: 0,
            renderer: None,
            resume: false,
            fonts: None,
            retry: false,
            view: View::default(),
            restore: None,
            drag: None,
            pressed: None,
            hover: None,
            edge: Edge::None,
            fade_start: None,
            hidden: false,
            size: [0, 0],
            dpi: 1.,
            title: String::new(),
            error: None,
            info: false,
            busy: false,
            load: Load::Idle,
            light: false,
            toast: false,
            show_source: false,
            started,
            measured: std::env::var_os("NOIR_TIMINGS")
                .and_then(|p| {
                    std::fs::OpenOptions::new()
                        .append(true)
                        .create(true)
                        .open(p)
                        .ok()
                })
                .map(|file| (file, u64::MAX)),
        }
    }

    pub fn layout(&self) -> Layout {
        Layout {
            w: self.size[0] as f32 / self.dpi,
            h: self.size[1] as f32 / self.dpi,
            dpi: self.dpi,
            empty: self.photo.is_none(),
            full: self.restore.is_some(),
            max: unsafe { IsZoomed(self.hwnd).as_bool() },
            edge: self.edge,
        }
    }

    pub fn resize(&mut self) {
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut r);
            self.dpi = GetDpiForWindow(self.hwnd).max(96) as f32 / 96.;
        }
        if r.right > 0 && r.bottom > 0 {
            self.size = [r.right as u32, r.bottom as u32];
            self.loader.set_viewport(self.size[0], self.size[1]);
            self.view.resize(self.size[0], self.size[1]);
            self.redraw();
        }
    }

    pub fn redraw(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn minimize(&mut self) {
        // Keep the decoded photo, but release back buffers, driver caches and tiles.
        if let Some(renderer) = self.renderer.take() {
            self.resume = renderer.warmed();
        }
        self.view.stop();
        self.cancel(ZOOM);
        self.hover = None;
        self.edge = Edge::None;
    }
    fn arm(&self, id: usize, ms: u32) {
        unsafe {
            SetTimer(Some(self.hwnd), id, ms, None);
        }
    }
    fn cancel(&self, id: usize) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), id);
        }
    }

    fn pending(&mut self) {
        self.load = Load::Opening;
        self.show_source = false;
        self.busy = false;
        self.toast = false;
        self.error = None;
        self.arm(BUSY, 220);
        self.title = self
            .loader
            .path()
            .and_then(|p| p.file_name())
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        unsafe {
            let _ = SetWindowTextW(
                self.hwnd,
                &HSTRING::from(format!("{}  —  Noir", self.title)),
            );
        }
    }

    pub fn open(&mut self, path: PathBuf) {
        self.loader.open(path);
        self.pending();
        self.redraw();
    }

    pub fn poll(&mut self) {
        let old = self.loader.path().map(ToOwned::to_owned);
        let event = self.loader.poll();
        if old.as_deref() != self.loader.path() {
            self.pending();
        }
        if let Some(result) = event {
            let refining = self.load == Load::Refining;
            let same_file = matches!(self.load, Load::Refining | Load::Switching);
            self.load = Load::Idle;
            self.cancel(BUSY);
            self.busy = false;
            if !same_file {
                self.drag = None;
                self.toast = false;
            }
            self.error = None;
            match result {
                Ok(photo) => {
                    // Keep the camera in full-detail coordinates. A higher
                    // resolution raster must not move the user's focal point.
                    if !same_file
                        || self
                            .photo
                            .as_ref()
                            .is_none_or(|old| old.original != photo.original)
                    {
                        self.drag = None;
                        let (w, h) = photo.canvas_size();
                        self.view.reset(w, h);
                    }
                    self.generation += 1;
                    self.photo = Some(photo);
                    if self.show_source && !refining {
                        self.toast = true;
                        self.arm(TOAST, 1200);
                    }
                }
                Err(_) if refining => {
                    self.load = Load::PreviewOnly;
                    self.toast = true;
                    self.arm(TOAST, 2500);
                }
                Err(message) => {
                    self.drag = None;
                    self.generation += 1;
                    self.photo = None;
                    self.error = Some(message);
                }
            }
        }
        self.redraw();
    }

    fn request_detail(&mut self) {
        if self.load != Load::Idle {
            return;
        }
        let Some(p) = &self.photo else { return };
        if p.needs_detail(self.view.target_scale()) {
            self.load = Load::Refining;
            self.loader.refine();
            self.arm(BUSY, 300);
        }
    }

    pub fn raw_mode(&self) -> Option<Mode> {
        self.loader
            .path()
            .filter(|p| raw::is_raw(p))
            .map(|_| self.loader.mode())
    }

    pub fn action(&mut self, a: Action) {
        use Action::*;
        match a {
            First | Last | Prev | Next => {
                let old = self.loader.path().map(ToOwned::to_owned);
                self.loader.step(match a {
                    First => i32::MIN,
                    Last => i32::MAX,
                    Prev => -1,
                    _ => 1,
                });
                if old.as_deref() != self.loader.path() {
                    self.pending();
                }
            }
            Develop | Camera => {
                let mode = if a == Develop {
                    Mode::Develop
                } else {
                    Mode::Camera
                };
                let same_file = self.load != Load::Opening && self.photo.is_some();
                let detail = same_file && !self.view.fitted() && self.view.target_scale() > 0.40;
                if self.loader.set_mode(mode, detail) {
                    self.pending();
                    if same_file {
                        self.load = Load::Switching;
                    }
                    self.show_source = true;
                    self.redraw();
                }
            }
            Reload => {
                if let Some(path) = self.loader.path() {
                    self.open(path.to_owned());
                }
            }
            Info => {
                self.info = !self.info;
                self.redraw();
            }
            Matte => {
                self.light = !self.light;
                self.redraw();
            }
            Minus | Plus => self.zoom(if a == Plus { 1. } else { -1. }, self.view.center()),
            Fit | Actual if self.photo.is_some() => {
                if a == Fit {
                    self.view.fit();
                } else {
                    self.view.actual(self.view.center());
                }
                self.feedback();
            }
            _ => {}
        }
    }

    /// A held key is a request to browse continuously, not to skip a precise
    /// count of files. Don't cancel every frame when auto-repeat is faster than
    /// the decoder. Discrete key presses still supersede work immediately.
    pub fn repeating_step(&mut self, direction: Action) {
        if !matches!(self.load, Load::Opening | Load::Switching) {
            self.action(direction);
        }
    }

    pub fn zoom(&mut self, steps: f64, at: [f64; 2]) {
        if self.photo.is_none() {
            return;
        }
        let active = self.view.animating();
        self.view.wheel(steps, at);
        if !active {
            self.arm(ZOOM, 10);
        }
        self.feedback();
    }

    pub fn feedback(&mut self) {
        self.show_source = false;
        self.toast = true;
        self.arm(TOAST, 720);
        self.redraw();
    }

    pub fn motion(&mut self, point: [f64; 2]) {
        self.wake();
        if let Some([x, y]) = self.drag {
            self.view.pan(point[0] - x, point[1] - y);
            self.drag = Some(point);
            self.redraw();
            return;
        }
        let [x, y] = point.map(|v| v as f32 / self.dpi);
        let old = (self.edge, self.hover);
        let fading = self.fade_start.take().is_some();
        let h = self.layout().h;
        self.edge = if y <= 40. {
            Edge::Top
        } else if y > h - 72. {
            Edge::Bottom
        } else {
            Edge::None
        };
        self.hover = self.layout().hit(x, y);
        if self.edge != Edge::None && self.photo.is_some() {
            self.arm(CHROME, 1750);
        }
        if fading || old != (self.edge, self.hover) {
            self.redraw();
        }
    }

    fn chrome_opacity(&self) -> f32 {
        let elapsed = self
            .fade_start
            .map_or(0., |start| start.elapsed().as_secs_f32());
        let t = (elapsed / 0.14).clamp(0., 1.);
        1. - t * t * (3. - 2. * t)
    }

    pub fn wake(&mut self) {
        self.hidden = false;
        if self.restore.is_some() {
            self.arm(CURSOR, 1900);
        }
    }

    pub fn timer(&mut self, id: usize) {
        if id != ZOOM {
            self.cancel(id);
        }
        match id {
            ZOOM => {
                self.view.advance(Instant::now());
                if !self.view.animating() {
                    self.cancel(id);
                }
            }
            TOAST => self.toast = false,
            CHROME => {
                if self.edge == Edge::None || self.photo.is_none() {
                    self.fade_start = None;
                    return;
                }
                if self.pressed.is_some() {
                    self.arm(CHROME, 1750);
                    return;
                }
                self.fade_start.get_or_insert_with(Instant::now);
                if self.chrome_opacity() > 0. {
                    self.arm(CHROME, 16);
                } else {
                    self.fade_start = None;
                    self.edge = Edge::None;
                    self.hover = None;
                }
            }
            BUSY => {
                self.busy = matches!(self.load, Load::Opening | Load::Switching | Load::Refining)
            }
            CURSOR => {
                if self.restore.is_some()
                    && self.drag.is_none()
                    && unsafe { GetForegroundWindow() } == self.hwnd
                {
                    self.hidden = true;
                    unsafe {
                        SetCursor(None);
                    }
                }
            }
            _ => return,
        }
        self.redraw();
    }

    fn info_line(&self) -> Option<String> {
        let photo = self.photo.as_ref()?;
        if !self.info || self.load == Load::Opening {
            return None;
        }
        let pos = self
            .loader
            .position()
            .filter(|&(_, n)| n > 1)
            .map(|(i, n)| format!("{i}/{n}    ·    "))
            .unwrap_or_default();
        let (w, h) = photo.original;
        let reduced = if (w, h) != photo.canvas_size() {
            let (cw, ch) = photo.canvas_size();
            format!("   {} {cw} × {ch}", tr("limit", "上限"))
        } else {
            String::new()
        };
        let ext = self
            .loader
            .path()?
            .extension()
            .unwrap_or_default()
            .to_string_lossy()
            .to_uppercase();
        let label = match photo.source {
            Source::Camera => tr("Camera JPEG", "相机 JPEG"),
            Source::Sensor => tr("RAW", "RAW 显影"),
            Source::Raster => "",
        };
        let compact = self.size[0] as f32 / self.dpi < 520.;
        let raster = if photo.is_preview() && compact {
            format!("{}×{} / ", photo.width, photo.height)
        } else if photo.is_preview() {
            format!("{} × {} / ", photo.width, photo.height)
        } else {
            String::new()
        };
        let source = if label.is_empty() {
            ext
        } else if compact {
            label.to_owned()
        } else {
            format!("{ext} · {label}")
        };
        if compact {
            return Some(format!(
                "{source}   ·   {raster}{w}×{h}{reduced}   ·   {}",
                percent(self.view.scale())
            ));
        }
        Some(format!(
            "{pos}{source}    ·    {raster}{w} × {h}{reduced}    ·    {}",
            percent(self.view.scale())
        ))
    }

    pub fn paint(&mut self) -> Result<()> {
        let [w, h] = self.size;
        if w == 0 || h == 0 || unsafe { IsIconic(self.hwnd).as_bool() } {
            return Ok(());
        }
        if self.renderer.is_none() {
            self.renderer = Some(Renderer::new(
                self.hwnd,
                w,
                h,
                std::mem::take(&mut self.resume),
            )?);
        }
        self.request_detail();
        let layout = self.layout();
        // Path launches start with a black surface. Never flash the landing
        // page or pay the DirectWrite startup cost while a decode is pending.
        let blank = self.load == Load::Opening && layout.empty && !self.busy;
        let info = self.info_line();
        let status = if self.busy && self.load == Load::Refining {
            Some(tr("Loading detail…", "载入细节…").into())
        } else if self.load == Load::PreviewOnly && self.toast {
            Some(tr("Preview only", "仅可查看预览").into())
        } else if self.busy {
            Some(tr("Opening…", "正在打开…").into())
        } else if self.toast && self.show_source {
            Some(
                if self.loader.mode() == Mode::Camera {
                    tr("Camera JPEG", "相机 JPEG")
                } else {
                    tr("RAW", "RAW 显影")
                }
                .into(),
            )
        } else if self.toast && layout.edge != Edge::Bottom {
            Some(percent(self.view.scale()))
        } else {
            None
        };
        let scene = Overlay {
            layout,
            opacity: self.chrome_opacity(),
            hover: self.hover,
            title: if self.load == Load::Opening && !layout.empty {
                tr("Opening…", "正在打开…")
            } else {
                &self.title
            },
            info: info.as_deref(),
            status: status.as_deref(),
            error: self.error.as_deref(),
            scale: self.view.scale(),
        };
        let image = self
            .photo
            .as_deref()
            .map(|p| (p, self.generation, self.view.rect()));
        let moving = self.view.animating() || self.drag.is_some();
        let fonts = &mut self.fonts;
        let mut overlay_result = Ok(());
        self.renderer.as_mut().unwrap().set_matte(self.light);
        self.renderer
            .as_mut()
            .unwrap()
            .draw(w, h, image, moving, |rt| {
                if blank {
                    return;
                }
                if layout.empty || layout.edge != Edge::None || info.is_some() || status.is_some() {
                    overlay_result = (|| {
                        if fonts.is_none() {
                            *fonts = Some(Fonts::new(layout.dpi)?);
                        }
                        fonts.as_mut().unwrap().draw(rt, scene)
                    })();
                }
            })?;
        overlay_result?;
        self.retry = false;
        if let Some((file, last)) = &mut self.measured
            && *last != self.generation
        {
            use std::io::Write;
            *last = self.generation;
            let (source, w, h, full_w, full_h) =
                self.photo.as_ref().map_or(("none", 0, 0, 0, 0), |p| {
                    let name = match p.source {
                        Source::Raster => "raster",
                        Source::Sensor => "sensor",
                        Source::Camera => "camera",
                    };
                    (name, p.width, p.height, p.original.0, p.original.1)
                });
            // One append per submission, so an external reader never sees
            // a newline detached from the fields written by the formatter.
            let record = format!(
                "{} {} {} {source} {w} {h} {full_w} {full_h}\n",
                self.started.elapsed().as_micros(),
                self.generation,
                self.photo.is_some() as u8
            );
            let _ = file.write_all(record.as_bytes());
        }
        Ok(())
    }

    pub fn failed(&mut self) {
        self.renderer = None;
        if !self.retry {
            self.retry = true;
            self.redraw();
        }
    }
}
