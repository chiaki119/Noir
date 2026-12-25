//! A demand-driven display clock. Only the window thread owns the timer.
use std::time::{Duration, Instant};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, HWND, WAIT_FAILED},
        Graphics::Gdi::*,
        System::Threading::*,
        UI::WindowsAndMessaging::{MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, QS_ALLINPUT},
    },
    core::{Error, PCWSTR, Result},
};

pub fn period(hwnd: HWND) -> Duration {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let mut mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: MONITORINFOEXW begins with MONITORINFO. Both sizes are set
    // above and the device name stays alive throughout the settings query.
    let known = unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        GetMonitorInfoW(monitor, &mut info.monitorInfo).as_bool()
            && EnumDisplaySettingsW(
                PCWSTR(info.szDevice.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut mode,
            )
            .as_bool()
    };
    let hz = match mode.dmDisplayFrequency {
        hz @ 20..=1000 if known => hz,
        _ => 60,
    };
    Duration::from_secs_f64(1. / hz as f64)
}

// Advance from the planned start, never EndDraw. Absorb normal wakeup jitter,
// but skip missed frames instead of issuing a burst of catch-up paints.
pub fn following(due: Option<Instant>, start: Instant, period: Duration) -> Instant {
    match due {
        Some(t) if t < start + period / 2 && start < t + period / 2 => t + period,
        _ => start + period,
    }
}

pub struct FrameWait(Option<HANDLE>);

impl FrameWait {
    pub fn new() -> Self {
        let access = SYNCHRONIZATION_SYNCHRONIZE | TIMER_MODIFY_STATE;
        // Unnamed, auto-reset, no callback and no system-wide timer changes.
        let timer = unsafe {
            CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, access.0)
        };
        Self(timer.ok())
    }

    pub fn until(&self, deadline: Instant) -> Result<()> {
        let delay = deadline.saturating_duration_since(Instant::now());
        if delay.is_zero() {
            return Ok(());
        }
        // A negative due time is relative, in 100 ns units. A one-shot
        // expires harmlessly if input interrupts the wait or cancels a zoom.
        let due = -(delay.as_nanos().div_ceil(100) as i64);
        let timer = self
            .0
            .filter(|&h| unsafe { SetWaitableTimer(h, &due, 0, None, None, false).is_ok() });
        // Older systems can still wake for input with a millisecond timeout.
        let timeout = if timer.is_some() {
            INFINITE
        } else {
            delay.as_nanos().div_ceil(1_000_000) as u32
        };
        let result = unsafe {
            MsgWaitForMultipleObjectsEx(
                Some(timer.as_slice()),
                timeout,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            )
        };
        if result == WAIT_FAILED {
            return Err(Error::from_thread());
        }
        Ok(())
    }
}

impl Drop for FrameWait {
    fn drop(&mut self) {
        if let Some(handle) = self.0 {
            // The wait and the handle have the same owner and no APC.
            unsafe {
                let _ = CloseHandle(handle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadlines_do_not_drift_or_replay_missed_frames() {
        let start = Instant::now();
        for hz in [60, 120, 144, 240, 360] {
            let step = Duration::from_secs_f64(1. / hz as f64);
            let mut next = following(None, start, step);
            for _ in 1..hz {
                next = following(Some(next), next + Duration::from_micros(400), step);
            }
            assert_eq!(next, start + step * hz);
            let late = next + step * 6;
            assert_eq!(following(Some(next), late, step), late + step);
        }
    }
}
