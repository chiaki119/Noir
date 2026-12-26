//! Two blocking workers. Enumeration never delays opening the selected file,
//! and only one decoder can allocate a full-size frame at once.
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    fs,
    os::windows::{ffi::OsStrExt, fs::FileTypeExt},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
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
    detail::{Area, Delivery, Detail},
    lang::tr,
    raw::Mode,
};
use flashraw::CancelToken;

mod revision;
use revision::fingerprint;
pub(crate) use revision::{Stamp, stamp};

type Frame = Result<Arc<Photo>, String>;
type Scan = Result<Folder, &'static str>;

#[derive(Debug)]
enum Failure {
    Image(String),
    Changed,
    // Only the folder worker can decide whether an unrecognized path
    // opens a directory, is unsupported, or is temporarily inaccessible.
    AwaitScan,
}

// Publish the fingerprint and the pixels atomically. The decoder's active
// cache can already belong to another selection by the time the UI polls.
type Decoded = Result<(Arc<Photo>, Option<Stamp>), Failure>;

fn unavailable() -> &'static str {
    tr(
        "Could not open this file or folder",
        "无法打开此文件或文件夹",
    )
}

// One slot per worker. Even a blocked window can't accumulate a queue of
// 100-MiB frames. The serial check in poll still protects against stale work.
#[derive(Default)]
struct Results {
    folder: Option<(u64, Scan)>,
    frame: Option<(u64, Decoded)>,
    detail: Option<(u64, Detail)>,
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

    fn send(&self, serial: u64, frame: Decoded) {
        self.publish(|results| results.frame.replace((serial, frame)));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Intent {
    Open,
    OpenFull,
    Navigate,
    Refine(Option<Area>),
    Peek(Area),
    Compact,
    KeepPreview,
}

impl Intent {
    fn upgrade(self) -> bool {
        matches!(self, Self::Refine(_) | Self::Peek(_))
    }

    fn full_density(self) -> bool {
        self == Self::OpenFull || self.upgrade()
    }
}

struct Request {
    mode: Mode,
    serial: u64,
    opened: u64,
    path: PathBuf,
    intent: Intent,
    displayed: Option<Stamp>,
    viewport: (u32, u32),
    neighbors: Vec<PathBuf>,
}

impl Request {
    fn changed_on_disk(&self) -> bool {
        self.intent.upgrade() && self.displayed != stamp(&self.path, false)
    }

    fn target_viewport(&self) -> (u32, u32) {
        if self.intent.full_density() {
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
    displayed: Option<Stamp>,
    file_changed: bool,
    scope: Arc<Scope>,
    scanning: bool,
    pub detail: Option<Detail>,
    folder: Option<Folder>,
    pending: Navigation,
    direction: i64,
    intent: Intent,
    viewport: (u32, u32),
}

// Keep the full input list so F5 can bring a temporarily unavailable file
// back to its original place. Stale queued scans hold only weak references.
enum Scope {
    Directory(Option<isize>),
    Selection(Vec<PathBuf>),
}

struct ScanRequest {
    id: u64,
    path: PathBuf,
    scope: Weak<Scope>,
    // Move a completed listing and its input list together. A new open
    // cannot queue another completed listing until this one is consumed.
    retired: Option<(Folder, Arc<Scope>)>,
}

struct Workers {
    interrupt: Interrupt,
    stopped: bool,
    requests: Sender<Request>,
    scans: Sender<ScanRequest>,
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
            displayed: None,
            file_changed: false,
            scope: Arc::new(Scope::Directory(None)),
            scanning: false,
            detail: None,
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
    pub fn refine(&mut self, area: Option<Area>, peek: bool) {
        if self.path.is_some() {
            self.intent = match area {
                Some(area) if peek => Intent::Peek(area),
                _ => Intent::Refine(area),
            };
            self.serial += 1;
            self.request();
        }
    }

    pub fn peeking(&self) -> bool {
        matches!(self.intent, Intent::Peek(_))
    }

    pub fn cancel_refinement(&mut self) {
        self.intent = Intent::KeepPreview;
        self.serial += 1;
        self.request();
    }

    pub fn compact(&mut self) {
        self.intent = Intent::Compact;
        self.serial += 1;
        self.request();
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: Mode, detail: bool) -> bool {
        if self.mode == mode || !self.path().is_some_and(crate::raw::is_raw) {
            return false;
        }
        self.mode = mode;
        self.displayed = None;
        self.file_changed = false;
        self.intent = if detail {
            Intent::OpenFull
        } else {
            Intent::Open
        };
        self.serial += 1;
        self.request();
        true
    }

    pub fn open(&mut self, path: PathBuf) {
        let explorer = if self.window == 0 {
            None
        } else {
            crate::explorer::foreground()
        };
        self.begin(path, Arc::new(Scope::Directory(explorer)));
    }

    pub fn open_paths(&mut self, mut paths: Vec<PathBuf>) -> bool {
        if paths.len() == 1 {
            self.open(paths.pop().unwrap());
            return true;
        }
        // An explicit list never implicitly opens its parent directory, even
        // if filtering leaves only one picture. No file I/O on the UI thread.
        let Some(first) = paths.iter().find(|p| decode::supported(p)).cloned() else {
            return false;
        };
        self.begin(first, Arc::new(Scope::Selection(paths)));
        true
    }

    pub fn is_selection(&self) -> bool {
        matches!(*self.scope, Scope::Selection(_))
    }

    pub fn reopen(&mut self, path: PathBuf) {
        self.begin(path, Arc::clone(&self.scope));
    }

    fn begin(&mut self, path: PathBuf, scope: Arc<Scope>) {
        let path = std::path::absolute(&path).unwrap_or(path);
        let previous = std::mem::replace(&mut self.scope, scope);
        let retired = self.folder.take().map(|folder| (folder, previous));
        self.path = Some(path.clone());
        self.displayed = None;
        self.file_changed = false;
        self.scanning = true;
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
        if let Some(workers) = &mut self.workers
            && workers
                .scans
                .send(ScanRequest {
                    id: self.serial,
                    path,
                    scope: Arc::downgrade(&self.scope),
                    retired,
                })
                .is_err()
        {
            workers.stopped = true;
            self.scanning = false;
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
            opened: self.opened.load(Ordering::Relaxed),
            path: path.clone(),
            intent: self.intent,
            displayed: self.displayed,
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
                Err(Failure::Image(
                    tr(
                        "Image worker unavailable. Press F5 to retry",
                        "解码线程不可用，按 F5 重试",
                    )
                    .into(),
                )),
            );
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn displayed_stamp(&self) -> Option<Stamp> {
        self.displayed
    }

    pub fn file_changed(&self) -> bool {
        self.file_changed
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
        let selection = just_scanned && self.is_selection();
        let Some(folder) = &mut self.folder else {
            return;
        };
        let new_index = self.pending.resolve(folder.index, folder.names.len());
        self.pending = Navigation::default();
        // Resolve a directory to its first picture, or a removed item to
        // the next survivor. The temporary input path is now obsolete.
        let resolved = (selection && self.path.as_ref() != Some(&folder.at(0)))
            || (just_scanned && self.path.as_ref() == Some(&folder.dir));
        if new_index != folder.index || resolved {
            self.serial += 1;
            self.intent = if new_index == folder.index {
                Intent::Open
            } else {
                Intent::Navigate
            };
            folder.index = new_index;
            self.path = Some(folder.at(0));
            self.displayed = None;
            self.file_changed = false;
        } else if !just_scanned {
            return;
        }
        // Adding the directory to an existing selection updates the prefetch
        // plan without invalidating the first frame (same serial).
        self.request();
    }

    pub fn poll(&mut self) -> Option<Frame> {
        let epoch = self.opened.load(Ordering::Relaxed);
        let ready = {
            let workers = self.workers.as_ref()?;
            let mut results = workers.results.lock().unwrap();
            // A first image never waits for a folder scan. Don't flash a
            // codec error for a folder or an absent item in a selection.
            if self.scanning
                && !workers.stopped
                && results.folder.as_ref().is_none_or(|(id, _)| *id != epoch)
                && let Some((id, Err(error))) = &results.frame
                && *id == self.serial
                && (matches!(error, Failure::AwaitScan)
                    || (self.is_selection()
                        && matches!(self.intent, Intent::Open | Intent::OpenFull)))
            {
                return None;
            }
            // Leave a stale directory for the folder worker to replace.
            // Freeing thousands of names here would stall the window.
            Results {
                folder: results.folder.take_if(|(id, _)| *id == epoch),
                frame: results.frame.take(),
                detail: results.detail.take(),
            }
        };
        if let Some((_, folder)) = ready.folder {
            self.scanning = false;
            self.folder = match folder {
                Ok(folder) => Some(folder),
                Err(message) => {
                    // A delayed probe for this same directory cannot turn an
                    // empty-folder explanation into a generic codec error.
                    self.serial += 1;
                    self.detail = None;
                    return Some(Err(message.into()));
                }
            };
            self.apply_navigation(true);
        }
        // A late scan in the same batch can apply keys pressed during startup.
        // Discard stale frames before deciding if a fresh crop is redundant.
        let frame = ready.frame.filter(|(serial, _)| *serial == self.serial);
        self.detail = ready
            .detail
            .filter(|(serial, _)| *serial == self.serial && frame.is_none())
            .map(|(_, part)| part);
        frame.map(|(_, frame)| {
            self.file_changed = matches!(frame, Err(Failure::Changed));
            match frame {
                Ok((photo, stamp)) => {
                    self.displayed = stamp;
                    Ok(photo)
                }
                Err(Failure::Image(message)) => Err(message),
                Err(Failure::Changed) => Err(tr(
                    "File changed. Press F5 to reload",
                    "文件已更改，按 F5 重新加载",
                )
                .into()),
                Err(Failure::AwaitScan) => Err(unavailable().into()),
            }
        })
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        // Stop a long directory walk without joining a worker from the UI.
        self.opened.store(0, Ordering::Relaxed);
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        // Also interrupt the decoder when retrying a failed folder worker.
        self.interrupt.cancel_unless(None);
    }
}

impl Workers {
    fn start(window: usize, opened: Arc<AtomicU64>) -> Self {
        let results = Arc::new(Mutex::new(Results::default()));
        let (requests, jobs) = mpsc::channel();
        let (scans, directories) = mpsc::channel::<ScanRequest>();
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
            for ScanRequest {
                id,
                path,
                scope,
                retired,
            } in directories
            {
                drop(retired);
                let obsolete = || opened.load(Ordering::Relaxed) != id;
                if obsolete() {
                    continue;
                }
                let Some(scope) = scope.upgrade() else {
                    continue;
                };
                let folder = match scope.as_ref() {
                    Scope::Directory(explorer) => scan(&path, *explorer, obsolete),
                    Scope::Selection(paths) => selection(&path, paths, obsolete).map(Ok),
                };
                if let Some(folder) = folder {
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
    // Directory scans store only basenames. Selections may span drives, so
    // they keep absolute paths with an empty base. Both share the same walk.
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

type Entry = (Vec<u16>, OsString);
const SORT_RUN: usize = 2048;

fn natural_order((a, _): &Entry, (b, _): &Entry) -> std::cmp::Ordering {
    // SAFETY: wide() terminates both names. Use an ordinal tiebreaker
    // for distinct filenames that compare equal in the Windows shell.
    let order = unsafe { StrCmpLogicalW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr())) };
    order.cmp(&0).then_with(|| a.cmp(b))
}

fn natural_names(mut files: Vec<Entry>, obsolete: impl Fn() -> bool) -> Option<Vec<OsString>> {
    // Do not interrupt a sort by changing the comparator mid-run. A new
    // selection can instead preempt us at any boundary between short runs.
    for run in files.chunks_mut(SORT_RUN) {
        if obsolete() {
            return None;
        }
        run.sort_unstable_by(natural_order);
    }
    if obsolete() {
        return None;
    }
    let n = files.len();
    // One ordinary folder is a single in-place sort. Already ordered large
    // directories also skip the merge entirely.
    if (SORT_RUN..n)
        .step_by(SORT_RUN)
        .all(|i| natural_order(&files[i - 1], &files[i]).is_le())
    {
        return Some(files.into_iter().map(|(_, name)| name).collect());
    }

    // Each leaf holds the first unconsumed index of a sorted run. Internal
    // nodes hold the smaller child, so advancing one run costs just one
    // shell comparison per level. Index n marks an empty or exhausted run.
    fn update(tree: &mut [usize], node: usize, files: &[Entry]) {
        let (a, b) = (tree[node * 2], tree[node * 2 + 1]);
        tree[node] = if a == files.len()
            || (b != files.len() && natural_order(&files[b], &files[a]).is_lt())
        {
            b
        } else {
            a
        };
    }
    let leaves = n.div_ceil(SORT_RUN).next_power_of_two();
    let mut tree = vec![n; leaves * 2];
    for (slot, start) in tree[leaves..].iter_mut().zip((0..n).step_by(SORT_RUN)) {
        *slot = start;
    }
    for node in (1..leaves).rev() {
        update(&mut tree, node, &files);
    }
    let mut names = Vec::with_capacity(n);
    for emitted in 0..n {
        if emitted % 256 == 0 && obsolete() {
            return None;
        }
        let i = tree[1];
        names.push(std::mem::take(&mut files[i].1));
        let mut node = leaves + i / SORT_RUN;
        tree[node] = if (i + 1).is_multiple_of(SORT_RUN) {
            n
        } else {
            i + 1
        };
        while node > 1 {
            node /= 2;
            update(&mut tree, node, &files);
        }
    }
    Some(names)
}

fn selection(path: &Path, paths: &[PathBuf], obsolete: impl Fn() -> bool) -> Option<Folder> {
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    let mut index = 0;
    for candidate in paths {
        if obsolete() {
            return None;
        }
        if !decode::supported(candidate) {
            continue;
        }
        // Resolve lexical aliases without canonicalizing, following links or
        // replacing ill-formed UTF-16 with the Unicode replacement character.
        let Ok(candidate) = std::path::absolute(candidate) else {
            continue;
        };
        if !seen.insert(candidate.as_os_str().to_ascii_lowercase()) {
            continue;
        }
        if candidate == path {
            // If this entry vanished, keep the one that followed it.
            index = names.len();
        }
        if fs::symlink_metadata(&candidate)
            .is_ok_and(|m| m.is_file() || m.file_type().is_symlink_file())
        {
            names.push(candidate.into_os_string());
        }
    }
    if obsolete() {
        return None;
    }
    if names.is_empty() {
        // Complete the scan even if no file remains, so the direct error is
        // visible and the original input list can be retried with F5.
        names.push(path.as_os_str().to_owned());
    }
    Some(Folder {
        dir: PathBuf::new(),
        index: index % names.len(),
        names,
    })
}

fn scan(path: &Path, explorer: Option<isize>, obsolete: impl Fn() -> bool) -> Option<Scan> {
    let metadata = fs::metadata(path);
    if obsolete() {
        return None;
    }
    let directory = metadata.as_ref().is_ok_and(|m| m.is_dir());
    if !directory && !decode::supported(path) {
        // Never enumerate an unsupported file's siblings or probe its bytes.
        return Some(Err(if metadata.is_ok() {
            tr("Unsupported file type", "暂不支持这种文件类型")
        } else {
            unavailable()
        }));
    }
    let (dir, selected) = if directory {
        (path.to_owned(), None)
    } else {
        (path.parent()?.to_owned(), path.file_name())
    };
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(_) if directory => {
            return Some(Err(tr("Could not read this folder", "无法读取此文件夹")));
        }
        // Reading a known file may still work without directory permissions.
        Err(_) => {
            return Some(Ok(Folder {
                dir,
                names: vec![selected?.to_owned()],
                index: 0,
            }));
        }
    };
    let order = explorer.and_then(|id| crate::explorer::Order::start(id, dir.clone()));
    let mut files = Vec::new();
    for item in entries.flatten() {
        if obsolete() {
            return None;
        }
        let name = item.file_name();
        if decode::supported(Path::new(&name))
            && item
                .file_type()
                .is_ok_and(|ty| ty.is_file() || ty.is_symlink_file())
        {
            files.push((wide(&name), name));
        }
    }
    if obsolete() {
        return None;
    }
    if directory && files.is_empty() {
        return Some(Err(tr(
            "No supported pictures in this folder",
            "此文件夹中没有支持的图片",
        )));
    }
    // Keep a missing selection as a navigable error, just like a damaged
    // picture. A user can still step out of it or press F5 after restoring it.
    let selected = selected.map(|selected| {
        let key = wide(selected);
        files
            .iter()
            .find(|(_, name)| name == selected)
            .or_else(|| {
                files.iter().find(|(file, _)| unsafe {
                    StrCmpIW(PCWSTR(file.as_ptr()), PCWSTR(key.as_ptr())) == 0
                })
            })
            .map(|(_, name)| name.to_owned())
            .unwrap_or_else(|| {
                files.push((key, selected.to_owned()));
                selected.to_owned()
            })
    });
    let names = if files.len() > 1 && order.is_some_and(|o| o.apply(&mut files, &obsolete)) {
        files.into_iter().map(|(_, name)| name).collect()
    } else {
        natural_names(files, &obsolete)?
    };
    if obsolete() {
        return None;
    }
    let index = selected
        .and_then(|s| names.iter().position(|name| *name == s))
        .unwrap_or(0);
    Some(Ok(Folder { dir, names, index }))
}

const MIB: usize = 1024 * 1024;

// Give short, repeated checks a grace period even under memory pressure.
pub fn detail_retention(bytes: usize) -> u32 {
    let budget = cache_budget();
    if budget < 64 * MIB {
        1800
    } else if bytes > 128 * MIB {
        9000
    } else {
        16000
    }
}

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

#[derive(Clone)]
struct Cached {
    path: PathBuf,
    stamp: Stamp,
    photo: Arc<Photo>,
    viewport: (u32, u32),
}

impl Cached {
    fn fits(&self, viewport: (u32, u32)) -> bool {
        if !self.photo.is_preview() {
            return true;
        }
        if viewport.0 == 0 || viewport.1 == 0 {
            return false;
        }
        // Sensor previews are always reduced exactly once, independent
        // of the window. A small resize shouldn't redevelop every neighbor.
        self.viewport == viewport
            || (self.photo.source == decode::Source::Sensor
                && self.photo.half_canvas().is_some_and(|(w, h)| {
                    !self.photo.needs_detail(
                        (viewport.0 as f64 / w as f64).min(viewport.1 as f64 / h as f64),
                    )
                }))
    }
}

// A zoom or navigation can reject a finished overview while its notification
// is in flight. Neither raster should be kept alive just for the cache. On
// the next request, recover whichever image the window actually retained.
struct Offered {
    path: PathBuf,
    stamp: Stamp,
    viewport: (u32, u32),
    full: Weak<Photo>,
    overview: Weak<Photo>,
}

#[derive(Default)]
struct Cache {
    mode: Mode,
    opened: u64,
    active: Option<Cached>,
    offered: Option<Offered>,
    adjacent: Vec<Cached>,
}

impl Cache {
    fn resolve_offer(&mut self) {
        if let Some(offer) = self.offered.take() {
            debug_assert!(self.active.is_none());
            // If a new request won the race with the notification, the
            // window still holds the full image and the outbox the overview.
            self.active = offer
                .full
                .upgrade()
                .or_else(|| offer.overview.upgrade())
                .map(|photo| Cached {
                    path: offer.path,
                    stamp: offer.stamp,
                    viewport: offer.viewport,
                    photo,
                });
        }
    }

    fn select(
        &mut self,
        request: &Request,
        token: &CancelToken,
        delivery: Option<Delivery<'_>>,
        mut cancelled: impl FnMut() -> bool,
    ) -> Decoded {
        self.resolve_offer();
        let path = &request.path;
        let viewport = request.target_viewport();
        // A scan plus queued arrow keys can supersede the Open request before
        // it reaches the decoder. F5 must bypass the cache even in that race.
        if matches!(request.intent, Intent::Open | Intent::OpenFull)
            || self.opened != request.opened
            || self.mode != request.mode
        {
            self.mode = request.mode;
            self.opened = request.opened;
            self.adjacent.clear();
            self.active = None;
        }
        let supported = decode::supported(path);
        let metadata = supported.then(|| fs::metadata(path).ok()).flatten();
        let stamp = metadata.as_ref().and_then(|meta| fingerprint(path, meta));
        // An upgrade augments a preview the UI still owns, even if a
        // cancelled full decode has already evicted it from this cache.
        if request.intent.upgrade() {
            if request.displayed.is_none() {
                return Err(Failure::Image(String::new()));
            }
            if stamp != request.displayed {
                return Err(Failure::Changed);
            }
        }
        if !supported || metadata.as_ref().is_some_and(fs::Metadata::is_dir) {
            // A name in an existing snapshot can turn into a folder. Never
            // leave the previous file pinned as the active image on error.
            self.active = None;
            return Err(Failure::AwaitScan);
        }
        // A metadata call on a slow share can outlive several selections.
        // Re-check before opening the codec or touching the neighbor cache.
        if cancelled() {
            return Err(Failure::Image(String::new()));
        }
        if let Some(active) = &self.active
            && active.path == *path
            && Some(active.stamp) == stamp
            && active.fits(viewport)
        {
            return Ok((active.photo.clone(), stamp));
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
        // Keep the existing Arc during an upgrade, so a cancelled glance
        // can still be followed by normal directional prefetch.
        if !request.intent.full_density()
            && let Some(previous) = self.active.take()
            && request.neighbors.contains(&previous.path)
            && previous.fits(request.viewport)
            && self.used() + previous.photo.pixels.len() <= budget
        {
            self.adjacent.push(previous);
        }
        let photo = match hit {
            Some(photo) => Ok(photo),
            None => decode::load(
                path,
                usize::MAX,
                viewport,
                request.mode,
                token,
                delivery,
                || token.is_cancelled() || cancelled(),
            )
            .map(Arc::new)
            .map_err(Failure::Image),
        };
        // A final codec call may have raced a quick Z release. Keep the
        // active preview until we know this full result is still wanted.
        if request.intent.full_density() && (token.is_cancelled() || cancelled()) {
            return Err(Failure::Image(String::new()));
        }
        if request.changed_on_disk() {
            return Err(Failure::Changed);
        }
        let photo = photo?;
        self.active = stamp.map(|stamp| Cached {
            path: path.clone(),
            stamp,
            photo: Arc::clone(&photo),
            viewport,
        });
        if !self.allow_prefetch() {
            self.adjacent.clear();
        }
        Ok((photo, stamp))
    }

    fn compact(
        &mut self,
        job: &Request,
        mut cancelled: impl FnMut() -> bool,
    ) -> Option<Arc<Photo>> {
        self.resolve_offer();
        let current = self.active.as_ref()?;
        if self.opened != job.opened
            || self.mode != job.mode
            || current.path != job.path
            || Some(current.stamp) != job.displayed
            || stamp(&current.path, false)? != current.stamp
        {
            return None;
        }
        if current.photo.is_preview() {
            return Some(current.photo.clone());
        }
        let overview = Arc::new(current.photo.overview(&mut cancelled)?);
        if cancelled() || stamp(&current.path, false)? != current.stamp {
            return None;
        }
        let current = self.active.take()?;
        self.offered = Some(Offered {
            path: current.path,
            stamp: current.stamp,
            viewport: job.viewport,
            full: Arc::downgrade(&current.photo),
            overview: Arc::downgrade(&overview),
        });
        Some(overview)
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
        mut cancelled: impl FnMut() -> bool,
    ) {
        if self.adjacent.iter().any(|item| item.path == path) {
            return;
        }
        let Some(stamp) = stamp(path, true) else {
            return;
        };
        // Never evict a useful previous GFX/α7CR preview just to discover
        // that the next full sensor file exceeds the read-ahead ceiling.
        if cancelled() || !crate::raw::may_prefetch(path, self.mode, stamp.bytes) {
            return;
        }
        let cap = cache_budget();
        // Prefer the direction of travel when only one neighbor will fit.
        if priority && self.used() > cap / 2 {
            self.adjacent.clear();
        }
        let remaining = cap.saturating_sub(self.used());
        if remaining >= MIB
            && let Ok(photo) = decode::load(
                path,
                remaining,
                viewport,
                self.mode,
                token,
                None,
                &mut cancelled,
            )
            && !cancelled()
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

// Begin reading immediately only after a second, prompt step in the
// predicted direction. Leave a grace period for reversals and single steps.
fn read_ahead_delay(
    expected: &mut Option<(PathBuf, Instant)>,
    job: &Request,
    now: Instant,
) -> Duration {
    let previous = expected.take();
    if job.intent != Intent::Navigate {
        return Duration::from_millis(90);
    }
    *expected = job
        .neighbors
        .first()
        .map(|p| (p.clone(), now + Duration::from_millis(150)));
    if previous.is_some_and(|(path, until)| job.path == path && now <= until) {
        Duration::ZERO
    } else {
        Duration::from_millis(16)
    }
}

fn decode_loop(jobs: Receiver<Request>, outbox: Outbox, interrupt: Interrupt) {
    // All COM objects are created, used, and released on this worker.
    if let Err(error) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
        for job in jobs {
            outbox.send(job.serial, Err(Failure::Image(error.to_string())));
        }
        return;
    }
    let mut cache = Cache::default();
    let mut serial = None;
    let mut pending = None;
    let mut expected = None;
    while let Some(mut job) = pending.take().or_else(|| cache.wait(&jobs)) {
        for newer in jobs.try_iter() {
            job = newer;
        }
        if job.intent == Intent::KeepPreview {
            // A full result may have beaten the cancel but lost its serial.
            // The UI still owns a usable preview. Resume its neighbor plan
            // even when a very short glance interrupted the original delay.
            cache.resolve_offer();
            if cache.active.as_ref().is_some_and(|c| !c.photo.is_preview()) {
                cache.active = None;
            }
            serial = Some(job.serial);
        }
        if serial != Some(job.serial) {
            let mut cancelled = || superseded(&jobs, &mut pending, |new| new.serial != job.serial);
            let token = interrupt.begin(&job, None);
            // Check the queue after publishing the cancellation token to
            // close the race with a selection made before registration.
            if cancelled() {
                continue;
            }
            let mut complete = false;
            let frame = if job.intent == Intent::Compact {
                cache
                    .compact(&job, &mut cancelled)
                    .map(|photo| (photo, job.displayed))
                    .ok_or_else(|| Failure::Image(String::new()))
            } else {
                let mut changed = false;
                let mut send = |detail: Detail| {
                    if token.is_cancelled() {
                        return;
                    }
                    // In particular, a RAW peek can publish only this crop.
                    // A check at full-frame completion would be too late.
                    if job.changed_on_disk() {
                        changed = true;
                        token.cancel();
                        return;
                    }
                    // A held Z needs just the visible region. Stop at the
                    // boundary before allocating a full frame. With no
                    // eligible region we still get the normal full render.
                    if matches!(job.intent, Intent::Peek(_)) {
                        complete = true;
                        token.cancel();
                    }
                    outbox.publish(|r| r.detail.replace((job.serial, detail)));
                };
                let delivery = match job.intent {
                    Intent::Refine(Some(area)) | Intent::Peek(area) => Some(Delivery {
                        area,
                        only: matches!(job.intent, Intent::Peek(_)),
                        send: &mut send,
                    }),
                    _ => None,
                };
                let result = cache.select(&job, &token, delivery, &mut cancelled);
                if changed {
                    Err(Failure::Changed)
                } else {
                    result
                }
            };
            if cancelled() {
                continue;
            }
            if !complete {
                outbox.send(job.serial, frame);
            }
            serial = Some(job.serial);
        }
        if job.intent == Intent::Compact
            || (job.intent != Intent::KeepPreview && !cache.allow_prefetch())
        {
            expected = None;
            continue;
        }
        let lead = read_ahead_delay(&mut expected, &job, Instant::now());
        for (i, path) in job.neighbors.iter().enumerate() {
            if pending.is_some() {
                break;
            }
            // Even with a zero delay, an already queued selection wins.
            let delay = if i == 0 {
                lead
            } else {
                Duration::from_millis(90)
            };
            match jobs.recv_timeout(delay) {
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

    fn interleaved_names(n: usize) -> Vec<Entry> {
        let runs = n.div_ceil(SORT_RUN);
        (0..n)
            .map(|i| {
                let id = i % SORT_RUN * runs + i / SORT_RUN;
                let name = OsString::from(format!("图像{id}.jpg"));
                (wide(&name), name)
            })
            .collect()
    }

    #[test]
    fn large_folder_merge_matches_windows_sort_and_ordinal_ties() {
        // Include a partially filled last run and an absent fourth leaf.
        let mut files = interleaved_names(2 * SORT_RUN + 17);
        for (i, name) in [
            (5, "DSC2.jpg"),
            (SORT_RUN, "dsc2.jpg"),
            (2 * SORT_RUN, "DSC02.jpg"),
        ] {
            let name = OsString::from(name);
            files[i] = (wide(&name), name);
        }
        let mut reference = files.clone();
        reference.sort_unstable_by(natural_order);
        let expected: Vec<_> = reference.iter().map(|(_, name)| name.clone()).collect();
        assert_eq!(natural_names(files, || false).unwrap(), expected);
        assert_eq!(natural_names(reference, || false).unwrap(), expected);
        let exact = natural_names(interleaved_names(2 * SORT_RUN), || false).unwrap();
        assert_eq!(exact.len(), 2 * SORT_RUN);
        assert!(
            exact
                .iter()
                .enumerate()
                .all(|(i, s)| *s == OsString::from(format!("图像{i}.jpg")))
        );
        assert!(natural_names(vec![], || false).unwrap().is_empty());
    }

    #[test]
    fn superseded_sort_stops_between_runs_and_during_merge() {
        use std::cell::Cell;
        // First cancel before sorting run two. Then allow all three runs
        // and the first segment of the merge to finish before cancelling.
        for stop in [2, 6] {
            let checks = Cell::new(0);
            let result = natural_names(interleaved_names(2 * SORT_RUN + 17), || {
                checks.set(checks.get() + 1);
                checks.get() == stop
            });
            assert!(result.is_none());
            assert_eq!(checks.get(), stop);
        }
    }

    #[test]
    fn folder_worker_reclaims_displayed_and_undelivered_listings() {
        let (requests, _jobs) = mpsc::channel();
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
        assert!(loader.open_paths(vec!["a.jpg".into(), "b.jpg".into()]));
        let first = directories.try_recv().unwrap();
        let listing = || Folder {
            dir: PathBuf::new(),
            names: vec![first.path.as_os_str().to_owned()],
            index: 0,
        };
        results.lock().unwrap().folder = Some((first.id, Ok(listing())));
        assert!(loader.poll().is_none());
        assert_eq!(loader.position(), Some((1, 1)));
        loader.open("other.jpg".into());
        let second = directories.try_recv().unwrap();
        let retired = second.retired.unwrap();
        assert_eq!(retired.0.at(0), first.path);
        assert!(first.scope.upgrade().is_some());
        drop(retired);
        assert!(first.scope.upgrade().is_none());
        assert!(loader.position().is_none());

        // An obsolete result can reach the slot between a new open and
        // the next poll. Only the worker replacing it should reclaim it.
        results.lock().unwrap().folder = Some((first.id, Ok(listing())));
        assert!(loader.poll().is_none());
        assert_eq!(results.lock().unwrap().folder.as_ref().unwrap().0, first.id);
        assert!(loader.position().is_none());
        assert!(loader.open_paths(vec!["c.jpg".into(), "d.jpg".into()]));
        let queued = directories.try_recv().unwrap();
        loader.open("last.jpg".into());
        assert!(queued.scope.upgrade().is_none());
    }

    #[test]
    fn only_fast_consecutive_steps_skip_the_read_ahead_delay() {
        let mut expected = None;
        let start = Instant::now();
        let mut step = |ms, intent, here: &str, next: &str| {
            let job = Request {
                opened: 1,
                serial: ms,
                path: here.into(),
                mode: Mode::default(),
                intent,
                displayed: None,
                viewport: (1280, 720),
                neighbors: vec![next.into()],
            };
            read_ahead_delay(&mut expected, &job, start + Duration::from_millis(ms)).as_millis()
        };
        assert_eq!(step(0, Intent::Open, "A", "B"), 90);
        assert_eq!(step(50, Intent::Navigate, "B", "C"), 16);
        assert_eq!(step(105, Intent::Navigate, "C", "D"), 0);
        assert_eq!(step(160, Intent::Navigate, "B", "A"), 16);
        assert_eq!(step(400, Intent::Navigate, "A", "B"), 16);
        assert_eq!(step(425, Intent::Refine(None), "A", "B"), 90);
        assert_eq!(step(445, Intent::Navigate, "B", "C"), 16);
    }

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
                opened: 1,
                mode: Mode::default(),
                serial,
                path: format!("{serial}.jpg").into(),
                intent: Intent::Navigate,
                displayed: None,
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
            opened: 1,
            serial: 1,
            path: "first.arw".into(),
            mode: Mode::Develop,
            intent: Intent::Open,
            displayed: None,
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

    fn compact_fixture() -> (Cache, Request, Arc<Photo>) {
        let full = Arc::new(Photo {
            source: decode::Source::Raster,
            width: 4,
            height: 4,
            original: (4, 4),
            pixels: vec![255; 4 * 4 * 4],
        });
        let path = PathBuf::from("assets/noir.ico");
        let displayed = stamp(&path, false).unwrap();
        let job = Request {
            mode: Mode::Develop,
            opened: 1,
            serial: 2,
            path,
            viewport: (2, 2),
            intent: Intent::Compact,
            displayed: Some(displayed),
            neighbors: Vec::new(),
        };
        let cache = Cache {
            opened: job.opened,
            active: Some(Cached {
                path: job.path.clone(),
                stamp: displayed,
                viewport: job.viewport,
                photo: full.clone(),
            }),
            ..Cache::default()
        };
        (cache, job, full)
    }

    #[test]
    fn a_sensor_preview_survives_small_resizes_but_never_a_detail_request() {
        let (cache, _, _) = compact_fixture();
        let mut item = cache.active.unwrap();
        item.photo = Arc::new(Photo {
            source: decode::Source::Sensor,
            width: 500,
            height: 250,
            original: (1000, 500),
            pixels: vec![],
        });
        assert!(item.fits((400, 200)));
        assert!(item.fits((600, 199)));
        assert!(!item.fits((401, 201)));
        assert!(!item.fits((0, 100)));
        assert!(!item.fits((0, 0)));
        Arc::get_mut(&mut item.photo).unwrap().source = decode::Source::Camera;
        assert!(!item.fits((400, 200)));
        assert!(item.fits(item.viewport));
    }

    #[test]
    fn upgrades_need_a_verified_source_even_on_a_cache_hit() {
        let (mut cache, mut job, full) = compact_fixture();
        let token = CancelToken::new();
        let version = cache.active.as_ref().unwrap().stamp;
        let area = Area::visible((200, 200), [0., 0., 200., 200.], [16, 16]).unwrap();
        for intent in [
            Intent::Refine(None),
            Intent::Refine(Some(area)),
            Intent::Peek(area),
        ] {
            job.intent = intent;
            job.displayed = None;
            assert!(matches!(
                cache.select(&job, &token, None, || false),
                Err(Failure::Image(_))
            ));
            let mut changed = version;
            changed.bytes += 1;
            job.displayed = Some(changed);
            assert!(job.changed_on_disk());
            assert!(matches!(
                cache.select(&job, &token, None, || false),
                Err(Failure::Changed)
            ));
            job.displayed = Some(version);
            assert!(!job.changed_on_disk());
            let (hit, displayed) = cache.select(&job, &token, None, || false).unwrap();
            assert!(Arc::ptr_eq(&hit, &full));
            assert_eq!(displayed, job.displayed);
        }
    }

    #[test]
    fn compact_releases_the_rejected_raster_and_recovers_the_displayed_one() {
        let (mut cache, mut job, full) = compact_fixture();
        assert!(cache.compact(&job, || true).is_none());
        assert!(cache.offered.is_none());
        let displayed = job.displayed.take();
        assert!(cache.compact(&job, || false).is_none());
        job.displayed = displayed;
        job.opened += 1;
        assert!(cache.compact(&job, || false).is_none());
        job.opened -= 1;
        job.path = "docs/media/noir.png".into();
        assert!(cache.compact(&job, || false).is_none());
        job.path = "assets/noir.ico".into();
        let overview = cache.compact(&job, || false).unwrap();
        let rejected = Arc::downgrade(&overview);
        drop(overview); // The user zoomed in before delivery.
        assert!(rejected.upgrade().is_none());
        cache.resolve_offer();
        assert!(Arc::ptr_eq(&cache.active.as_ref().unwrap().photo, &full));

        let overview = cache.compact(&job, || false).unwrap();
        let released = Arc::downgrade(&full);
        drop(full); // This time the window accepted the overview.
        assert!(released.upgrade().is_none());
        job.intent = Intent::Navigate;
        job.serial += 1;
        let (hit, displayed) = cache
            .select(&job, &CancelToken::new(), None, || false)
            .unwrap();
        assert!(Arc::ptr_eq(&hit, &overview));
        assert_eq!(displayed, stamp(&job.path, false));
        assert!(!cache.active.as_ref().unwrap().fits((0, 0)));
    }

    #[test]
    fn navigation_during_compact_keeps_the_correct_neighbor_and_path() {
        let (mut cache, mut job, full) = compact_fixture();
        let overview = cache.compact(&job, || false).unwrap();
        let previous = job.path;
        job.path = "docs/media/noir.png".into();
        job.neighbors.push(previous.clone());
        job.serial += 1;
        job.intent = Intent::Navigate;
        let next = Arc::new(Photo {
            source: decode::Source::Raster,
            width: 1,
            height: 1,
            original: (1, 1),
            pixels: vec![23, 0, 0, 255],
        });
        cache.adjacent.push(Cached {
            path: job.path.clone(),
            stamp: stamp(&job.path, false).unwrap(),
            viewport: job.viewport,
            photo: next.clone(),
        });
        let (hit, displayed) = cache
            .select(&job, &CancelToken::new(), None, || false)
            .unwrap();
        assert!(Arc::ptr_eq(&hit, &next));
        assert_eq!(displayed, stamp(&job.path, false));
        assert_eq!(cache.active.as_ref().unwrap().path, job.path);
        assert!(cache.offered.is_none());
        if cache_budget() >= MIB {
            assert_eq!(cache.adjacent[0].path, previous);
            assert!(Arc::ptr_eq(&cache.adjacent[0].photo, &full));
        }
        assert_eq!(Arc::strong_count(&overview), 1);
    }

    #[test]
    fn mode_change_or_a_superseded_reload_invalidates_an_equal_size_camera_jpeg() {
        let path = std::env::temp_dir().join(format!("noir-mode-{}.dng", std::process::id()));
        fs::write(&path, bmp(128)).unwrap();
        let mut cache = Cache {
            opened: 1,
            mode: Mode::Camera,
            offered: None,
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
            opened: 1,
            serial: 2,
            path: path.clone(),
            mode: Mode::Camera,
            intent: Intent::Refine(None),
            displayed: stamp(&path, false),
            viewport: (1280, 720),
            neighbors: Vec::new(),
        };
        let token = CancelToken::new();
        assert_eq!(
            cache.select(&job, &token, None, || false).unwrap().0.source,
            decode::Source::Camera
        );
        let original = cache.active.clone();
        // If a queued arrow superseded F5, the explicit Open may never have
        // reached the decoder. A matching fingerprint must still be ignored.
        job.opened += 1;
        job.serial += 2;
        job.intent = Intent::Navigate;
        assert!(cache.select(&job, &token, None, || false).is_err());
        assert!(cache.active.is_none());
        cache.active = original;
        job.mode = Mode::Develop;
        job.intent = Intent::OpenFull;
        // No sensor data. Neither the cache nor a generic WIC decoder may
        // turn the renamed BMP into a successful sensor rendition.
        let result = cache.select(&job, &token, None, || false);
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
        assert!(loader.open_paths(vec!["a.jpg".into(), "b.jpg".into()]));
        let open = jobs.try_recv().unwrap();
        let ScanRequest {
            id: epoch, path, ..
        } = directories.try_recv().unwrap();
        assert_eq!(open.target_viewport(), (1280, 720));
        let displayed = Some(Stamp::example(170));
        let (_, _, photo) = compact_fixture();
        results.lock().unwrap().frame = Some((open.serial, Ok((photo, displayed))));
        assert!(loader.poll().unwrap().is_ok());
        let area = Area::visible((200, 200), [0., 0., 200., 200.], [16, 16]).unwrap();
        // Only the initial missing-file error has to wait for the list.
        loader.refine(Some(area), true);
        let first_peek = jobs.try_recv().unwrap();
        results.lock().unwrap().frame = Some((first_peek.serial, Err(Failure::Changed)));
        assert!(loader.poll().unwrap().is_err());
        assert!(loader.file_changed() && loader.scanning);
        assert_eq!(loader.displayed_stamp(), displayed);

        loader.refine(Some(area), false);
        let detail = jobs.try_recv().unwrap();
        assert_eq!(detail.path, path);
        assert_eq!(detail.displayed, displayed);
        assert!(detail.serial > open.serial);
        assert_eq!(detail.target_viewport(), (0, 0));
        assert!(!detail.accepts_prefetch(&path, (1280, 720), Mode::Develop));

        *results.lock().unwrap() = Results {
            detail: Some((
                detail.serial,
                area.extract(&vec![37; 200 * 200 * 4], 1).unwrap(),
            )),
            folder: Some((
                epoch,
                Ok(Folder {
                    dir: path.parent().unwrap().into(),
                    names: vec!["a.jpg".into(), "b.jpg".into()],
                    index: 0,
                }),
            )),
            frame: Some((open.serial, Err(Failure::Image("stale preview".into())))),
        };
        assert!(loader.poll().is_none());
        assert_eq!(loader.detail.take().unwrap().photo.pixels[0], 37);
        let replan = jobs.try_recv().unwrap();
        assert_eq!(replan.serial, detail.serial);
        assert_eq!(replan.displayed, displayed);
        assert_eq!(replan.target_viewport(), (0, 0));
        assert_eq!(replan.viewport, (1280, 720));
        assert_eq!(loader.position(), Some((1, 2)));
        assert!(directories.try_recv().is_err());

        // A successful sensor peek has no accompanying full frame.
        loader.refine(Some(area), true);
        let peek = jobs.try_recv().unwrap();
        let mut crop = area.extract(&vec![42; 200 * 200 * 4], 1).unwrap();
        crop.photo.source = decode::Source::Sensor;
        results.lock().unwrap().detail = Some((peek.serial, crop));
        assert!(loader.poll().is_none() && loader.peeking());
        assert_eq!(loader.detail.take().unwrap().photo.pixels[0], 42);
        assert_eq!(loader.displayed_stamp(), displayed);

        loader.step(1);
        let next = jobs.try_recv().unwrap();
        assert!(loader.displayed_stamp().is_none() && next.displayed.is_none());
        assert!(next.accepts_prefetch(&replan.neighbors[0], replan.viewport, Mode::Develop));
        assert_eq!(next.target_viewport(), (1280, 720));
        results.lock().unwrap().frame =
            Some((detail.serial, Err(Failure::Image("stale detail".into()))));
        assert!(loader.poll().is_none());
        assert_eq!(loader.position(), Some((2, 2)));
        loader.set_viewport(0, 0);
        loader.step(-1);
        assert_eq!(jobs.try_recv().unwrap().target_viewport(), (0, 0));
    }

    #[test]
    fn explicit_selection_spans_directories_in_order_and_deduplicates_aliases() {
        let icon = PathBuf::from("assets/noir.ico");
        let png = PathBuf::from("docs/media/noir.png");
        let missing = PathBuf::from("assets/missing.bmp");
        let mut loader = Loader::new(HWND::default());
        assert!(!loader.open_paths(Vec::new()));
        assert!(!loader.open_paths(vec!["notes.docx".into(), "Cargo.toml".into()]));
        assert!(loader.open_paths(vec![
            "notes.docx".into(),
            missing,
            png.clone(),
            std::path::absolute(&png).unwrap(),
            icon.clone(),
            "docs/media/NOIR.PNG".into(),
            "assets/./noir.ico".into(),
        ]));
        assert!(loader.is_selection());
        wait_for(&mut loader, (1, 2));
        assert_eq!(
            loader.path(),
            Some(std::path::absolute(&png).unwrap().as_path())
        );
        loader.step(-1);
        wait_for(&mut loader, (2, 2));
        assert_eq!(
            loader.path(),
            Some(std::path::absolute(&icon).unwrap().as_path())
        );
        loader.reopen(loader.path().unwrap().to_owned());
        loader.step(1);
        wait_for(&mut loader, (1, 2));
        assert!(loader.is_selection());
        assert!(loader.open_paths(vec![png, "notes.docx".into()]));
        wait_for(&mut loader, (1, 1));
        assert!(loader.is_selection());
        assert!(loader.open_paths(vec![icon]));
        assert!(!loader.is_selection());
    }

    #[test]
    fn empty_selection_completes_with_the_direct_error_and_can_be_retried() {
        let paths = ["assets/no-such.bmp", "assets/no-such.png"].map(PathBuf::from);
        assert!(selection(&paths[0], &paths, || true).is_none());
        let mut loader = Loader::new(HWND::default());
        assert!(loader.open_paths(paths.into()));
        for attempt in 0..2 {
            if attempt != 0 {
                loader.reopen(loader.path().unwrap().to_owned());
            }
            assert!(!wait_error(&mut loader).is_empty());
            assert_eq!(loader.position(), Some((1, 1)));
        }
    }

    fn wait_error(loader: &mut Loader) -> String {
        let start = Instant::now();
        loop {
            if let Some(frame) = loader.poll() {
                return frame.err().expect("expected an error, received a picture");
            }
            assert!(start.elapsed() < Duration::from_secs(5), "missing error");
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn folder_open_handles_dotted_names_early_keys_errors_and_supersession() {
        let dir = std::env::temp_dir().join(format!("noir-folder-{}.jpg", std::process::id()));
        let nested = dir.join("nested.png");
        fs::create_dir(&dir).unwrap();
        fs::create_dir(&nested).unwrap();
        let note = dir.join("README");
        fs::write(&note, bmp(90)).unwrap();
        let mut loader = Loader::new(HWND::default());
        loader.open(dir.clone());
        assert_eq!(
            wait_error(&mut loader),
            tr(
                "No supported pictures in this folder",
                "此文件夹中没有支持的图片"
            )
        );
        let files = ["pic10.bmp", "pic2.bmp"].map(|file| dir.join(file));
        fs::write(&files[0], bmp(10)).unwrap();
        fs::write(&files[1], bmp(2)).unwrap();
        loader.reopen(loader.path().unwrap().to_owned());
        assert_eq!(wait_for(&mut loader, (1, 2)).pixels[0], 2);
        loader.step(1);
        assert_eq!(wait_for(&mut loader, (2, 2)).pixels[0], 10);
        loader.open(note.clone());
        assert_eq!(
            wait_error(&mut loader),
            tr("Unsupported file type", "暂不支持这种文件类型")
        );
        assert_eq!(loader.position(), None);
        assert!(scan(&dir, None, || true).is_none());
        loader.open(nested.clone());
        loader.open(dir.clone());
        loader.step(i32::MAX);
        assert_eq!(wait_for(&mut loader, (2, 2)).pixels[0], 10);
        // A folder in a multi-drop can never expand into its contents.
        assert!(loader.open_paths(vec![dir.clone(), files[1].clone()]));
        assert_eq!(wait_for(&mut loader, (1, 1)).pixels[0], 2);
        drop(loader);
        for path in files {
            fs::remove_file(path).unwrap();
        }
        fs::remove_file(note).unwrap();
        fs::remove_dir(nested).unwrap();
        fs::remove_dir(dir).unwrap();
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

        let missing = dir.join("测试3.bmp");
        let folder = scan(&missing, None, || false).unwrap().unwrap();
        assert_eq!(folder.at(0), missing);
        assert_eq!(folder.at(1), files[2]);
        assert!(loader.open_paths(vec![files[2].clone(), missing.clone(), files[0].clone()]));
        assert_eq!(wait_for(&mut loader, (1, 2)).pixels[0], 2);
        loader.step(1);
        assert_eq!(wait_for(&mut loader, (2, 2)).pixels[0], 0);
        fs::write(&missing, bmp(8)).unwrap();
        loader.reopen(loader.path().unwrap().to_owned());
        assert_eq!(wait_for(&mut loader, (3, 3)).pixels[0], 0);
        loader.step(-1);
        assert_eq!(wait_for(&mut loader, (2, 3)).pixels[0], 8);
        let original = loader.displayed_stamp();
        assert_eq!(original, stamp(&missing, false));
        let mut replacement = bmp(77).to_vec();
        replacement.push(0);
        fs::write(&missing, replacement).unwrap();
        let area = Area::visible((200, 200), [0., 0., 200., 200.], [16, 16]).unwrap();
        for peek in [true, false] {
            loader.refine(Some(area), peek);
            assert!(wait_error(&mut loader).contains("F5"));
            assert!(loader.file_changed() && loader.detail.is_none());
            assert_eq!(loader.displayed_stamp(), original);
        }
        loader.reopen(missing.clone());
        assert!(!loader.file_changed() && loader.displayed_stamp().is_none());
        assert_eq!(wait_for(&mut loader, (2, 3)).pixels[0], 77);
        assert_eq!(loader.displayed_stamp(), stamp(&missing, false));
        assert_ne!(loader.displayed_stamp(), original);
        drop(loader);
        fs::remove_file(missing).unwrap();
        for path in files {
            fs::remove_file(path).unwrap();
        }
        fs::remove_dir(dir).unwrap();
    }
}
