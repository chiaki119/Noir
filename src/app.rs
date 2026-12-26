mod animation;

use crate::{
    decode::{Photo, Source},
    detail::{Area, Detail},
    frame,
    histogram::Meter,
    inspector::Inspector,
    lang::tr,
    loader::Loader,
    playback::Player,
    raw::{self, Mode},
    render::{Image, Layer, Renderer, Rotation},
    ui::{Action, Caption, Edge, Fonts, Layout, Overlay, percent},
    view::View,
};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::InvalidateRect,
        UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
    },
    core::{HSTRING, Result},
};

const TOAST: usize = 2;
const CHROME: usize = 3;
const BUSY: usize = 4;
const CURSOR: usize = 5;
const COMPACT: usize = 6;
const RELEASE_CROP: usize = 7;
const HINT: usize = 8;

#[derive(Clone, Copy, PartialEq)]
enum Load {
    Idle,
    Opening,
    // The target path is unchanged and the previous rendition is visible.
    Switching,
    Refining,
    Compacting,
    // Leave a usable preview on screen if the source file disappeared.
    PreviewOnly,
}

enum Notice {
    Quiet,
    Zoom,
    Message(String),
}

pub struct App {
    hwnd: HWND,
    loader: Loader,
    photo: Option<Arc<Photo>>,
    preview: Option<Arc<Photo>>,
    detail: Option<Detail>,
    detail_id: u64,
    generation: u64,
    renderer: Option<Renderer>,
    resume: bool,
    fonts: Option<Fonts>,
    retry: bool,
    pub view: View,
    rotation: Rotation,
    pub locked: bool,
    pub repeat_key: Option<usize>,
    peek: Option<View>,
    pan_dirty: bool,
    pub next_frame: Option<Instant>,
    pub frame_period: Option<Duration>,
    pub restore: Option<WINDOWPLACEMENT>,
    pub drag: Option<[f64; 2]>,
    slop: [f64; 2],
    pub pressed: Option<Action>,
    pub hover: Option<Action>,
    hint: bool,
    pub edge: Edge,
    fading: Option<(Edge, Instant)>,
    pub tracking: bool,
    pub hidden: bool,
    pub size: [u32; 2],
    pub dpi: f32,
    title: String,
    error: Option<String>,
    info: bool,
    pub histogram: bool,
    meter: Meter,
    player: Option<Player>,
    play_hint: bool,
    inspector: Inspector,
    pub help: bool,
    busy: bool,
    crop_scheduled: bool,
    compact_scheduled: bool,
    load: Load,
    pub light: bool,
    notice: Notice,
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
            preview: None,
            detail: None,
            detail_id: u64::MAX,
            generation: 0,
            renderer: None,
            resume: false,
            fonts: None,
            retry: false,
            view: View::default(),
            rotation: Rotation::default(),
            locked: false,
            repeat_key: None,
            peek: None,
            pan_dirty: false,
            next_frame: None,
            frame_period: None,
            restore: None,
            drag: None,
            slop: [0.; 2],
            pressed: None,
            hover: None,
            hint: false,
            edge: Edge::None,
            fading: None,
            tracking: false,
            hidden: false,
            size: [0, 0],
            dpi: 1.,
            title: String::new(),
            error: None,
            info: false,
            histogram: false,
            meter: Meter::default(),
            player: None,
            play_hint: true,
            inspector: Inspector::default(),
            help: false,
            busy: false,
            crop_scheduled: false,
            compact_scheduled: false,
            load: Load::Idle,
            light: false,
            notice: Notice::Quiet,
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
        self.end_peek();
        if let Some(player) = &mut self.player {
            player.hide(self.help);
        }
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
        self.end_peek();
        if let Some(player) = &mut self.player {
            player.hide(true);
        }
        self.detail = None;
        // Keep the decoded photo, but release back buffers, driver caches and tiles.
        if let Some(renderer) = self.renderer.take() {
            self.resume = renderer.warmed();
        }
        self.view.stop();
        self.next_frame = None;
        self.preview = None;
        self.clear_chrome();
        self.cancel_unused_detail();
        self.manage_detail(true);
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
        self.end_peek();
        self.player = None;
        self.inspector.clear();
        self.meter.clear();
        self.help = false;
        self.load = Load::Opening;
        self.detail = None;
        if std::mem::take(&mut self.crop_scheduled) {
            self.cancel(RELEASE_CROP);
        }
        if std::mem::take(&mut self.compact_scheduled) {
            self.cancel(COMPACT);
        }
        self.show_source = false;
        self.busy = false;
        self.notice = Notice::Quiet;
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

    pub fn open(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        if self.loader.open_paths(paths) {
            self.locked = false;
            self.pending();
            self.redraw();
        } else {
            let message = tr(
                "No supported photos in this selection",
                "所选项目中没有支持的图片",
            );
            if self.photo.is_none() && self.load == Load::Idle {
                self.title.clear();
                self.error = Some(message.into());
                self.redraw();
            } else if self.photo.is_some() {
                self.notify(message, 2200);
            }
        }
    }

    pub fn selection(&self) -> bool {
        self.loader.is_selection()
    }

    pub fn has_path(&self) -> bool {
        self.loader.path().is_some()
    }

    pub fn information(&self) -> bool {
        self.info || self.histogram
    }

    fn inspect(&mut self) {
        if self.information()
            && let Some(photo) = &self.photo
            && self.load != Load::Opening
            && let Some(path) = self.loader.path()
        {
            self.inspector
                .request(self.hwnd, path, self.loader.displayed_stamp());
            if self.histogram {
                self.meter.request(self.hwnd, photo);
            }
        }
    }

    pub fn info_ready(&mut self) {
        if self.inspector.poll() && self.information() {
            self.redraw();
        }
    }

    pub fn histogram_ready(&mut self) {
        if self.meter.poll() && self.histogram {
            self.redraw();
        }
    }

    pub fn poll(&mut self) {
        let old = self.loader.path().map(ToOwned::to_owned);
        let event = self.loader.poll();
        if old.as_deref() != self.loader.path() {
            self.pending();
        } else if event.is_none()
            && self.load == Load::Refining
            && let Some(detail) = self.loader.detail.take()
        {
            // Two different crops of the same dimensions may arrive for
            // the same file. Never share an upload or texture between them.
            self.detail_id -= 1;
            if self.loader.peeking() {
                self.load = Load::Idle;
                self.busy = false;
                self.cancel(BUSY);
            }
            self.detail = Some(detail);
        } else if event.is_none() && !self.information() {
            // An obsolete result or a late folder scan doesn't change the
            // visible frame. Only the optional file counter needs that scan.
            return;
        }
        if let Some(result) = event {
            self.detail = None;
            if self.load == Load::Compacting {
                self.load = Load::Idle;
                // A zoom or resize during the background pass wins. Don't
                // replace a sharp raster if the smaller one would be visible.
                if let Ok(photo) = result
                    && self.can_compact()
                    && self
                        .photo
                        .as_ref()
                        .is_some_and(|p| p.original == photo.original && p.source == photo.source)
                {
                    if let Some(renderer) = &mut self.renderer {
                        renderer.compact(self.generation, &photo);
                    }
                    self.photo = Some(photo);
                    self.inspect();
                    if self.information() {
                        self.redraw();
                    }
                }
                return;
            }
            let refining = self.load == Load::Refining;
            let same_file = matches!(self.load, Load::Refining | Load::Switching);
            self.load = Load::Idle;
            self.cancel(BUSY);
            self.busy = false;
            if !same_file {
                self.drag = None;
                self.notice = Notice::Quiet;
            }
            self.error = None;
            match result {
                Ok(photo) => {
                    if self.photo.is_none() {
                        self.clear_chrome();
                    }
                    // Keep the camera in full-detail coordinates. A higher
                    // resolution raster must not move the user's focal point.
                    let same_canvas = same_file
                        && self.photo.as_ref().is_some_and(|old| {
                            old.original == photo.original
                                && old.canvas_size() == photo.canvas_size()
                        });
                    if !same_canvas {
                        self.peek = None;
                        self.drag = None;
                        if same_file {
                            let (w, h) = self.rotation.size(photo.canvas_size());
                            self.view.change_source(w, h);
                        } else if self.locked {
                            let (w, h) = self.rotation.size(photo.canvas_size());
                            self.view.keep_view(w, h);
                        } else {
                            self.rotation = Rotation::default();
                            let (w, h) = photo.canvas_size();
                            self.view.reset(w, h);
                        }
                    }
                    // Keep the previous pixels only while the renderer
                    // stages a matching refinement. Never reuse another
                    // file's texture, even if its dimensions are identical.
                    self.preview = if refining && same_canvas && self.renderer.is_some() {
                        self.photo.take()
                    } else {
                        None
                    };
                    self.generation += 1;
                    self.photo = Some(photo);
                    self.inspect();
                    // Minimized windows get no paint to schedule a trim.
                    if unsafe { IsIconic(self.hwnd).as_bool() } {
                        self.manage_detail(true);
                    }
                    if std::mem::take(&mut self.show_source) && !refining {
                        self.notify(
                            if self.loader.mode() == Mode::Camera {
                                tr("Camera JPEG", "相机 JPEG")
                            } else {
                                tr("RAW", "RAW 显影")
                            },
                            1200,
                        );
                    } else if self.play_hint && self.animation() {
                        self.play_hint = false;
                        self.notify(tr("P   Play GIF", "P   播放动图"), 1800);
                    }
                }
                Err(_) if refining => {
                    self.load = Load::PreviewOnly;
                    self.notify(
                        if self.loader.file_changed() {
                            tr(
                                "File changed. Press F5 to reload",
                                "文件已更改，按 F5 重新加载",
                            )
                        } else {
                            tr("Preview only", "仅可查看预览")
                        },
                        2500,
                    );
                }
                Err(message) => {
                    self.drag = None;
                    self.peek = None;
                    if !self.locked {
                        self.rotation = Rotation::default();
                    }
                    self.clear_chrome();
                    self.generation += 1;
                    self.photo = None;
                    self.preview = None;
                    self.error = Some(message);
                }
            }
        }
        self.redraw();
    }

    fn can_compact(&self) -> bool {
        self.load == Load::Idle
            && self.preview.is_none()
            && self.drag.is_none()
            && self.peek.is_none()
            && !self.view.animating()
            && self.view.scale() <= 0.345
            && self
                .photo
                .as_ref()
                .is_some_and(|p| p.pixels.len() >= 16_000_000 * 4 && !p.is_preview())
    }

    // One timer per return to a wide view. Never poll in the idle loop.
    fn manage_detail(&mut self, minimized: bool) {
        // Returning to a wide view starts a fresh grace period. A locked
        // comparison can keep using a visible crop indefinitely.
        let retire = self.crop_unused();
        if retire && !self.crop_scheduled {
            self.arm(RELEASE_CROP, 4500);
        } else if !retire && self.crop_scheduled {
            self.cancel(RELEASE_CROP);
        }
        self.crop_scheduled = retire;
        let eligible = self.can_compact();
        if eligible && (!self.compact_scheduled || minimized) {
            let delay = if minimized {
                1500
            } else {
                crate::loader::detail_retention(self.photo.as_ref().unwrap().pixels.len())
            };
            self.arm(COMPACT, delay);
        } else if self.compact_scheduled && !eligible {
            self.cancel(COMPACT);
        }
        self.compact_scheduled = eligible;
    }

    fn crop_unused(&self) -> bool {
        self.load == Load::Idle
            && self.detail.is_some()
            && self.peek.is_none()
            && !self.view.animating()
            && self
                .photo
                .as_ref()
                .is_some_and(|p| !p.needs_detail(self.view.scale()))
    }

    // Supersede a short glance at a settled wide view. A JPEG with an
    // early crop is already part-way through its one sequential scan.
    fn cancel_unused_detail(&mut self) {
        if self.load == Load::Refining
            && self.peek.is_none()
            && (self.loader.peeking()
                || self
                    .detail
                    .as_ref()
                    .is_none_or(|d| d.photo.source == Source::Sensor))
            && !self.view.animating()
            && self
                .photo
                .as_ref()
                .is_some_and(|p| !p.needs_detail(self.view.scale()))
        {
            self.loader.cancel_refinement();
            self.load = Load::Idle;
            self.busy = false;
            self.cancel(BUSY);
        }
    }

    fn request_detail(&mut self) {
        self.cancel_unused_detail();
        if self.load != Load::Idle {
            return;
        }
        let Some(p) = &self.photo else { return };
        if p.needs_detail(self.view.target_scale()) {
            let crop_only = self.peek.is_some() || (self.locked && self.view.target_scale() >= 1.);
            let covered = self.detail.as_ref().is_some_and(|d| {
                d.project(
                    self.rotation.unproject(self.view.target_rect(), self.size),
                    self.rotation.viewport(self.size),
                )
                .is_some()
            });
            if crop_only && (covered || self.drag.is_some()) {
                return;
            }
            self.load = Load::Refining;
            let area = (!covered)
                .then(|| {
                    Area::visible(
                        p.canvas_size(),
                        self.rotation.unproject(self.view.target_rect(), self.size),
                        self.rotation.viewport(self.size),
                    )
                })
                .flatten();
            self.loader.refine(area, crop_only);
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
                    let same_file = self.photo.is_some() && self.load != Load::Opening;
                    self.loader.reopen(path.to_owned());
                    self.pending();
                    if same_file {
                        self.load = Load::Switching;
                    }
                    self.redraw();
                }
            }
            Browse if self.selection() => {
                if let Some(path) = self.loader.path() {
                    let same_file = self.photo.is_some() && self.load != Load::Opening;
                    self.loader.open(path.to_owned());
                    self.pending();
                    if same_file {
                        self.load = Load::Switching;
                    }
                    self.redraw();
                }
            }
            Clockwise | Counterclockwise if self.photo.is_some() && self.load != Load::Opening => {
                self.end_peek();
                self.drag = None;
                self.pan_dirty = false;
                self.rotation = self.rotation.turned(a == Clockwise);
                self.view.turn(a == Clockwise);
                self.notice = Notice::Quiet;
                self.redraw();
            }
            Help => {
                self.end_peek();
                self.clear_chrome();
                self.notice = Notice::Quiet;
                self.help = !self.help;
                if let Some(player) = &mut self.player {
                    player.hide(self.help || unsafe { IsIconic(self.hwnd).as_bool() });
                }
                self.redraw();
            }
            Play => self.toggle_playback(),
            KeepView if self.photo.is_some() => {
                self.end_peek();
                self.locked = !self.locked;
                self.view.forget_reference();
                self.notify(
                    if self.locked {
                        tr("Keep view across photos", "翻图时保留视角")
                    } else {
                        tr("Fit each photo", "翻图时自动适窗")
                    },
                    1250,
                );
            }
            Info => {
                self.info = !self.information();
                self.histogram = false;
                self.meter.clear();
                self.inspect();
                self.redraw();
            }
            Histogram => {
                self.histogram = !self.histogram;
                if !self.histogram {
                    self.meter.clear();
                } else if let Some(player) = &mut self.player {
                    // A measurement describes one definite frame.
                    player.pause(true);
                }
                self.inspect();
                self.redraw();
            }
            Matte => {
                self.light = !self.light;
                self.redraw();
            }
            Minus | Plus => self.zoom(if a == Plus { 1. } else { -1. }, self.view.center()),
            Fit | Actual if self.photo.is_some() => {
                self.end_peek();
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
        if self.loader.position().is_some() && !matches!(self.load, Load::Opening | Load::Switching)
        {
            self.action(direction);
        }
    }

    pub fn zoom(&mut self, steps: f64, at: [f64; 2]) {
        if self.photo.is_none() {
            return;
        }
        self.end_peek();
        self.view.wheel(steps, at);
        self.feedback();
    }

    pub fn key_pan(&mut self, axis: usize, direction: f64, precise: bool) {
        if self.photo.is_none() || self.load == Load::Opening {
            return;
        }
        self.end_peek();
        let step = if precise {
            1.
        } else {
            (self.size[axis] as f64 * 0.1).round()
        };
        let mut delta = [0.; 2];
        delta[axis] = direction * step;
        self.view.pan(delta[0], delta[1]);
        self.pan_dirty = true;
        if self.next_frame.is_none() {
            self.redraw();
        }
    }

    fn notify(&mut self, message: impl Into<String>, ms: u32) {
        self.notice = Notice::Message(message.into());
        self.arm(TOAST, ms);
        self.redraw();
    }

    pub fn feedback(&mut self) {
        self.show_source = false;
        self.notice = Notice::Zoom;
        self.arm(TOAST, 720);
        // Further input only changes the target of the already scheduled frame.
        if self.next_frame.is_none() || !self.view.animating() {
            self.redraw();
        }
    }

    pub fn begin_peek(&mut self, at: [f64; 2]) {
        if self.peek.is_some()
            || self.photo.is_none()
            || self.drag.is_some()
            || matches!(self.load, Load::Opening | Load::Switching)
        {
            return;
        }
        self.view.stop();
        self.peek = Some(self.view.clone());
        self.clear_chrome();
        let [x, y] = at;
        let inside = x >= 0. && x < self.size[0] as f64 && y >= 0. && y < self.size[1] as f64;
        if self.view.scale() == 1. {
            self.view.fit();
        } else {
            self.view
                .actual(if inside { at } else { self.view.center() });
        }
        self.redraw();
    }

    pub fn end_peek(&mut self) {
        if let Some(saved) = self.peek.take() {
            self.view = saved;
            self.drag = None;
            self.pan_dirty = false;
            self.redraw();
        }
    }

    pub fn begin_drag(&mut self, point: [f64; 2]) {
        self.view.stop();
        self.clear_chrome();
        self.drag = Some(point);
        if self.view.fitted() {
            use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
            self.slop = [SM_CXDRAG, SM_CYDRAG].map(|axis| {
                unsafe { GetSystemMetricsForDpi(axis, (self.dpi * 96.) as u32) }.max(3) as f64
            });
        }
    }

    pub fn cancel_pointer(&mut self) {
        let drag = self.drag.take();
        let pressed = self.pressed.take();
        self.pan_dirty = false;
        if drag.is_some() || pressed.is_some() {
            self.redraw();
        }
    }

    pub fn panning(&self) -> bool {
        self.drag.is_some() && !self.view.fitted()
    }

    fn pan_to(&mut self, point: [f64; 2]) -> bool {
        let Some([x, y]) = self.drag else {
            return false;
        };
        let delta = [point[0] - x, point[1] - y];
        // Accumulate from the press until the first intentional move. After
        // that, even a one-pixel reversal or a last mouse-up delta counts.
        if delta == [0.; 2]
            || (self.view.fitted()
                && delta[0].abs() < self.slop[0]
                && delta[1].abs() < self.slop[1])
        {
            return false;
        }
        self.view.pan(delta[0], delta[1]);
        self.drag = Some(point);
        true
    }

    pub fn release_drag(&mut self, point: [f64; 2]) {
        self.pan_to(point);
        if self.drag.take().is_some() {
            self.pan_dirty = false;
            self.redraw();
        }
    }

    pub fn motion(&mut self, point: [f64; 2]) {
        self.wake();
        if self.help {
            return;
        }
        if self.drag.is_some() {
            if !self.pan_to(point) {
                return;
            }
            self.pan_dirty = true;
            if self.next_frame.is_none() {
                self.redraw();
            }
            return;
        }
        if self.peek.is_some() {
            return;
        }
        let [x, y] = point.map(|v| v as f32 / self.dpi);
        let old = (self.edge, self.hover);
        if self.photo.is_some() {
            let edge = self.edge.at(y, self.size[1] as f32 / self.dpi);
            if edge == Edge::None {
                self.leave_chrome();
                return;
            }
            self.edge = edge;
            self.fading = None;
            self.arm(CHROME, 1750);
        }
        self.hover = self.layout().hit(x, y);
        if old != (self.edge, self.hover) {
            self.dismiss_hint();
            if self.can_hint() {
                self.arm(HINT, 550);
            }
            self.redraw();
        }
    }

    fn can_hint(&self) -> bool {
        self.hover.is_some()
            && self.pressed.is_none()
            && (self.edge == Edge::Bottom
                || (self.photo.is_none() && self.hover == Some(Action::Open)))
    }

    pub fn dismiss_hint(&mut self) {
        self.cancel(HINT);
        self.hint = false;
    }

    pub fn clear_chrome(&mut self) {
        self.dismiss_hint();
        self.fading = None;
        self.edge = Edge::None;
        self.hover = None;
    }

    pub fn leave_chrome(&mut self) {
        if self.edge != Edge::None || self.hover.is_some() {
            self.dismiss_hint();
            // Stop hit testing immediately. Only the drawing keeps the edge.
            if self.edge != Edge::None && self.photo.is_some() {
                self.fading = Some((self.edge, Instant::now()));
            }
            self.hover = None;
            self.edge = Edge::None;
            self.redraw();
        }
    }

    fn display_chrome(&mut self, layout: &mut Layout, now: Instant) -> f32 {
        if let Some((edge, start)) = self.fading {
            let t = now.duration_since(start).as_secs_f32() / 0.12;
            if t < 1. && !layout.empty {
                layout.edge = edge;
                return 1. - t * t * (3. - 2. * t);
            }
            self.fading = None;
        }
        1.
    }

    pub fn wake(&mut self) {
        self.hidden = false;
        if self.restore.is_some() {
            self.arm(CURSOR, 1900);
        }
    }

    pub fn timer(&mut self, id: usize) {
        self.cancel(id);
        match id {
            HINT => {
                if !self.can_hint() {
                    return;
                }
                self.hint = true;
            }
            RELEASE_CROP => {
                if std::mem::take(&mut self.crop_scheduled) && self.crop_unused() {
                    self.detail = None;
                    if let Some(renderer) = &mut self.renderer {
                        renderer.discard_spare(self.detail_id);
                    }
                }
                return;
            }
            COMPACT => {
                if std::mem::take(&mut self.compact_scheduled) && self.can_compact() {
                    self.load = Load::Compacting;
                    self.loader.compact();
                }
                return;
            }
            TOAST => self.notice = Notice::Quiet,
            CHROME => {
                if self.edge == Edge::None || self.photo.is_none() || self.hover.is_some() {
                    return;
                }
                if self.pressed.is_some() {
                    self.arm(CHROME, 1750);
                    return;
                }
                self.leave_chrome();
                return;
            }
            BUSY => {
                self.busy = matches!(self.load, Load::Opening | Load::Switching | Load::Refining)
            }
            CURSOR => {
                if self.restore.is_some()
                    && self.drag.is_none()
                    && self.hover.is_none()
                    && unsafe { GetForegroundWindow() } == self.hwnd
                {
                    self.hidden = true;
                    unsafe {
                        SetCursor(None);
                    }
                }
                return;
            }
            _ => return,
        }
        self.redraw();
    }

    fn info_line(&self, showing_crop: bool) -> Option<Caption> {
        let photo = self.photo.as_ref()?;
        if !self.information()
            || self.load == Load::Opening
            || self.help
            || self.peek.is_some()
            || self.panning()
        {
            return None;
        }
        let pos = self
            .loader
            .position()
            .filter(|&(_, n)| n > 1 || self.selection())
            .map(|(i, n)| {
                if self.selection() {
                    format!("{}   {i} / {n}", tr("Selection", "选集"))
                } else {
                    format!("{i} / {n}")
                }
            })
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
            Source::Raster | Source::Gif { .. } => "",
        };
        let compact = self.size[0] as f32 / self.dpi < 520.;
        let raster = if showing_crop {
            tr("1:1 crop / ", "原像素局部 / ").to_owned()
        } else if photo.is_preview() && compact {
            format!("{}×{} / ", photo.width, photo.height)
        } else if photo.is_preview() {
            format!("{} × {} / ", photo.width, photo.height)
        } else {
            String::new()
        };
        let source = if let Source::Gif { index, count } = photo.source {
            format!("GIF · {index} / {count}")
        } else if label.is_empty() {
            ext
        } else if compact {
            label.to_owned()
        } else {
            format!("{ext} · {label}")
        };
        let details = if compact {
            format!("{source}  ·  {raster}{w}×{h}{reduced}")
        } else {
            format!("{source}   ·   {raster}{w} × {h}{reduced}")
        };
        Some(Caption {
            position: pos,
            details,
            preview: photo.is_preview(),
        })
    }

    pub fn device_ready(&mut self) {
        if self.next_frame.is_none()
            && let (Some(renderer), Some(photo)) = (&mut self.renderer, self.photo.as_deref())
            && renderer.stage_device(photo, self.generation, self.size)
        {
            self.frame_period
                .get_or_insert_with(|| frame::period(self.hwnd));
            self.next_frame = Some(Instant::now());
        }
    }

    // Between poses there is no reason to redraw the same 4K software
    // surface for every batch of a hardware upload. New input, exposure
    // and animation always go through the regular paint path.
    pub fn frame_due(&mut self) -> bool {
        let advanced = self.play_ready();
        if self.next_frame.is_none_or(|t| t > Instant::now()) {
            return advanced;
        }
        if self.fading.is_some() {
            self.redraw();
            return true;
        }
        if self.drag.is_some()
            && !self.pan_dirty
            && !self.view.animating()
            && !self.renderer.as_ref().is_some_and(Renderer::preparing)
        {
            self.next_frame = None;
            return false;
        }
        let start = Instant::now();
        if !self.view.animating()
            && self.drag.is_none()
            && let (Some(renderer), Some(photo), Some(period)) =
                (&mut self.renderer, self.photo.as_deref(), self.frame_period)
        {
            renderer.set_rotation(self.rotation);
            match renderer.fill_idle(photo, self.generation, self.size, self.view.rect(), period) {
                Ok(true) => {
                    self.next_frame = Some(frame::following(self.next_frame, start, period));
                    return false;
                }
                Ok(false) => {}
                Err(_) => self.failed(),
            }
        }
        self.redraw();
        true
    }

    pub fn paint(
        &mut self,
        presented: impl FnOnce(&windows::Win32::Graphics::Direct2D::ID2D1HwndRenderTarget),
    ) -> Result<()> {
        let due = self.next_frame.take();
        let panned = std::mem::take(&mut self.pan_dirty);
        let start = Instant::now();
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
        if self.view.animating() {
            // Sample half a frame ahead so the first paint after input
            // already contains motion, even when WM_PAINT arrives at once.
            let period = *self
                .frame_period
                .get_or_insert_with(|| frame::period(self.hwnd));
            self.view
                .advance(start + (period / 2).min(Duration::from_millis(8)));
        }
        self.request_detail();
        let mut layout = self.layout();
        let opacity = self.display_chrome(&mut layout, start);
        // Path launches start with a black surface. Never flash the landing
        // page or pay the DirectWrite startup cost while a decode is pending.
        let blank = self.load == Load::Opening && layout.empty && !self.busy;
        let detail = self.detail.as_ref().and_then(|part| {
            let source = self.rotation.unproject(self.view.rect(), self.size);
            let crop = part.project(source, self.rotation.viewport(self.size))?;
            let rect = self.rotation.project(crop, self.size);
            // Separate texture identity. A pan outside this complete crop
            // immediately restores the wide view until the full scan arrives.
            Some(Image {
                photo: &part.photo,
                id: self.detail_id,
                layer: Layer::Crop(self.generation),
                rect,
                goal: rect,
                preview: None,
            })
        });
        let info = self.info_line(detail.is_some());
        let status = if self.busy && self.load == Load::Refining {
            detail
                .is_none()
                .then(|| tr("Loading detail…", "载入细节…").into())
        } else if self.busy {
            Some(tr("Opening…", "正在打开…").into())
        } else {
            match &self.notice {
                Notice::Message(text) => Some(text.clone()),
                Notice::Zoom
                    if info.is_none()
                        && layout.edge != Edge::Bottom
                        && self.peek.is_none()
                        && !self.panning() =>
                {
                    Some(percent(self.view.scale()))
                }
                _ => None,
            }
        };
        let scene = Overlay {
            layout,
            opacity,
            hover: self.hover,
            hint: self.hint,
            pressed: self.pressed,
            title: if self.load == Load::Opening && !layout.empty {
                tr("Opening…", "正在打开…")
            } else {
                &self.title
            },
            info: info.as_ref(),
            metadata: self.inspector.data.as_ref(),
            histogram: self.histogram,
            distribution: self.meter.data.as_ref(),
            animated: self.animation(),
            help: self.help,
            status: status.as_deref(),
            error: self.error.as_deref(),
            scale: self.view.scale(),
        };
        let image = detail.or_else(|| {
            self.photo.as_deref().map(|photo| Image {
                photo,
                id: self.generation,
                layer: if self.view.fitted() {
                    Layer::Fitted
                } else {
                    Layer::Manual
                },
                rect: self.view.rect(),
                goal: self.view.target_rect(),
                preview: self.preview.as_deref(),
            })
        });
        let moving = self.view.animating() || self.panning();
        let fonts = &mut self.fonts;
        let mut overlay_result = Ok(());
        let renderer = self.renderer.as_mut().unwrap();
        renderer.set_matte(self.light);
        renderer.set_rotation(self.rotation);
        let period = self.frame_period.unwrap_or(Duration::from_millis(8));
        renderer.draw(w, h, image, moving, period, |rt| {
            if blank && !scene.help {
                presented(rt);
                return;
            }
            if layout.empty
                || layout.edge != Edge::None
                || info.is_some()
                || status.is_some()
                || scene.help
            {
                overlay_result = (|| {
                    if fonts.is_none() {
                        *fonts = Some(Fonts::new(layout.dpi)?);
                    }
                    fonts.as_mut().unwrap().draw(rt, scene)
                })();
            }
            presented(rt);
        })?;
        overlay_result?;
        // Let the first photo reach the screen before starting the driver.
        // The hardware target and its tiles can now be ready before input.
        if self.photo.is_some() && !self.retry {
            renderer.warm();
        }
        if self.view.animating()
            || self.fading.is_some()
            || renderer.preparing()
            || (panned && self.drag.is_some())
        {
            let period = *self
                .frame_period
                .get_or_insert_with(|| frame::period(self.hwnd));
            self.next_frame = Some(frame::following(due, start, period));
        }
        self.retry = false;
        if self.preview.is_some() {
            if !renderer.displaying(self.generation) {
                return Ok(());
            }
            self.preview = None;
        }
        self.manage_detail(false);
        if let Some((file, last)) = &mut self.measured
            && *last != self.generation
        {
            use std::io::Write;
            *last = self.generation;
            let (source, w, h, full_w, full_h) =
                self.photo.as_ref().map_or(("none", 0, 0, 0, 0), |p| {
                    let name = match p.source {
                        Source::Raster | Source::Gif { .. } => "raster",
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

    #[cfg(feature = "window-tests")]
    pub fn probe_state(&self) -> LRESULT {
        let displayed = |id| self.renderer.as_ref().is_some_and(|r| r.displaying(id));
        LRESULT(
            0x100
                | isize::from(displayed(self.detail_id))
                | (isize::from(
                    self.photo.as_ref().is_some_and(|p| !p.is_preview())
                        && displayed(self.generation),
                ) << 1)
                | (isize::from(self.load == Load::Idle) << 2)
                | (isize::from(self.detail.is_some()) << 3)
                | (isize::from(self.peek.is_some()) << 4)
                | (isize::from(self.help) << 5)
                | (isize::from(self.information() && self.inspector.data.is_some()) << 6)
                | (isize::from(self.histogram && self.meter.data.is_some()) << 9)
                | (isize::from(self.playing()) << 10)
                | (isize::from(self.animation()) << 11)
                | (isize::from(self.locked) << 12)
                | (isize::from(
                    self.next_frame.is_none()
                        && self
                            .renderer
                            .as_ref()
                            .is_some_and(|r| r.warmed() && !r.preparing()),
                ) << 13)
                | (isize::from(self.selection()) << 7),
        )
    }

    pub fn failed(&mut self) {
        self.preview = None;
        self.renderer = None;
        if !self.retry {
            self.retry = true;
            self.redraw();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar_fades_for_120_ms_without_remaining_clickable() {
        let start = Instant::now();
        let mut a = App::new(HWND::default(), start);
        a.fading = Some((Edge::Bottom, start));
        let layout = Layout {
            w: 800.,
            h: 600.,
            dpi: 1.,
            empty: false,
            full: false,
            max: false,
            edge: Edge::None,
        };
        for (ms, expected) in [(0, 1.), (30, 0.84375), (60, 0.5), (90, 0.15625)] {
            let mut drawn = layout;
            let alpha = a.display_chrome(&mut drawn, start + Duration::from_millis(ms));
            assert!((alpha - expected).abs() < 0.0001);
            assert!(drawn.edge == Edge::Bottom);
            assert!(layout.hit(400., 556.).is_none());
        }
        let mut drawn = layout;
        a.display_chrome(&mut drawn, start + Duration::from_millis(120));
        assert!(a.fading.is_none() && drawn.edge == Edge::None);
    }

    #[test]
    fn fit_tolerates_click_jitter_but_drag_and_actual_move_one_pixel() {
        let mut a = App::new(HWND::default(), Instant::now());
        a.view.resize(900, 600);
        a.view.reset(3600, 2400);
        let origin = [400., 300.];
        a.begin_drag(origin);
        a.slop = [4., 4.];
        assert!(!a.pan_to([402., 302.]));
        assert!(!a.pan_to([399., 303.]));
        assert!(a.view.fitted() && !a.panning());
        assert!(a.pan_to([404., 300.]));
        assert!(a.panning());
        assert_eq!(a.view.rect()[0], 4.);
        assert!(a.pan_to([403., 300.]));
        assert_eq!(a.view.rect()[0], 3.);
        a.view.actual(origin);
        let x = a.view.rect()[0];
        a.begin_drag(origin);
        assert!(a.pan_to([401., 300.]));
        assert_eq!(a.view.rect()[0], x + 1.);
    }
}
