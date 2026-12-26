#![windows_subsystem = "windows"]

mod app;
mod decode;
mod detail;
mod explorer;
mod frame;
mod gif;
mod histogram;
mod inspector;
mod lang;
mod loader;
mod photo;
mod playback;
#[cfg(feature = "window-tests")]
mod probe;
mod raf;
mod raw;
mod render;
mod ui;
mod view;
mod window;

use windows::{Win32::UI::WindowsAndMessaging::*, core::HSTRING};

fn main() {
    let started = std::time::Instant::now();
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--licenses")) {
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        let _ = writeln!(
            out,
            "{}\n{}",
            include_str!("../LICENSE"),
            include_str!("../THIRD-PARTY-NOTICES.txt")
        );
        return;
    }
    if let Err(error) = window::run(started) {
        unsafe {
            MessageBoxW(
                None,
                &HSTRING::from(error.to_string()),
                windows::core::w!("Noir"),
                MB_ICONERROR,
            );
        }
    }
}
