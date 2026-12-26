//! One GIF in memory. The UI owns the clock and requests one frame ahead.
//! A paused or minimized window never polls or advances the decoder.
use crate::{
    gif::{Decoder, Frame},
    lang::tr,
    loader::{Stamp, stamp},
};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
    UI::WindowsAndMessaging::{PostMessageW, WM_APP},
};

pub const READY: u32 = WM_APP + 5;
type Response = Result<Option<Frame>, String>;

fn unavailable() -> String {
    tr("Cannot play this GIF", "无法播放这张 GIF").into()
}

#[derive(Default)]
struct Clock {
    deadline: Option<Instant>,
    held: Option<Duration>,
}

impl Clock {
    fn hold(&mut self, hold: bool, now: Instant) {
        match (hold, self.held) {
            (true, None) => {
                self.held = Some(
                    self.deadline
                        .take()
                        .unwrap_or(now)
                        .saturating_duration_since(now),
                );
            }
            (false, Some(left)) => {
                self.deadline = Some(now + left);
                self.held = None;
            }
            _ => {}
        }
    }

    fn presented(&mut self, now: Instant, delay: Duration) {
        // Anchor to the previous deadline to avoid accumulating scheduling
        // error, but never race through late frames after a long stall.
        let next = self.deadline.unwrap_or(now) + delay;
        self.deadline = Some(next.max(now + delay / 2));
    }
}

pub struct Player {
    _live: Arc<()>,
    frames: Receiver<Response>,
    request: SyncSender<()>,
    clock: Clock,
    paused: bool,
    hidden: bool,
}

impl Player {
    pub fn start(hwnd: HWND, path: PathBuf, expected: Option<Stamp>) -> Result<Self, String> {
        let (ready, frames) = mpsc::sync_channel(1);
        let (request, jobs) = mpsc::sync_channel(1);
        let live = Arc::new(());
        let token = Arc::downgrade(&live);
        let window = hwnd.0 as usize;
        thread::Builder::new()
            .name("gif".into())
            .spawn(move || {
                let mut cancelled = || token.strong_count() == 0;
                let publish = |response| {
                    if ready.try_send(response).is_err() {
                        return false;
                    }
                    // Notification has no payload. A late wake cannot move a
                    // newer player past its own deadline or change selections.
                    unsafe {
                        PostMessageW(Some(HWND(window as _)), READY, WPARAM(0), LPARAM(0)).is_ok()
                    }
                };
                if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
                    publish(Err(unavailable()));
                    return;
                }
                let play = || -> Result<(), String> {
                    let changed = || expected.is_none() || stamp(&path, false) != expected;
                    let reload = || {
                        tr(
                            "File changed. Press F5 to reload",
                            "文件已更改，按 F5 重新加载",
                        )
                        .to_owned()
                    };
                    if changed() {
                        return Err(reload());
                    }
                    let mut decoder = Decoder::open(&path, &mut cancelled)?;
                    if changed() {
                        return Err(reload());
                    }
                    loop {
                        let frame = decoder.next(&mut cancelled)?;
                        let done = frame.is_none();
                        if !publish(Ok(frame)) || done || jobs.recv().is_err() {
                            break;
                        }
                    }
                    Ok(())
                };
                if let Err(error) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(play))
                    .unwrap_or_else(|_| Err(unavailable()))
                    && !cancelled()
                {
                    publish(Err(error));
                }
                unsafe { CoUninitialize() };
            })
            .map_err(|_| unavailable())?;
        Ok(Self {
            _live: live,
            frames,
            request,
            clock: Clock::default(),
            paused: false,
            hidden: false,
        })
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    pub fn pause(&mut self, pause: bool) {
        self.paused = pause;
        self.clock.hold(self.paused || self.hidden, Instant::now());
    }

    pub fn hide(&mut self, hide: bool) {
        self.hidden = hide;
        self.clock.hold(self.paused || self.hidden, Instant::now());
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.clock.deadline
    }

    pub fn poll(&mut self, now: Instant) -> Option<Response> {
        if self.clock.held.is_some() || self.deadline().is_some_and(|t| now < t) {
            return None;
        }
        let frame = match self.frames.try_recv() {
            Ok(value) => value,
            Err(TryRecvError::Empty) => {
                // Wait for READY instead of waking at the display frequency.
                self.clock.deadline = None;
                return None;
            }
            Err(TryRecvError::Disconnected) => Err(unavailable()),
        };
        if let Ok(Some(frame)) = &frame {
            self.clock.presented(now, frame.delay);
            let _ = self.request.try_send(());
        }
        Some(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_freezes_the_remaining_delay_and_late_frames_do_not_burst() {
        let mut clock = Clock::default();
        let t = Instant::now();
        let ms = Duration::from_millis;
        clock.presented(t, ms(120));
        clock.hold(true, t + ms(25));
        clock.hold(true, t + ms(50));
        assert!(clock.deadline.is_none());
        clock.hold(false, t + ms(700));
        assert_eq!(clock.deadline, Some(t + ms(795)));
        clock.presented(t + ms(799), ms(100));
        assert_eq!(clock.deadline, Some(t + ms(895)));
        clock.presented(t + ms(1100), ms(100));
        assert_eq!(clock.deadline, Some(t + ms(1150)));
    }
}
