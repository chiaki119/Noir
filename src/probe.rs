//! Test build only. Read the viewer's own render target on demand, even on a
//! completely separate desktop. No desktop capture, files or polling.
use crate::app::App;
use windows::{
    Win32::{
        Foundation::{CloseHandle, LRESULT},
        Graphics::{Direct2D::*, Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM},
        System::Memory::*,
        UI::WindowsAndMessaging::WM_APP,
    },
    core::{HSTRING, Interface, Result},
};

pub const CAPTURE: u32 = WM_APP + 0x71;
pub const STATE: u32 = WM_APP + 0x72;
// Reproduce a Z press at an exact client position without moving the cursor.
pub const PEEK: u32 = WM_APP + 0x73;
// Bypass OS leave tracking on a desktop that doesn't own the real cursor.
pub const HOVER: u32 = WM_APP + 0x74;

pub fn capture(app: &mut App) -> LRESULT {
    let Ok(name) = std::env::var("NOIR_TEST_FRAME") else {
        return LRESULT(0);
    };
    let mut reply = 0;
    let drawn = app.paint(|rt| reply = copy(rt, &HSTRING::from(&name)).unwrap_or_default());
    LRESULT(if drawn.is_ok() { reply } else { 0 })
}

fn copy(rt: &ID2D1HwndRenderTarget, name: &HSTRING) -> Result<isize> {
    // SAFETY: The driver opens one page-backed mapping before sending the
    // synchronous request. MapViewOfFile checks the byte count. Copy only
    // initialized BGRA pixels, skipping driver padding at each row end.
    unsafe {
        let context: ID2D1DeviceContext = rt.cast()?;
        let size = rt.GetPixelSize();
        let format = rt.GetPixelFormat();
        if format.format != DXGI_FORMAT_B8G8R8A8_UNORM || size.width.max(size.height) > 32768 {
            return Ok(0);
        }
        let staging = context.CreateBitmap(
            size,
            None,
            0,
            &D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: format,
                bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            },
        )?;
        staging.CopyFromRenderTarget(None, rt, None)?;
        let row = size.width as usize * 4;
        let lines = size.height as usize;
        let handle = OpenFileMappingW(FILE_MAP_WRITE.0, false, name)?;
        let dst = MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, row * lines);
        let _ = CloseHandle(handle);
        if dst.Value.is_null() {
            return Ok(0);
        }
        let result = staging.Map(D2D1_MAP_OPTIONS_READ).and_then(|mapped| {
            for y in 0..lines {
                mapped
                    .bits
                    .add(y * mapped.pitch as usize)
                    .copy_to_nonoverlapping(dst.Value.cast::<u8>().add(y * row), row);
            }
            staging.Unmap()
        });
        UnmapViewOfFile(dst)?;
        result.map(|_| ((size.height << 16) | size.width) as isize)
    }
}
