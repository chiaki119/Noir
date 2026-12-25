//! Two blocking workers. Enumeration never delays opening the selected file,
//! and only one decoder can allocate a full-size frame at once.
use std::{
    ffi::{OsStr, OsString},
    fs,
    os::windows::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
    },
    thread,
    time::{Duration, SystemTime},
};

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        System::{
            Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
            SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
        },
        UI::{
            Shell::{StrCmpIW, StrCmpLogicalW},
            WindowsAndMessaging::{PostMessageW, WM_APP},
        },
    },
    core::PCWSTR,
};

use crate::{
    decode::{self, Photo},
    lang::tr,
    raw::Mode,
};
use flashraw::CancelToken;

type Frame = Result<Arc<Photo>, String>;

// One slot per worker. Even a blocked window can't accumulate a queue of
// 100-MiB frames. The serial check in poll still protects against stale work.
#[derive(Default)]
struct Results {
    folder: Option<(u64, Folder)>,
    frame: Option<(u64, Frame)>,
}

#[derive(Clone)]
struct Outbox {
    results: Weak<Mutex<Results>>,
    window: usize,
}

impl Outbox {
    fn publish<T>(&self, update: impl FnOnce(&mut Results) -> T) {
        let Some(results) = self.results.upgrade() else {
            return;
        };
        let discarded = update(&mut results.lock().unwrap());
        drop(discarded); // release old pixel buffers outside the lock
        if self.window != 0 {
            // The message carries no pointers. The receiver owns the data,
            // even if the window closes before dispatch.
            unsafe {
                let hwnd = HWND(self.window as _);
                let _ = PostMessageW(Some(hwnd), WM_APP + 1, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn send(&self, serial: u64, frame: Frame) {
        self.publish(|results| results.frame.replace((serial, frame)));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Intent {
    Open,
    Navigate,
    Refine,
}

struct Request {
    mode: Mode,
    serial: u64,
    path: PathBuf,
    intent: Intent,
    viewport: (u32, u32),
    neighbors: Vec<PathBuf>,
}

impl Request {
    fn target_viewport(&self) -> (u32, u32) {
        if self.intent == Intent::Refine {
            (0, 0)
        } else {
            self.viewport
        }
    }

    fn accepts_prefetch(&self, path: &Path, viewport: (u32, u32), mode: Mode) -> bool {
        self.mode == mode
            && self.intent == Intent::Navigate
            && self.path == path
            && self.viewport == viewport
    }
}

// Publish a handle to the one active job. The window can interrupt a long
// develop inside FlashRaw, without a polling thread or a pool per selection.
#[derive(Default, Clone)]
struct Interrupt(Arc<Mutex<Option<Flight>>>);

struct Flight {
    serial: u64,
    neighbor: Option<(PathBuf, (u32, u32), Mode)>,
    token: CancelToken,
}

impl Interrupt {
    fn begin(&self, job: &Request, neighbor: Option<&Path>) -> CancelToken {
        let token = CancelToken::new();
        *self.0.lock().unwrap() = Some(Flight {
            serial: job.serial,
            neighbor: neighbor.map(|p| (p.to_owned(), job.viewport, job.mode)),
            token: token.clone(),
        });
        token
    }

    fn cancel_unless(&self, newer: Option<&Request>) {
        if let Some(active) = self.0.lock().unwrap().as_ref()
            && newer.is_none_or(|job| {
                job.serial != active.serial
                    && !active
                        .neighbor
                        .as_ref()
                        .is_some_and(|(p, v, m)| job.accepts_prefetch(p, *v, *m))
            })
        {
            active.token.cancel();
        }
    }
}

pub struct Loader {
    mode: Mode,
    window: usize,
    workers: Option<Workers>,
    serial: u64,
    opened: Arc<AtomicU64>,
    path: Option<PathBuf>,
    folder: Option<Folder>,
    pending: Navigation,
    direction: i64,
    intent: Intent,
    viewport: (u32, u32),
}

struct Workers {
    interrupt: Interrupt,
    stopped: bool,
    requests: Sender<Request>,
    scans: Sender<(u64, PathBuf)>,
    results: Arc<Mutex<Results>>,
}

impl Loader {
    pub fn new(hwnd: HWND) -> Self {
        Self {
            mode: Mode::default(),
            window: hwnd.0 as usize,
            workers: None,
            serial: 0,
            opened: Arc::new(AtomicU64::new(0)),
            path: None,
            folder: None,
            pending: Navigation::default(),
            direction: 1,
            intent: Intent::Open,
            viewport: (0, 0),
        }
    }

    /// Physical pixels for subsequent selections. Resizing alone never starts
    /// a decode. A zero dimension requests the full raster.
    pub fn set_viewport(&mut self, w: u32, h: u32) {
        self.viewport = if w == 0 || h == 0 { (0, 0) } else { (w, h) };
    }

    /// Upgrade just this selection. A late directory scan must retain the
    /// full-detail intent when it updates the plan for the same serial.
    pub fn refine(&mut self) {
        if self.path.is_some() {
            self.intent = Intent::Refine;
            self.serial += 1;
            self.request();
        }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: Mode, detail: bool) -> bool {
        if self.mode == mode || !self.path().is_some_and(crate::raw::is_raw) {
            return false;
        }
        self.mode = mode;
        self.intent = if detail { Intent::Refine } else { Intent::Open };
        self.serial += 1;
        self.request();
        true
    }

    pub fn open(&mut self, path: PathBuf) {
        let path = std::path::absolute(&path).unwrap_or(path);
        self.path = Some(path.clone());
        self.folder = None;
        self.pending = Navigation::default();
        self.direction = 1;
        self.intent = Intent::Open;
        self.serial += 1;
        self.opened.store(self.serial, Ordering::Relaxed);
        if self.workers.as_ref().is_some_and(|w| w.stopped) {
            self.workers = None;
        }
        self.workers
            .get_or_insert_with(|| Workers::start(self.window, Arc::clone(&self.opened)));
        // Issue the direct decode first, without waiting for read_dir.
        self.request();
        if let Some(workers) = &self.workers {
            let _ = workers.scans.send((self.serial, path));
        }
    }

    fn request(&mut self) {
        let (Some(workers), Some(path)) = (&mut self.workers, &self.path) else {
            return;
        };
        let mut neighbors = Vec::new();
        if let Some(folder) = &self.folder {
            if folder.names.len() >= 2 {
                neighbors.push(folder.at(self.direction));
            }
            if folder.names.len() >= 3 && self.intent != Intent::Open {
                neighbors.push(folder.at(-self.direction));
            }
        }
        let request = Request {
            mode: self.mode,
            serial: self.serial,
            path: path.clone(),
            intent: self.intent,
            viewport: self.viewport,
            neighbors,
        };
        workers.interrupt.cancel_unless(Some(&request));
        if workers.requests.send(request).is_err() {
            workers.stopped = true;
            Outbox {
                window: self.window,
                results: Arc::downgrade(&workers.results),
            }
            .send(
                self.serial,
                Err(tr(
                    "Image worker unavailable. Press F5 to retry",
                    "解码线程不可用，按 F5 重试",
                )
                .into()),
            );
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn position(&self) -> Option<(usize, usize)> {
        self.folder.as_ref().map(|f| (f.index + 1, f.names.len()))
    }

    pub fn step(&mut self, delta: i32) {
        if self.path.is_none() || delta == 0 {
            return;
        }
        self.direction = match delta {
            i32::MIN => 1,
            i32::MAX => -1,
            d => d.signum() as i64,
        };
        self.pending.push(delta);
        if self.folder.is_some() {
            self.apply_navigation(false);
        }
    }

    fn apply_navigation(&mut self, just_scanned: bool) {
        let Some(folder) = &mut self.folder else {
            return;
        };
        let new_index = self.pending.resolve(folder.index, folder.names.len());
        self.pending = Navigation::default();
        if new_index != folder.index {
            self.serial += 1;
            self.intent = Intent::Navigate;
            folder.index = new_index;
            self.path = Some(folder.at(0));
        } else if !just_scanned {
            return;
        }
        // Adding the directory to an existing selection updates the prefetch
        // plan without invalidating the first frame (same serial).
        self.request();
    }

    pub fn poll(&mut self) -> Option<Frame> {
        let ready = std::mem::take(&mut *self.workers.as_ref()?.results.lock().unwrap());
        if let Some((epoch, folder)) = ready.folder
            && epoch == self.opened.load(Ordering::Relaxed)
        {
            self.folder = Some(folder);
            self.apply_navigation(true);
        }
        // A late scan in the same batch can apply keys pressed during startup.
        ready
            .frame
            .filter(|(serial, _)| *serial == self.serial)
            .map(|(_, frame)| frame)
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        // Stop a long directory walk without joining a worker from the UI.
        self.opened.store(0, Ordering::Relaxed);
        if let Some(w) = &self.workers {
            w.interrupt.cancel_unless(None);
        }
    }
}

impl Workers {
    fn start(window: usize, opened: Arc<AtomicU64>) -> Self {
        let results = Arc::new(Mutex::new(Results::default()));
        let (requests, jobs) = mpsc::channel();
        let (scans, directories) = mpsc::channel::<(u64, PathBuf)>();
        let outbox = Outbox {
            results: Arc::downgrade(&results),
            window,
        };
        let decoder = outbox.clone();
        let interrupt = Interrupt::default();
        let signal = interrupt.clone();
        // A failed spawn drops its receiver. A disconnected decode channel
        // gives the user a retryable error. A failed scan still allows opening.
        let _ = thread::Builder::new()
            .name("decode".into())
            .spawn(move || decode_loop(jobs, decoder, signal));
        let _ = thread::Builder::new().name("folder".into()).spawn(move || {
            for (id, path) in directories {
                let obsolete = || opened.load(Ordering::Relaxed) != id;
                if !obsolete()
                    && let Some(folder) = scan(&path, obsolete)
                {
                    outbox.publish(|results| results.folder.replace((id, folder)));
                }
            }
        });
        Self {
            interrupt,
            stopped: false,
            requests,
            scans,
            results,
        }
    }
}

// Compress key repeats during enumeration, including Home/End followed by arrows.
#[derive(Default)]
struct Navigation {
    anchor: Option<i32>,
    offset: i64,
}

impl Navigation {
    fn push(&mut self, delta: i32) {
        if matches!(delta, i32::MIN | i32::MAX) {
            self.anchor = Some(delta);
            self.offset = 0;
        } else {
            self.offset += i64::from(delta);
        }
    }

    fn resolve(&self, index: usize, count: usize) -> usize {
        let anchor = match self.anchor {
            Some(i32::MIN) => 0,
            Some(i32::MAX) => count - 1,
            _ => index,
        };
        (anchor as i64 + self.offset).rem_euclid(count as i64) as usize
    }
}

struct Folder {
    dir: PathBuf,
    names: Vec<OsString>,
    index: usize,
}

impl Folder {
    fn at(&self, offset: i64) -> PathBuf {
        let index = (self.index as i64 + offset).rem_euclid(self.names.len() as i64);
        self.dir.join(&self.names[index as usize])
    }
}

fn wide(name: &OsStr) -> Vec<u16> {
    name.encode_wide().chain([0]).collect()
}

fn scan(path: &Path, obsolete: impl Fn() -> bool) -> Option<Folder> {
    let dir = path.parent()?.to_owned();
    let selected = path.file_name()?;
    let mut files = Vec::new();
    for item in fs::read_dir(&dir).ok()?.flatten() {
        if obsolete() {
            return None;
        }
        let name = item.file_name();
        if (decode::supported(Path::new(&name)) || name == selected)
            && item
                .file_type()
                .is_ok_and(|ty| ty.is_file() || ty.is_symlink_file())
        {
            files.push((wide(&name), name));
        }
    }
    // Pre-encode just the filenames once. StrCmpLogicalW is the Windows
    // natural ordering (e.g. DSC2 before DSC10), with an ordinal tiebreaker.
    files.sort_unstable_by(|(a, _), (b, _)| {
        let order = unsafe { StrCmpLogicalW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr())) };
        order.cmp(&0).then_with(|| a.cmp(b))
    });
    let key = wide(selected);
    let index = files
        .iter()
        .position(|(_, file)| file == selected)
        .or_else(|| {
            files.iter().position(|(file, _)| unsafe {
                StrCmpIW(PCWSTR(file.as_ptr()), PCWSTR(key.as_ptr())) == 0
            })
        })?;
    let names = files.into_iter().map(|(_, name)| name).collect();
    Some(Folder { dir, names, index })
}

const MIB: usize = 1024 * 1024;

// Excludes the displayed photo. Limit the look-ahead even on workstations,
// and leave low-memory machines (and very large panoramas) extra headroom.
fn cache_budget() -> usize {
    let mut ram = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut ram) }.is_err() {
        return 0;
    }
    let available = ram.ullAvailPhys.saturating_sub(512 * MIB as u64);
    (128 * MIB as u64)
        .min(available / 16)
        .min(ram.ullTotalPhys / 32) as usize
}

type Stamp = (SystemTime, u64);

fn stamp(path: &Path, speculative: bool) -> Option<Stamp> {
    let meta = if speculative {
        let meta = fs::symlink_metadata(path).ok()?;
        if !meta.is_file() || meta.file_type().is_symlink() {
            return None;
        }
        meta
    } else {
        fs::metadata(path).ok()?
    };
    // FILE_ATTRIBUTE_OFFLINE, RECALL_ON_OPEN, UNPINNED, RECALL_ON_DATA_ACCESS.
    // Don't hydrate cloud placeholders just because they sit beside a photo.
    if speculative && meta.file_attributes() & (0x1000 | 0x40000 | 0x100000 | 0x400000) != 0 {
        return None;
    }
    Some((meta.modified().ok()?, meta.len()))
}

struct Cached {
    path: PathBuf,
    stamp: Stamp,
    photo: Arc<Photo>,
    viewport: (u32, u32),
}

impl Cached {
    fn fits(&self, viewport: (u32, u32)) -> bool {
        self.viewport == viewport || !self.photo.is_preview()
    }
}

#[derive(Default)]
struct Cache {
    mode: Mode,
    active: Option<Cached>,
    adjacent: Vec<Cached>,
}

impl Cache {
    fn select(
        &mut self,
        request: &Request,
        token: &CancelToken,
        cancelled: impl FnMut() -> bool,
    ) -> Frame {
        let path = &request.path;
        let stamp = stamp(path, false);
        let viewport = request.target_viewport();
        if request.intent == Intent::Open || self.mode != request.mode {
            self.mode = request.mode;
            self.adjacent.clear();
            self.active = None;
        }
        if let Some(active) = &self.active
            && active.path == *path
            && Some(active.stamp) == stamp
            && active.fits(viewport)
        {
            return Ok(active.photo.clone());
        }
        let hit = self
            .adjacent
            .iter()
            .position(|item| item.path == *path && Some(item.stamp) == stamp && item.fits(viewport))
            .map(|index| self.adjacent.swap_remove(index).photo);
        self.adjacent
            .retain(|item| request.neighbors.contains(&item.path) && item.fits(request.viewport));
        let budget = cache_budget();
        if self.used() > budget {
            self.adjacent.clear();
        }
        if let Some(previous) = self.active.take()
            && request.neighbors.contains(&previous.path)
            && previous.fits(request.viewport)
            && self.used() + previous.photo.pixels.len() <= budget
        {
            self.adjacent.push(previous);
        }
        let photo = match hit {
            Some(photo) => photo,
            None => Arc::new(decode::load(
                path,
                usize::MAX,
                viewport,
                request.mode,
                token,
                cancelled,
            )?),
        };
        self.active = stamp.map(|stamp| Cached {
            path: path.clone(),
            stamp,
            photo: Arc::clone(&photo),
            viewport,
        });
        if !self.allow_prefetch() {
            self.adjacent.clear();
        }
        Ok(photo)
    }

    fn allow_prefetch(&self) -> bool {
        self.active.as_ref().is_some_and(|frame| {
            let (w, h) = frame.photo.original;
            frame.photo.is_preview() || u64::from(w) * u64::from(h) < 100_000_000
        })
    }

    fn used(&self) -> usize {
        self.adjacent.iter().map(|i| i.photo.pixels.len()).sum()
    }

    fn warm(
        &mut self,
        path: &Path,
        viewport: (u32, u32),
        priority: bool,
        token: &CancelToken,
        cancelled: impl FnMut() -> bool,
    ) {
        if self.adjacent.iter().any(|item| item.path == path) {
            return;
        }
        let Some(stamp) = stamp(path, true) else {
            return;
        };
        let cap = cache_budget();
        // Prefer the direction of travel when only one neighbor will fit.
        if priority && self.used() > cap / 2 {
            self.adjacent.clear();
        }
        let remaining = cap.saturating_sub(self.used());
        if remaining >= MIB
            && let Ok(photo) = decode::load(path, remaining, viewport, self.mode, token, cancelled)
        {
            self.adjacent.push(Cached {
                path: path.to_owned(),
                stamp,
                photo: Arc::new(photo),
                viewport,
            });
        }
    }

    fn wait(&mut self, jobs: &Receiver<Request>) -> Option<Request> {
        if !self.adjacent.is_empty() {
            match jobs.recv_timeout(Duration::from_secs(20)) {
                Ok(job) => return Some(job),
                Err(RecvTimeoutError::Disconnected) => return None,
                Err(RecvTimeoutError::Timeout) => self.adjacent.clear(),
            }
        }
        jobs.recv().ok()
    }
}

// Called between strips, never from the UI. A scan can update the plan for
// the same serial. A requested neighbor already being prefetched can finish.
fn superseded(
    jobs: &Receiver<Request>,
    pending: &mut Option<Request>,
    obsolete: impl FnOnce(&Request) -> bool,
) -> bool {
    loop {
        match jobs.try_recv() {
            Ok(newer) => *pending = Some(newer),
            Err(TryRecvError::Disconnected) => return true,
            Err(TryRecvError::Empty) => return pending.as_ref().is_some_and(obsolete),
        }
    }
}

fn decode_loop(jobs: Receiver<Request>, outbox: Outbox, interrupt: Interrupt) {
    // All COM objects are created, used, and released on this worker.
    if let Err(error) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
        for job in jobs {
            outbox.send(job.serial, Err(error.to_string()));
        }
        return;
    }
    let mut cache = Cache::default();
    let mut serial = None;
    let mut pending = None;
    while let Some(mut job) = pending.take().or_else(|| cache.wait(&jobs)) {
        for newer in jobs.try_iter() {
            job = newer;
        }
        if serial != Some(job.serial) {
            let mut cancelled = || superseded(&jobs, &mut pending, |new| new.serial != job.serial);
            let token = interrupt.begin(&job, None);
            // Check the queue after publishing the cancellation token to
            // close the race with a selection made before registration.
            if cancelled() {
                continue;
            }
            let frame = cache.select(&job, &token, &mut cancelled);
            if cancelled() {
                continue;
            }
            outbox.send(job.serial, frame);
            serial = Some(job.serial);
        }
        if !cache.allow_prefetch() {
            continue;
        }
        // Never spin or poll when idle. Each speculative decode is separated
        // by an interruptible pause, so a burst takes priority over look-ahead.
        for (i, path) in job.neighbors.iter().enumerate() {
            if pending.is_some() {
                break;
            }
            // Give the next photo a head start after an explicit step.
            // Keep the longer grace period on open, refinement and look-back.
            let delay = if i == 0 && job.intent == Intent::Navigate {
                16
            } else {
                90
            };
            match jobs.recv_timeout(Duration::from_millis(delay)) {
                Ok(request) => {
                    pending = Some(request);
                    break;
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    let token = interrupt.begin(&job, Some(path));
                    let mut cancelled = || {
                        superseded(&jobs, &mut pending, |new| {
                            !new.accepts_prefetch(path, job.viewport, job.mode)
                        })
                    };
                    if !cancelled() {
                        cache.warm(path, job.viewport, i == 0, &token, cancelled);
                    }
                }
            }
        }
    }
    unsafe { CoUninitialize() };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn pending_keys_match_immediate_navigation() {
        let mut keys = Navigation::default();
        for step in [-1, -1, 5, i32::MAX, 1, 2, i32::MIN, -1] {
            keys.push(step);
        }
        assert_eq!(keys.resolve(3, 5), 4);
        keys.push(1);
        assert_eq!(keys.resolve(2, 5), 0);
        assert_eq!(keys.resolve(0, 1), 0);
    }

    #[test]
    fn cancellation_keeps_the_latest_request_and_promotes_a_matching_prefetch() {
        let (send, jobs) = mpsc::channel();
        let mut pending = None;
        for serial in 1..=4 {
            send.send(Request {
                mode: Mode::default(),
                serial,
                path: format!("{serial}.jpg").into(),
                intent: Intent::Navigate,
                viewport: (0, 0),
                neighbors: Vec::new(),
            })
            .unwrap();
        }
        assert!(superseded(&jobs, &mut pending, |r| r.serial != 1));
        assert!(!superseded(&jobs, &mut pending, |r| r.path != Path::new("4.jpg")));
        assert_eq!(pending.take().unwrap().serial, 4);
        drop(send);
        assert!(superseded(&jobs, &mut pending, |_| false));
    }

    #[test]
    fn running_neighbor_promotes_only_in_the_same_mode() {
        let mut job = Request {
            serial: 1,
            path: "first.arw".into(),
            mode: Mode::Develop,
            intent: Intent::Open,
            viewport: (1600, 900),
            neighbors: vec!["next.arw".into()],
        };
        let interrupt = Interrupt::default();
        let token = interrupt.begin(&job, Some(&job.neighbors[0]));
        job.serial += 1;
        job.path = "next.arw".into();
        job.intent = Intent::Navigate;
        interrupt.cancel_unless(Some(&job));
        assert!(!token.is_cancelled());
        job.mode = Mode::Camera;
        interrupt.cancel_unless(Some(&job));
        assert!(token.is_cancelled());
        let token = interrupt.begin(&job, None);
        interrupt.cancel_unless(Some(&job));
        assert!(!token.is_cancelled());
        job.serial += 1;
        interrupt.cancel_unless(Some(&job));
        assert!(token.is_cancelled());
        let token = interrupt.begin(&job, None);
        interrupt.cancel_unless(None);
        assert!(token.is_cancelled());
    }

    #[test]
    fn switching_mode_invalidates_an_equal_size_cached_camera_jpeg() {
        let path = std::env::temp_dir().join(format!("noir-mode-{}.dng", std::process::id()));
        fs::write(&path, bmp(128)).unwrap();
        let mut cache = Cache {
            mode: Mode::Camera,
            active: Some(Cached {
                path: path.clone(),
                stamp: stamp(&path, false).unwrap(),
                photo: Arc::new(Photo {
                    source: decode::Source::Camera,
                    width: 1,
                    height: 1,
                    original: (1, 1),
                    pixels: vec![128, 0, 0, 255],
                }),
                viewport: (0, 0),
            }),
            adjacent: Vec::new(),
        };
        let mut job = Request {
            serial: 2,
            path: path.clone(),
            mode: Mode::Camera,
            intent: Intent::Refine,
            viewport: (1280, 720),
            neighbors: Vec::new(),
        };
        let token = CancelToken::new();
        assert_eq!(
            cache.select(&job, &token, || false).unwrap().source,
            decode::Source::Camera
        );
        job.mode = Mode::Develop;
        // No sensor data. Neither the cache nor a generic WIC decoder may
        // turn the renamed BMP into a successful sensor rendition.
        let result = cache.select(&job, &token, || false);
        fs::remove_file(path).unwrap();
        assert!(result.is_err());
        assert!(cache.active.is_none());
    }

    #[test]
    fn refinement_survives_a_late_scan_and_never_changes_neighbor_resolution() {
        let (requests, jobs) = mpsc::channel();
        let (scans, directories) = mpsc::channel();
        let results = Arc::new(Mutex::new(Results::default()));
        let mut loader = Loader::new(HWND::default());
        loader.workers = Some(Workers {
            interrupt: Interrupt::default(),
            stopped: false,
            requests,
            scans,
            results: results.clone(),
        });
        loader.set_viewport(1280, 720);
        loader.open("a.jpg".into());
        let open = jobs.try_recv().unwrap();
        let (epoch, path) = directories.try_recv().unwrap();
        assert_eq!(open.target_viewport(), (1280, 720));
        loader.refine();
        let detail = jobs.try_recv().unwrap();
        assert_eq!(detail.path, path);
        assert!(detail.serial > open.serial);
        assert_eq!(detail.target_viewport(), (0, 0));
        assert!(!detail.accepts_prefetch(&path, (1280, 720), Mode::Develop));

        *results.lock().unwrap() = Results {
            folder: Some((
                epoch,
                Folder {
                    dir: path.parent().unwrap().into(),
                    names: vec!["a.jpg".into(), "b.jpg".into()],
                    index: 0,
                },
            )),
            frame: Some((open.serial, Err("stale preview".into()))),
        };
        assert!(loader.poll().is_none());
        let replan = jobs.try_recv().unwrap();
        assert_eq!(replan.serial, detail.serial);
        assert_eq!(replan.target_viewport(), (0, 0));
        assert_eq!(replan.viewport, (1280, 720));
        assert_eq!(loader.position(), Some((1, 2)));
        assert!(directories.try_recv().is_err());

        loader.step(1);
        let next = jobs.try_recv().unwrap();
        assert!(next.accepts_prefetch(&replan.neighbors[0], replan.viewport, Mode::Develop));
        assert_eq!(next.target_viewport(), (1280, 720));
        results.lock().unwrap().frame = Some((detail.serial, Err("stale detail".into())));
        assert!(loader.poll().is_none());
        assert_eq!(loader.position(), Some((2, 2)));
        loader.set_viewport(0, 0);
        loader.step(-1);
        assert_eq!(jobs.try_recv().unwrap().target_viewport(), (0, 0));
    }

    fn bmp(blue: u8) -> [u8; 58] {
        let mut image = [0; 58];
        image[0..2].copy_from_slice(b"BM");
        image[2] = 58;
        image[10] = 54;
        image[14] = 40;
        image[18] = 1;
        image[22] = 1;
        image[26] = 1;
        image[28] = 24;
        image[54] = blue;
        image
    }

    fn wait_for(loader: &mut Loader, position: (usize, usize)) -> Arc<Photo> {
        let start = Instant::now();
        let mut ready = None;
        loop {
            if let Some(frame) = loader.poll() {
                ready = Some((loader.serial, frame.unwrap()));
            }
            if loader.position() == Some(position)
                && let Some((serial, photo)) = ready.take()
                && serial == loader.serial
            {
                return photo;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "no frame for {position:?}"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn early_navigation_cache_invalidation_and_reopen() {
        let dir = std::env::temp_dir().join(format!("noir-loader-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let files = ["测试1.bmp", "测试2.BMP", "测试10.bmp", "notes.md"].map(|f| dir.join(f));
        for (i, path) in files.iter().enumerate() {
            fs::write(path, bmp(i as u8)).unwrap();
        }
        let mut loader = Loader::new(HWND::default());
        loader.open(files[0].clone());
        loader.step(1);
        let second = wait_for(&mut loader, (2, 3));
        assert_eq!(second.pixels[0], 1);
        loader.step(1);
        assert_eq!(wait_for(&mut loader, (3, 3)).pixels[0], 2);
        loader.step(-1);
        let cached = wait_for(&mut loader, (2, 3));
        if cache_budget() >= MIB {
            assert!(Arc::ptr_eq(&second, &cached));
        }
        loader.step(-1);
        assert_eq!(wait_for(&mut loader, (1, 3)).pixels[0], 0);
        let mut modified = bmp(9).to_vec();
        modified.push(0); // force a changed fingerprint even on coarse time stamps
        fs::write(&files[1], modified).unwrap();
        loader.step(1);
        assert_eq!(wait_for(&mut loader, (2, 3)).pixels[0], 9);

        loader.open(files[0].clone());
        loader.open(files[1].clone());
        loader.step(i32::MAX);
        assert_eq!(wait_for(&mut loader, (3, 3)).pixels[0], 2);
        for _ in 0..301 {
            loader.step(1);
        }
        assert_eq!(wait_for(&mut loader, (1, 3)).pixels[0], 0);
        drop(loader);
        for path in files {
            fs::remove_file(path).unwrap();
        }
        fs::remove_dir(dir).unwrap();
    }
}
