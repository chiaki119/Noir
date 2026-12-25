//! The Win32 boundary. Keep modal Windows calls outside the state borrow:
//! ShowWindow, the file picker and even capture changes can reenter wnd_proc.
use crate::{
    app::App,
    decode::FORMATS,
    frame::FrameWait,
    lang::tr,
    raw::Mode,
    ui::{
        Action::{self, *},
        Edge,
    },
};
use std::{
    cell::RefCell, ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf, time::Instant,
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::{Com::*, LibraryLoader::GetModuleHandleW},
        UI::{
            Controls::{Dialogs::*, WM_MOUSELEAVE},
            HiDpi::*,
            Input::KeyboardAndMouse::*,
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
    core::{Error, HSTRING, PCWSTR, PWSTR, Result, w},
};

thread_local! {
    static APP:RefCell<Option<App>>=const {RefCell::new(None)};
}

fn access<T: Default>(f: impl FnOnce(&mut App) -> T) -> T {
    APP.with(|slot| {
        slot.try_borrow_mut()
            .ok()
            .and_then(|mut app| app.as_mut().map(f))
            .unwrap_or_default()
    })
}

const READY: u32 = WM_APP + 1;
const CLASS: PCWSTR = w!("Noir.PhotoWindow");
const ZERO: LRESULT = LRESULT(0);

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: constructed after successful CoInitializeEx on this thread.
        unsafe { CoUninitialize() }
    }
}

pub fn run(started: Instant) -> Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()?;
        let _apartment = Apartment;
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            // Win32 MAKEINTRESOURCEW(1), the icon group in assets/noir.rc.
            hIcon: LoadIconW(Some(instance), PCWSTR(std::ptr::without_provenance(1)))
                .unwrap_or_default(),
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(Error::from_thread());
        }
        let mut work = RECT::default();
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&raw mut work).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )?;
        let dpi = GetDpiForSystem() as i32;
        let (sw, sh) = (work.right - work.left, work.bottom - work.top);
        let w = (1100 * dpi / 96).min(sw * 86 / 100);
        let h = (738 * dpi / 96).min(sh * 86 / 100);
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            CLASS,
            w!("Noir"),
            WS_OVERLAPPEDWINDOW,
            work.left + (sw - w) / 2,
            work.top + (sh - h) / 2,
            w,
            h,
            None,
            None,
            Some(instance),
            None,
        )?;
        let mut app = App::new(hwnd, started);
        app.resize();
        if let Some(path) = std::env::args_os().nth(1) {
            app.open(path.into());
        }
        APP.with(|slot| slot.replace(Some(app)));
        DragAcceptFiles(hwnd, true);
        let dark = 1u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark).cast(),
            4,
        );
        let border = 0x00262626u32;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, (&raw const border).cast(), 4);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
        );
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);
        let mut wait = None;
        let mut msg = MSG::default();
        let result = loop {
            if let Some(due) = access(|a| a.next_frame) {
                if Instant::now() >= due && access(App::frame_due) {
                    // WM_PAINT normally has lower priority than input. Keep a
                    // busy mouse from starving frames, and never hold APP
                    // across the synchronous call into the window procedure.
                    let _ = UpdateWindow(hwnd);
                }
                if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    // Peek can itself dispatch sent messages. Recheck the
                    // deadline in case the animation was just interrupted.
                    if let Some(next) = access(|a| a.next_frame)
                        && let Err(e) = wait.get_or_insert_with(FrameWait::new).until(next)
                    {
                        break Err(e);
                    }
                    continue;
                }
                if msg.message == WM_QUIT {
                    break Ok(());
                }
            } else {
                match GetMessageW(&mut msg, None, 0, 0).0 {
                    -1 => break Err(Error::from_thread()),
                    0 => break Ok(()),
                    _ => {}
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        };
        APP.with(|slot| slot.take());
        result
    }
}

fn point(lp: LPARAM) -> [f64; 2] {
    [lp.0 as i16 as f64, (lp.0 >> 16) as i16 as f64]
}
fn client(hwnd: HWND, lp: LPARAM) -> [f64; 2] {
    let [x, y] = point(lp);
    let mut pt = POINT {
        x: x as i32,
        y: y as i32,
    };
    unsafe {
        let _ = ScreenToClient(hwnd, &mut pt);
    }
    [pt.x as f64, pt.y as f64]
}

fn fullscreen(hwnd: HWND) {
    unsafe {
        let saved = access(|a| a.restore.take());
        if let Some(placement) = saved {
            SetWindowLongW(hwnd, GWL_STYLE, (WS_OVERLAPPEDWINDOW | WS_VISIBLE).0 as i32);
            let _ = SetWindowPlacement(hwnd, &placement);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED,
            );
        } else {
            let mut placement = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            let mut monitor = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetWindowPlacement(hwnd, &mut placement).is_err()
                || !GetMonitorInfoW(
                    MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
                    &mut monitor,
                )
                .as_bool()
            {
                return;
            }
            access(|a| a.restore = Some(placement));
            SetWindowLongW(
                hwnd,
                GWL_STYLE,
                (WS_POPUP | WS_VISIBLE | WS_SYSMENU | WS_MINIMIZEBOX).0 as i32,
            );
            let r = monitor.rcMonitor;
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOP),
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_FRAMECHANGED,
            );
        }
        access(|a| {
            a.edge = Edge::None;
            a.hover = None;
            a.wake();
            a.resize();
        });
        SetCursor(LoadCursorW(None, IDC_ARROW).ok());
    }
}

fn file_dialog(hwnd: HWND) -> Option<PathBuf> {
    let mut buf = vec![0u16; 32768];
    let title = HSTRING::from(tr("Open photo", "打开图片"));
    let patterns = FORMATS
        .iter()
        .map(|e| format!("*.{e}"))
        .collect::<Vec<_>>()
        .join(";");
    let filter: Vec<u16> = format!(
        "{}\0{patterns}\0{}\0*.*\0\0",
        tr("Pictures", "图片"),
        tr("All files", "所有文件")
    )
    .encode_utf16()
    .collect();
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrTitle: PCWSTR(title.as_ptr()),
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        Flags: OFN_FILEMUSTEXIST
            | OFN_PATHMUSTEXIST
            | OFN_NOCHANGEDIR
            | OFN_EXPLORER
            | OFN_HIDEREADONLY,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut dialog) }.as_bool() {
        return None;
    }
    Some(OsString::from_wide(&buf[..buf.iter().position(|&n| n == 0)?]).into())
}

fn execute(hwnd: HWND, action: Action) {
    unsafe {
        match action {
            Open => {
                if let Some(path) = file_dialog(hwnd) {
                    access(|a| a.open(path));
                }
            }
            Min => {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
            Max => {
                let _ = ShowWindow(
                    hwnd,
                    if IsZoomed(hwnd).as_bool() {
                        SW_RESTORE
                    } else {
                        SW_MAXIMIZE
                    },
                );
            }
            Close => {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            Full => fullscreen(hwnd),
            other => access(|a| a.action(other)),
        }
    }
}

fn popup(hwnd: HWND, lp: LPARAM) {
    let [mut x, mut y] = point(lp);
    if x == -1. && y == -1. {
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(hwnd, &mut r);
        }
        x = (r.right + r.left) as f64 / 2.;
        y = (r.bottom + r.top) as f64 / 2.;
    }
    let mode = access(|a| a.raw_mode());
    let items = [
        (Open, tr("Open photo…\tCtrl+O", "打开图片…\tCtrl+O")),
        (Reload, tr("Reload\tF5", "重新加载\tF5")),
        (Prev, tr("Previous\t←", "上一张\t←")),
        (Next, tr("Next\t→", "下一张\t→")),
        (Fit, tr("Fit to window\t0", "适应窗口\t0")),
        (Actual, tr("Actual pixels\t1", "实际像素\t1")),
        (Plus, tr("Zoom in\t+", "放大\t+")),
        (Minus, tr("Zoom out\t−", "缩小\t−")),
        (Develop, tr("Develop RAW\tD", "RAW 显影\tD")),
        (Camera, tr("Camera JPEG\tC", "相机 JPEG\tC")),
        (Info, tr("Photo info\tI", "图片信息\tI")),
        (
            Matte,
            tr(
                "White background for transparency\tT",
                "透明区域使用白底\tT",
            ),
        ),
        (Full, tr("Full screen\tF11", "切换全屏\tF11")),
        (Close, tr("Close\tAlt+F4", "关闭\tAlt+F4")),
    ];
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let empty = access(|a| a.layout().empty);
        for (i, (action, label)) in items.iter().enumerate() {
            if mode.is_none() && matches!(action, Develop | Camera) {
                continue;
            }
            if matches!(action, Prev | Fit | Develop | Info | Close) {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            }
            let flags = if empty && matches!(action, Fit | Actual | Plus | Minus | Info | Matte) {
                MF_GRAYED
            } else if (*action == Matte && access(|a| a.light))
                || (*action == Camera && mode == Some(Mode::Camera))
                || (*action == Develop && mode == Some(Mode::Develop))
            {
                MF_CHECKED
            } else {
                MF_STRING
            };
            let _ = AppendMenuW(menu, flags, i + 1, &HSTRING::from(*label));
        }
        let result = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            x as i32,
            y as i32,
            None,
            hwnd,
            None,
        )
        .0;
        let _ = DestroyMenu(menu);
        if result > 0
            && let Some((action, _)) = items.get(result as usize - 1)
        {
            execute(hwnd, *action);
        }
    }
}

fn key(hwnd: HWND, key: usize, repeat: bool) {
    let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
    let action = match key as u16 {
        0x25 | 0x21 | 0x08 => Prev,
        0x27 | 0x22 | 0x20 => Next,
        0x24 => First,
        0x23 => Last,
        0xbb | 0x6b => Plus,
        0xbd | 0x6d => Minus,
        _ if repeat => return,
        0x5a if !ctrl => {
            let mut at = POINT::default();
            let known =
                unsafe { GetCursorPos(&mut at).is_ok() && ScreenToClient(hwnd, &mut at).as_bool() };
            access(|a| {
                a.begin_peek(if known {
                    [at.x as f64, at.y as f64]
                } else {
                    a.view.center()
                })
            });
            return;
        }
        0x30 | 0x60 => Fit,
        0x31 | 0x61 => Actual,
        0x49 => Info,
        0x43 if !ctrl => Camera,
        0x44 if !ctrl => Develop,
        0x54 => Matte,
        0x74 => Reload,
        0x7a | 0x46 => Full,
        0x0d if access(|a| a.layout().empty) => Open,
        0x0d => Full,
        0x1b if access(|a| a.restore.is_some()) => Full,
        0x1b => Close,
        0x4f if ctrl => Open,
        _ => return,
    };
    if repeat && matches!(action, Prev | Next) {
        access(|a| a.repeating_step(action));
    } else {
        execute(hwnd, action);
    }
}

fn hit_test(hwnd: HWND, lp: LPARAM) -> LRESULT {
    let [x, y] = client(hwnd, lp);
    let Some(layout) = access(|a| Some(a.layout())) else {
        return LRESULT(HTCLIENT as isize);
    };
    let x = x as f32 / layout.dpi;
    let y = y as f32 / layout.dpi;
    let mut hit = HTCLIENT;
    if !layout.full {
        if !layout.max {
            hit = match (x < 6., x >= layout.w - 6., y < 6., y >= layout.h - 6.) {
                (true, _, true, _) => HTTOPLEFT,
                (_, true, true, _) => HTTOPRIGHT,
                (true, _, _, true) => HTBOTTOMLEFT,
                (_, true, _, true) => HTBOTTOMRIGHT,
                (true, _, _, _) => HTLEFT,
                (_, true, _, _) => HTRIGHT,
                (_, _, true, _) => HTTOP,
                (_, _, _, true) => HTBOTTOM,
                _ => HTCLIENT,
            };
        }
        if hit == HTCLIENT && y < 40. && x < layout.w - 138. && (x >= 48. || layout.empty) {
            hit = HTCAPTION;
        }
    }
    LRESULT(hit as isize)
}

fn cursor() {
    let id = access(|a| {
        if a.hidden {
            None
        } else if a.drag.is_some() {
            Some(IDC_SIZEALL)
        } else if a.hover.is_some() {
            Some(IDC_HAND)
        } else {
            Some(IDC_ARROW)
        }
    });
    unsafe {
        SetCursor(id.and_then(|p| LoadCursorW(None, p).ok()));
    }
}

/// Consumes ownership of the shell's HDROP. Only the first item is opened.
unsafe fn dropped_path(drop: HDROP) -> Option<PathBuf> {
    unsafe {
        let mut file = vec![0; DragQueryFileW(drop, 0, None) as usize + 1];
        let len = DragQueryFileW(drop, 0, Some(&mut file)) as usize;
        DragFinish(drop);
        (len > 0 && len < file.len()).then(|| OsString::from_wide(&file[..len]).into())
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // Windows provides message-specific pointer lifetimes for the duration of this call.
    unsafe {
        match msg {
            WM_NCCALCSIZE => {
                if wp.0 != 0 && IsZoomed(hwnd).as_bool() && !access(|a| a.restore.is_some()) {
                    let params = &mut *(lp.0 as *mut NCCALCSIZE_PARAMS);
                    let mut mi = MONITORINFO {
                        cbSize: size_of::<MONITORINFO>() as u32,
                        ..Default::default()
                    };
                    if GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi)
                        .as_bool()
                    {
                        params.rgrc[0] = mi.rcWork;
                    }
                }
            }
            WM_GETMINMAXINFO => {
                let m = &mut *(lp.0 as *mut MINMAXINFO);
                let dpi = GetDpiForWindow(hwnd).max(96) as i32;
                m.ptMinTrackSize = POINT {
                    x: 380 * dpi / 96,
                    y: 256 * dpi / 96,
                };
            }
            WM_NCHITTEST => return hit_test(hwnd, lp),
            WM_NCMOUSEMOVE if wp.0 == HTCAPTION as usize => {
                access(|a| a.motion(client(hwnd, lp)));
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_MOVE | WM_DISPLAYCHANGE => {
                access(|a| a.frame_period = None);
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            WM_DPICHANGED => {
                let r = *(lp.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                access(App::resize);
            }
            WM_SIZE => {
                if wp.0 != SIZE_MINIMIZED as usize {
                    access(App::resize);
                } else {
                    access(App::minimize);
                }
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let failure = access(|a| a.paint().err());
                if let Some(error) = &failure {
                    FillRect(dc, &ps.rcPaint, HBRUSH(GetStockObject(BLACK_BRUSH).0));
                    let mut bounds = RECT::default();
                    let _ = GetClientRect(hwnd, &mut bounds);
                    SetTextColor(dc, COLORREF(0x00cccccc));
                    SetBkMode(dc, TRANSPARENT);
                    let mut message: Vec<_> = format!(
                        "{}  ·  0x{:08X}  ·  {}",
                        tr("Drawing failed", "无法绘制图片"),
                        error.code().0,
                        tr("F5 to retry", "F5 重试")
                    )
                    .encode_utf16()
                    .collect();
                    DrawTextW(
                        dc,
                        &mut message,
                        &mut bounds,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );
                }
                let _ = EndPaint(hwnd, &ps);
                if failure.is_some() {
                    access(App::failed);
                }
            }
            READY => access(App::poll),
            crate::render::DEVICE_READY => access(App::device_ready),
            WM_TIMER => access(|a| a.timer(wp.0)),
            WM_DROPFILES => {
                if let Some(path) = dropped_path(HDROP(wp.0 as *mut _)) {
                    access(|a| a.open(path));
                }
            }
            WM_KEYDOWN => key(hwnd, wp.0, lp.0 & (1 << 30) != 0),
            WM_KEYUP | WM_SYSKEYUP if wp.0 == 0x5a => access(App::end_peek),
            WM_KILLFOCUS => {
                access(App::end_peek);
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            WM_SYSKEYDOWN if wp.0 == VK_RETURN.0 as usize => {
                if lp.0 & (1 << 30) == 0 {
                    execute(hwnd, Full);
                }
            }
            WM_CONTEXTMENU => popup(hwnd, lp),
            WM_SETCURSOR if lp.0 as u16 == HTCLIENT as u16 => {
                cursor();
                return LRESULT(1);
            }
            WM_MOUSEMOVE => {
                let mut tracking = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    ..Default::default()
                };
                let _ = TrackMouseEvent(&mut tracking);
                access(|a| a.motion(point(lp)));
                cursor();
            }
            WM_MOUSELEAVE => {
                // Moving into the draggable caption also sends WM_MOUSELEAVE,
                // sometimes *after* the first nonclient motion message.
                let mut pt = POINT::default();
                let inside = GetCursorPos(&mut pt).is_ok() && WindowFromPoint(pt) == hwnd;
                if !inside {
                    access(|a| {
                        a.hover = None;
                        a.edge = Edge::None;
                        a.redraw();
                    });
                }
            }
            WM_MOUSEWHEEL => {
                access(|a| a.zoom((wp.0 >> 16) as i16 as f64 / 120., client(hwnd, lp)))
            }
            WM_XBUTTONUP => return LRESULT(1),
            WM_XBUTTONDOWN | WM_XBUTTONDBLCLK => {
                execute(hwnd, if wp.0 >> 16 == 1 { Prev } else { Next });
                return LRESULT(1);
            }
            WM_MBUTTONDOWN => execute(hwnd, Fit),
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let p = point(lp);
                let open = access(|a| {
                    a.wake();
                    let layout = a.layout();
                    a.pressed = layout.hit(p[0] as f32 / a.dpi, p[1] as f32 / a.dpi);
                    if a.pressed.is_some() && layout.edge == Edge::Bottom {
                        a.redraw();
                    }
                    if a.pressed.is_none() {
                        if msg == WM_LBUTTONDBLCLK {
                            if layout.empty {
                                return true;
                            }
                            a.end_peek();
                            a.view.toggle(p);
                            a.feedback();
                        } else if !layout.empty {
                            a.view.stop();
                            a.drag = Some(p);
                        }
                    }
                    false
                });
                if open {
                    execute(hwnd, Open);
                } else if access(|a| a.drag.is_some() || a.pressed.is_some()) {
                    SetCapture(hwnd);
                    cursor();
                }
            }
            WM_LBUTTONUP => {
                let [x, y] = point(lp);
                let picked = access(|a| {
                    a.release_drag([x, y]);
                    a.pressed.take().filter(|&button| {
                        Some(button) == a.layout().hit(x as f32 / a.dpi, y as f32 / a.dpi)
                    })
                });
                if GetCapture() == hwnd {
                    let _ = ReleaseCapture();
                }
                cursor();
                if let Some(action) = picked {
                    execute(hwnd, action);
                }
            }
            WM_CAPTURECHANGED => access(|a| {
                a.drag = None;
                a.pressed = None;
                a.redraw();
            }),
            WM_DESTROY => PostQuitMessage(0),
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        ZERO
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Memory::*;

    #[test]
    fn unicode_drop_opens_first_file() {
        let first = r"相片\日落 01 📷.png";
        let files: Vec<u16> = format!("{first}\0second.jpg\0\0").encode_utf16().collect();
        let offset = size_of::<DROPFILES>();
        let drop = DROPFILES {
            pFiles: offset as u32,
            fWide: true.into(),
            ..Default::default()
        };
        // Allocate the same double-null terminated HGLOBAL that Explorer sends.
        unsafe {
            let mem = GlobalAlloc(GMEM_MOVEABLE, offset + files.len() * 2).unwrap();
            let ptr = GlobalLock(mem);
            assert!(!ptr.is_null());
            ptr.cast::<DROPFILES>().write(drop);
            ptr.byte_add(offset)
                .cast::<u16>()
                .copy_from_nonoverlapping(files.as_ptr(), files.len());
            let _ = GlobalUnlock(mem);
            assert_eq!(dropped_path(HDROP(mem.0)), Some(PathBuf::from(first)));
        }
    }

    #[test]
    fn signed_monitor_coordinates() {
        assert_eq!(point(LPARAM(0xfff6_ffe2)), [-30., -10.]);
    }
}
