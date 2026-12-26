//! The I key starts one optional reader. A slow metadata read can neither
//! hold up decoding nor attach the previous exposure to the next photo.
use crate::{
    loader::{Stamp, stamp},
    photo::{self, Info},
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::{PostMessageW, WM_APP},
};

pub const READY: u32 = WM_APP + 3;

#[derive(Default)]
pub struct Inspector {
    reader: Option<Reader>,
    requested: Option<(PathBuf, Stamp)>,
    pub data: Option<Info>,
}

struct Reader {
    slot: Arc<Mutex<Slot>>,
    wake: mpsc::SyncSender<()>,
}

#[derive(Default)]
struct Slot {
    serial: u64,
    job: Option<(PathBuf, Stamp)>,
    ready: Option<Info>,
}

impl Slot {
    fn replace(&mut self, job: Option<(PathBuf, Stamp)>) {
        self.serial = self.serial.wrapping_add(1);
        self.job = job;
        self.ready = None;
    }

    fn take(&mut self) -> Option<(u64, PathBuf, Stamp)> {
        self.job
            .take()
            .map(|(path, stamp)| (self.serial, path, stamp))
    }

    fn publish(&mut self, serial: u64, info: Info) -> bool {
        if serial != self.serial {
            return false;
        }
        self.ready = Some(info);
        true
    }
}

impl Inspector {
    pub fn clear(&mut self) {
        self.data = None;
        self.requested = None;
        if let Some(r) = &self.reader {
            r.slot.lock().unwrap().replace(None);
        }
    }

    pub fn request(&mut self, hwnd: HWND, path: &Path, displayed: Option<Stamp>) {
        if self
            .requested
            .as_ref()
            .is_some_and(|(p, s)| p == path && Some(*s) == displayed)
        {
            return;
        }
        // A path alone cannot tie a later Exif read to the visible pixels.
        let Some(displayed) = displayed else {
            self.clear();
            return;
        };
        self.data = None;
        self.requested = None;
        if self.reader.is_none() {
            self.reader = Reader::new(hwnd.0 as usize);
        }
        if let Some(r) = &self.reader {
            let request = (path.to_owned(), displayed);
            r.slot.lock().unwrap().replace(Some(request.clone()));
            // A wake already in the channel will read the newest path.
            match r.wake.try_send(()) {
                Ok(()) | Err(mpsc::TrySendError::Full(())) => self.requested = Some(request),
                Err(mpsc::TrySendError::Disconnected(())) => self.reader = None,
            }
        }
    }

    pub fn poll(&mut self) -> bool {
        if let Some(r) = &self.reader
            && let Some(data) = r.slot.lock().unwrap().ready.take()
        {
            self.data = Some(data);
            return true;
        }
        false
    }
}

fn verified(
    displayed: Stamp,
    mut current: impl FnMut() -> Option<Stamp>,
    read: impl FnOnce() -> Option<Info>,
) -> Option<Info> {
    if current()? != displayed {
        return None;
    }
    let info = read()?;
    (current()? == displayed).then_some(info)
}

impl Reader {
    fn new(window: usize) -> Option<Self> {
        let (wake, jobs) = mpsc::sync_channel(1);
        let slot = Arc::new(Mutex::new(Slot::default()));
        let worker = Arc::downgrade(&slot);
        thread::Builder::new()
            .name("photo-info".into())
            .spawn(move || {
                while jobs.recv().is_ok() {
                    let job = worker.upgrade().and_then(|s| s.lock().unwrap().take());
                    let Some((serial, path, displayed)) = job else {
                        continue;
                    };
                    if let Some(info) =
                        verified(displayed, || stamp(&path, false), || photo::read(&path))
                        && let Some(s) = worker.upgrade()
                        && s.lock().unwrap().publish(serial, info)
                    {
                        // No pointers or file data cross the window boundary.
                        unsafe {
                            let _ =
                                PostMessageW(Some(HWND(window as _)), READY, WPARAM(0), LPARAM(0));
                        }
                    }
                }
            })
            .ok()?;
        Some(Self { slot, wake })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_request_wins_even_when_reloading_the_same_path() {
        let mut slot = Slot::default();
        let first_stamp = Stamp::example(100);
        let latest_stamp = Stamp::example(200);
        slot.replace(Some(("one.jpg".into(), first_stamp)));
        let (first, _, _) = slot.take().unwrap();
        slot.replace(Some(("two.jpg".into(), first_stamp)));
        slot.replace(Some(("one.jpg".into(), latest_stamp)));
        let (latest, path, stamp) = slot.take().unwrap();
        assert_eq!(path, Path::new("one.jpg"));
        assert_eq!(stamp, latest_stamp);
        assert!(!slot.publish(first, Info::default()));
        assert!(slot.publish(latest, Info::default()));
        slot.replace(None);
        assert!(slot.ready.is_none() && slot.take().is_none());
        assert!(!slot.publish(latest, Info::default()));
    }

    #[test]
    fn metadata_requires_the_same_file_before_and_after_reading() {
        let original = Stamp::example(123);
        let resized = Stamp::example(124);
        for mismatch in [None, Some(resized)] {
            assert!(verified(original, || mismatch, || panic!("stale path was read")).is_none());
            let mut versions = [Some(original), mismatch].into_iter();
            assert!(
                verified(
                    original,
                    || versions.next().unwrap(),
                    || Some(Info::default())
                )
                .is_none()
            );
        }
        assert!(verified(original, || Some(original), || Some(Info::default())).is_some());
    }

    #[test]
    fn missing_display_stamp_clears_information_without_starting_a_reader() {
        let mut inspector = Inspector {
            data: Some(Info::default()),
            ..Inspector::default()
        };
        inspector.request(HWND::default(), Path::new("unknown.jpg"), None);
        assert!(inspector.data.is_none() && inspector.reader.is_none());
    }
}
