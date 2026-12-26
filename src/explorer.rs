//! Take one snapshot of the Explorer window that launched us. Its ordering
//! can only permute the independently enumerated files in the actual folder.
use std::{
    collections::HashMap,
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        System::Com::*,
        UI::{Shell::*, WindowsAndMessaging::*},
    },
    core::Interface,
};

pub fn foreground() -> Option<isize> {
    // Read this before showing our own window. Don't search unrelated
    // folders when a file is opened from a terminal or a file picker.
    unsafe {
        let hwnd = GetForegroundWindow();
        let mut class = [0; 32];
        let len = GetClassNameW(hwnd, &mut class) as usize;
        let class = &class[..len];
        (class.iter().copied().eq("CabinetWClass".encode_utf16())
            || class.iter().copied().eq("ExploreWClass".encode_utf16()))
        .then_some(hwnd.0 as isize)
    }
}

pub struct Order {
    view: mpsc::Receiver<Vec<OsString>>,
    deadline: Instant,
}

static ACTIVE: Mutex<()> = Mutex::new(());

impl Order {
    pub fn start(window: isize, dir: PathBuf) -> Option<Self> {
        let (tx, view) = mpsc::channel();
        let deadline = Instant::now() + Duration::from_millis(160);
        // A stalled out-of-process COM call must not block painting, opening
        // the file, or the next directory scan.
        thread::Builder::new()
            .name("explorer".into())
            .spawn(move || unsafe {
                // An expired deadline cannot interrupt a hung Shell call.
                // In that case later scans immediately use the local order.
                let Ok(_slot) = ACTIVE.try_lock() else {
                    return;
                };
                if CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_err()
                {
                    return;
                }
                if let Some(names) = snapshot(window, &dir, deadline)
                    && Instant::now() <= deadline
                {
                    let _ = tx.send(names);
                }
                CoUninitialize();
            })
            .ok()?;
        Some(Self { view, deadline })
    }

    pub fn apply(self, files: &mut [(Vec<u16>, OsString)], obsolete: impl Fn() -> bool) -> bool {
        // A new open should not inherit the rest of a stalled 160 ms wait.
        while !obsolete() {
            let wait = self.deadline.saturating_duration_since(Instant::now());
            match self.view.recv_timeout(wait.min(Duration::from_millis(16))) {
                Ok(names) => return !obsolete() && reorder(files, names),
                Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < self.deadline => {}
                Err(_) => return false,
            }
        }
        false
    }
}

fn reorder(files: &mut [(Vec<u16>, OsString)], names: Vec<OsString>) -> bool {
    let count = names.len();
    let order: HashMap<_, _> = names.into_iter().enumerate().map(|(i, n)| (n, i)).collect();
    if order.len() != count || files.iter().any(|(_, name)| !order.contains_key(name)) {
        return false;
    }
    files.sort_by_cached_key(|(_, name)| order[name]);
    true
}

fn snapshot(window: isize, dir: &Path, deadline: Instant) -> Option<Vec<OsString>> {
    // SAFETY: apartment-local interfaces, no callbacks or borrowed handles
    // cross threads. Win11 tabs share a frame, so also check view visibility.
    unsafe {
        let shell: IShellWindows =
            CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER).ok()?;
        for i in 0..shell.Count().ok()? {
            if Instant::now() >= deadline {
                return None;
            }
            let Ok(item) = shell.Item(&i.into()) else {
                continue;
            };
            let Ok(browser) = item.cast::<IWebBrowserApp>() else {
                continue;
            };
            if browser.HWND().ok().is_none_or(|handle| handle.0 != window) {
                continue;
            }
            let service: IServiceProvider = browser.cast().ok()?;
            let browser: IShellBrowser = service.QueryService(&SID_STopLevelBrowser).ok()?;
            let view = browser.QueryActiveShellView().ok()?;
            if !IsWindowVisible(view.GetWindow().ok()?).as_bool() {
                continue;
            }
            let flags = SVGIO_ALLVIEW | SVGIO_FLAG_VIEWORDER;
            let items: IShellItemArray = view
                .cast::<IFolderView>()
                .and_then(|v| v.Items(flags))
                .or_else(|_| view.GetItemObject(flags))
                .ok()?;
            let count = items.GetCount().ok()?;
            if count > 32768 {
                return None;
            }
            let mut names = Vec::new();
            for j in 0..count {
                if Instant::now() >= deadline {
                    return None;
                }
                let name = items
                    .GetItemAt(j)
                    .ok()?
                    .GetDisplayName(SIGDN_FILESYSPATH)
                    .ok()?;
                let path = PathBuf::from(OsString::from_wide(name.as_wide()));
                CoTaskMemFree(Some(name.0.cast()));
                if path.parent()? != dir {
                    return None;
                }
                if crate::decode::supported(&path) {
                    names.push(path.file_name()?.to_owned());
                }
            }
            return Some(names);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalled_snapshot_cannot_hold_up_a_second_request() {
        let _slot = ACTIVE.lock().unwrap();
        let order = Order::start(0, PathBuf::new()).unwrap();
        // A busy worker must disconnect without invoking the shell.
        assert_eq!(
            order.view.recv_timeout(Duration::from_secs(2)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn superseded_view_cannot_reorder_a_new_selection() {
        let (sender, view) = mpsc::channel();
        sender.send(vec!["b.jpg".into(), "a.jpg".into()]).unwrap();
        let mut files = ["a.jpg", "b.jpg"].map(|name| (Vec::new(), OsString::from(name)));
        let order = Order {
            view,
            deadline: Instant::now(),
        };
        assert!(!order.apply(&mut files, || true));
        assert_eq!(files[0].1, "a.jpg");
    }

    #[test]
    fn view_order_never_loses_or_adds_a_file() {
        let mut files = ["a.jpg", "日落2.jpg", "z.png"].map(|n| (Vec::new(), OsString::from(n)));
        let original = files.clone();
        for view in [
            vec!["a.jpg", "z.png"],
            vec!["a.jpg", "z.png", "z.png", "日落2.jpg"],
        ] {
            assert!(!reorder(
                &mut files,
                view.into_iter().map(OsString::from).collect()
            ));
            assert_eq!(files, original);
        }
        assert!(reorder(
            &mut files,
            ["z.png", "missing.png", "日落2.jpg", "a.jpg"]
                .map(OsString::from)
                .into()
        ));
        assert_eq!(
            files.map(|(_, n)| n),
            ["z.png", "日落2.jpg", "a.jpg"].map(OsString::from)
        );
    }
}
