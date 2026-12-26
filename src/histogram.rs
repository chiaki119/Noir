//! H measures the displayed, color-managed raster. No file access or sampling.
use crate::decode::Photo;
use std::{
    sync::{Arc, Mutex, Weak, mpsc},
    thread,
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::{PostMessageW, WM_APP},
};

pub const READY: u32 = WM_APP + 4;

pub struct Histogram {
    pub counts: [u64; 256],
    pub heights: [f32; 256],
    pub samples: u64,
    /// Fractions of nontransparent pixels at exact RGB black and white.
    /// A near-black color can round to bin zero without being black.
    pub black: f64,
    pub white: f64,
}

impl Histogram {
    fn measure(pixels: &[u8], mut cancelled: impl FnMut() -> bool) -> Option<Self> {
        let mut h = Self {
            counts: [0; 256],
            heights: [0.; 256],
            samples: 0,
            black: 0.,
            white: 0.,
        };
        let (mut black, mut white) = (0_u64, 0_u64);
        for chunk in pixels.chunks(128 * 1024) {
            if cancelled() {
                return None;
            }
            for &[b, g, r, a] in chunk.as_chunks::<4>().0 {
                if a == 0 {
                    continue;
                }
                black += u64::from((r | g | b) == 0);
                white += u64::from([b, g, r] == [a; 3]);
                // Rec. 709 luma on sRGB code values. Undo premultiplication
                // once on the weighted sum so only the final bin is rounded.
                let y = 2126 * u32::from(r) + 7152 * u32::from(g) + 722 * u32::from(b);
                let bin = if a == 255 {
                    (y + 5000) / 10000
                } else {
                    let a = u32::from(a);
                    ((255 * y + 5000 * a) / (10000 * a)).min(255)
                };
                h.counts[bin as usize] += 1;
            }
        }
        h.samples = h.counts.iter().sum();
        if h.samples > 0 {
            h.black = black as f64 / h.samples as f64;
            h.white = white as f64 / h.samples as f64;
            h.heights = heights(&h.counts);
        }
        Some(h)
    }
}

// Compress tall spikes smoothly above the 98th percentile of occupied
// bins. Normalize the actual peak to 1, leaving gaps and raw counts intact.
fn heights(counts: &[u64; 256]) -> [f32; 256] {
    let mut ranked = *counts;
    ranked.sort_unstable();
    let first = ranked.partition_point(|&n| n == 0);
    if first == ranked.len() {
        return [0.; 256];
    }
    let knee = ranked[first + (255 - first) * 98 / 100] as f64;
    let peak = ranked[255] as f64;
    counts.map(|n| {
        let n = n as f64;
        (n * (peak + knee) / (peak * (n + knee))).sqrt() as f32
    })
}

#[derive(Default)]
pub struct Meter {
    worker: Option<Worker>,
    pub data: Option<Histogram>,
}

struct Worker {
    slot: Arc<Mutex<Slot>>,
    wake: mpsc::SyncSender<()>,
}

#[derive(Default)]
struct Slot {
    serial: u64,
    target: Weak<Photo>,
    ready: Option<Histogram>,
}

impl Slot {
    fn replace(&mut self, target: Weak<Photo>) -> bool {
        if self.target.ptr_eq(&target) {
            return false;
        }
        self.serial = self.serial.wrapping_add(1);
        self.target = target;
        self.ready = None;
        true
    }

    fn publish(&mut self, serial: u64, result: Histogram) -> bool {
        if self.serial != serial {
            return false;
        }
        self.ready = Some(result);
        true
    }
}

impl Meter {
    pub fn request(&mut self, hwnd: HWND, photo: &Arc<Photo>) {
        if self.worker.is_none() {
            self.worker = Worker::new(hwnd.0 as usize);
        }
        let Some(worker) = &self.worker else { return };
        if !worker.slot.lock().unwrap().replace(Arc::downgrade(photo)) {
            return;
        }
        self.data = None;
        // A queued wake always picks up the latest target.
        if let Err(mpsc::TrySendError::Disconnected(_)) = worker.wake.try_send(()) {
            self.worker = None;
        }
    }

    pub fn clear(&mut self) {
        self.data = None;
        if let Some(worker) = &self.worker {
            worker.slot.lock().unwrap().replace(Weak::new());
        }
    }

    pub fn poll(&mut self) -> bool {
        let Some(worker) = &self.worker else {
            return false;
        };
        let Some(data) = worker.slot.lock().unwrap().ready.take() else {
            return false;
        };
        self.data = Some(data);
        true
    }
}

impl Worker {
    fn new(window: usize) -> Option<Self> {
        let slot = Arc::new(Mutex::new(Slot::default()));
        let state = Arc::downgrade(&slot);
        let (wake, jobs) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("histogram".into())
            .spawn(move || {
                let mut previous = 0;
                while jobs.recv().is_ok() {
                    let job = state.upgrade().and_then(|s| {
                        let slot = s.lock().unwrap();
                        if previous == slot.serial {
                            return None;
                        }
                        Some((slot.serial, slot.target.upgrade()?))
                    });
                    let Some((serial, photo)) = job else { continue };
                    previous = serial;
                    let result = Histogram::measure(&photo.pixels, || {
                        Arc::strong_count(&photo) == 1
                            || state
                                .upgrade()
                                .is_none_or(|s| s.lock().unwrap().serial != serial)
                    });
                    drop(photo);
                    if let Some(result) = result
                        && let Some(s) = state.upgrade()
                        && s.lock().unwrap().publish(serial, result)
                        && window != 0
                    {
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
    use std::time::{Duration, Instant};

    fn measure(pixels: &[[u8; 4]]) -> Histogram {
        Histogram::measure(pixels.as_flattened(), || false).unwrap()
    }

    #[test]
    fn luma_uses_srgb_bgra_and_exact_clipping_is_separate() {
        let h = measure(&[
            [0, 0, 255, 255],
            [0, 255, 0, 255],
            [255, 0, 0, 255],
            [128, 128, 128, 255],
            [0, 0, 0, 255],
            [1, 0, 0, 255],
            [255; 4],
            [254, 255, 255, 255],
        ]);
        assert_eq!(h.samples, 8);
        for i in [54, 182, 18, 128] {
            assert_eq!(h.counts[i], 1);
        }
        assert_eq!((h.counts[0], h.counts[255]), (2, 2));
        assert_eq!((h.black, h.white), (0.125, 0.125));
    }

    #[test]
    fn partial_alpha_is_unpremultiplied_and_transparent_pixels_are_skipped() {
        let h = measure(&[
            [0; 4],
            [0, 0, 0, 1],
            [1; 4],
            [0, 91, 0, 91],
            [64, 64, 64, 128],
        ]);
        assert_eq!(h.samples, 4);
        assert_eq!((h.black, h.white), (0.25, 0.25));
        assert_eq!((h.counts[128], h.counts[182]), (1, 1));
        let empty = measure(&[[0; 4]]);
        assert_eq!(empty.samples, 0);
        assert_eq!((empty.black, empty.white), (0., 0.));
        assert_eq!(empty.heights, [0.; 256]);
    }

    #[test]
    fn a_clipping_spike_does_not_flatten_the_tonal_range() {
        let mut bins = [0; 256];
        bins[0] = 90_000_000;
        bins[20] = 1;
        bins[40] = 100;
        bins[50] = 1000;
        let h = heights(&bins);
        assert_eq!((h[0], h[1]), (1., 0.));
        assert!(0. < h[20] && h[20] < h[40] && h[40] < h[50]);
        assert!(h[50] > 0.6 && h[50] < 1.);
        assert_eq!(h, heights(&bins.map(|n| n * 4)));
        assert_eq!(measure(&[[255; 4]]).heights[255], 1.);
    }

    #[test]
    fn cancellation_cannot_publish_a_partial_or_obsolete_result() {
        let mut checks = 0;
        let out = Histogram::measure(&vec![255; 256 * 1024], || {
            checks += 1;
            checks == 2
        });
        assert!(out.is_none());
        let mut slot = Slot::default();
        let source = photo(20);
        slot.replace(Arc::downgrade(&source));
        let old = slot.serial;
        slot.replace(Weak::new());
        assert!(!slot.publish(old, measure(&[[255; 4]])));
        assert!(slot.ready.is_none());
    }

    fn photo(gray: u8) -> Arc<Photo> {
        Arc::new(Photo {
            source: crate::decode::Source::Raster,
            width: 1,
            height: 1,
            original: (1, 1),
            pixels: vec![gray, gray, gray, 255],
        })
    }

    #[test]
    fn worker_follows_latest_pixels_and_releases_both_photos() {
        let mut meter = Meter::default();
        let first = photo(80);
        let last = photo(170);
        let refs = [Arc::downgrade(&first), Arc::downgrade(&last)];
        meter.request(HWND::default(), &first);
        meter.request(HWND::default(), &last);
        let start = Instant::now();
        while !meter.poll() {
            assert!(start.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(1));
        }
        meter.request(HWND::default(), &last);
        assert_eq!(meter.data.as_ref().unwrap().counts[170], 1);
        drop((first, last));
        assert!(refs.iter().all(|r| r.upgrade().is_none()));
        meter.clear();
        assert!(meter.data.is_none() && !meter.poll());
    }
}
