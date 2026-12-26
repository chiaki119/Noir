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
        app.open(std::env::args_os().skip(1).map(PathBuf::from).collect());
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
            if let Some(due) = access(|a| a.deadline()) {
                if Instant::now() >= due && access(App::frame_due) {
                    // WM_PAINT normally has lower priority than input. Keep a
                    // busy mouse from starving frames, and never hold APP
                    // across the synchronous call into the window procedure.
                    let _ = UpdateWindow(hwnd);
                }
                if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    // Peek can itself dispatch sent messages. Recheck the
                    // deadline in case the animation was just interrupted.
                    if let Some(next) = access(|a| a.deadline())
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

fn screen_bounds(hwnd: HWND, suggested: Option<&RECT>) -> Option<RECT> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: the suggested rectangle, if present, is a private copy of
    // WM_DPICHANGED's screen coordinates and is only read during this call.
    unsafe {
        let monitor = match suggested {
            Some(r) => MonitorFromRect(r, MONITOR_DEFAULTTONEAREST),
            None => MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
        };
        GetMonitorInfoW(monitor, &mut info)
            .as_bool()
            .then_some(info.rcMonitor)
    }
}

fn reposition(hwnd: HWND, r: RECT) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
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
            let Some(r) = screen_bounds(hwnd, None) else {
                return;
            };
            if GetWindowPlacement(hwnd, &mut placement).is_err() {
                return;
            }
            access(|a| a.restore = Some(placement));
            SetWindowLongW(
                hwnd,
                GWL_STYLE,
                (WS_POPUP | WS_VISIBLE | WS_SYSMENU | WS_MINIMIZEBOX).0 as i32,
            );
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
            a.clear_chrome();
            a.wake();
            a.resize();
        });
        SetCursor(LoadCursorW(None, IDC_ARROW).ok());
    }
}

fn file_dialog(hwnd: HWND) -> Vec<PathBuf> {
    // A single path or one shared directory followed by many base names.
    // Reserve the larger buffer only while the native picker is open.
    let mut buf = vec![0u16; 1 << 20];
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
            | OFN_ALLOWMULTISELECT
            | OFN_HIDEREADONLY,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut dialog) }.as_bool() {
        return Vec::new();
    }
    selected_paths(&buf)
}

fn selected_paths(buf: &[u16]) -> Vec<PathBuf> {
    let mut names = buf
        .split(|&c| c == 0)
        .take_while(|s| !s.is_empty())
        .map(OsString::from_wide);
    let Some(first) = names.next() else {
        return Vec::new();
    };
    let root = PathBuf::from(first);
    let mut paths: Vec<_> = names.map(|name| root.join(name)).collect();
    if paths.is_empty() {
        paths.push(root);
    }
    paths
}

fn cancel_input(hwnd: HWND) {
    access(|a| {
        a.repeat_key = None;
        a.cancel_pointer();
        a.end_peek();
    });
    // ReleaseCapture may dispatch WM_CAPTURECHANGED synchronously.
    unsafe {
        if GetCapture() == hwnd {
            let _ = ReleaseCapture();
        }
    }
}

fn execute(hwnd: HWND, action: Action) {
    if matches!(
        action,
        Help | Open
            | Browse
            | Min
            | Max
            | Full
            | Reload
            | Camera
            | Develop
            | Clockwise
            | Counterclockwise
            | First
            | Last
            | Prev
            | Next
    ) {
        cancel_input(hwnd);
    }
    if action != Help && access(|a| a.help) {
        access(|a| a.action(Help));
    }
    unsafe {
        match action {
            Open => {
                let paths = file_dialog(hwnd);
                access(|a| a.open(paths));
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
    cancel_input(hwnd);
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
    let selection = access(|a| a.selection());
    let has_path = access(|a| a.has_path());
    let gif = access(|a| a.animation());
    let items = [
        (Open, tr("Open photo…\tCtrl+O", "打开图片…\tCtrl+O")),
        (
            Browse,
            tr("Browse all in folder", "浏览所在文件夹的全部图片"),
        ),
        (Reload, tr("Reload\tF5", "重新加载\tF5")),
        (Prev, tr("Previous\t←", "上一张\t←")),
        (Next, tr("Next\t→", "下一张\t→")),
        (Fit, tr("Fit to window\t0", "适应窗口\t0")),
        (Actual, tr("Actual pixels\t1", "实际像素\t1")),
        (
            KeepView,
            tr("Keep view across photos\tL", "翻图时保留视角\tL"),
        ),
        (Plus, tr("Zoom in\t+", "放大\t+")),
        (Minus, tr("Zoom out\t−", "缩小\t−")),
        (Clockwise, tr("Rotate right\tR", "向右旋转\tR")),
        (
            Counterclockwise,
            tr("Rotate left\tShift+R", "向左旋转\tShift+R"),
        ),
        (Develop, tr("Develop RAW\tD", "RAW 显影\tD")),
        (Camera, tr("Camera JPEG\tC", "相机 JPEG\tC")),
        (Info, tr("Photo info\tI", "图片信息\tI")),
        (Histogram, tr("Luminance histogram\tH", "亮度直方图\tH")),
        (
            Play,
            if access(|a| a.playing()) {
                tr("Pause GIF\tP", "暂停动图\tP")
            } else {
                tr("Play GIF\tP", "播放动图\tP")
            },
        ),
        (
            Matte,
            tr(
                "White background for transparency\tT",
                "透明区域使用白底\tT",
            ),
        ),
        (Full, tr("Full screen\tF11", "切换全屏\tF11")),
        (Help, tr("Keyboard shortcuts\tF1", "键盘快捷键\tF1")),
        (Close, tr("Close\tAlt+F4", "关闭\tAlt+F4")),
    ];
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let empty = access(|a| a.layout().empty);
        for (i, (action, label)) in items.iter().enumerate() {
            if (mode.is_none() && matches!(action, Develop | Camera))
                || (!has_path && matches!(action, Reload | Prev | Next))
                || (!selection && *action == Browse)
                || (!gif && *action == Play)
                || (empty && *action == KeepView)
                || (empty
                    && matches!(
                        action,
                        Fit | Actual
                            | Plus
                            | Minus
                            | Clockwise
                            | Counterclockwise
                            | Info
                            | Histogram
                            | Matte
                    ))
            {
                continue;
            }
            if matches!(action, Prev | Fit | Develop | Info | Close) {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            }
            let flags = if (*action == Matte && access(|a| a.light))
                || (*action == Info && access(|a| a.information()))
                || (*action == Histogram && access(|a| a.histogram))
                || (*action == KeepView && access(|a| a.locked))
                || (*action == Full && access(|a| a.restore.is_some()))
                || (*action == Help && access(|a| a.help))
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
    let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
    if access(|a| a.help) {
        if repeat || matches!(key, 0x10..=0x12) {
            return;
        }
        execute(hwnd, Help);
        if matches!(key, 0x1b | 0x70 | 0xbf | 0x0d | 0x20) {
            return;
        }
    }
    if (shift || ctrl) && (0x25..=0x28).contains(&key) {
        let axis = usize::from(matches!(key, 0x26 | 0x28));
        let direction = if key <= 0x26 { 1. } else { -1. };
        access(|a| a.key_pan(axis, direction, ctrl));
        return;
    }
    let action = match key as u16 {
        0x4f if ctrl && !repeat => Open,
        _ if ctrl && !matches!(key, 0xbb | 0x6b | 0xbd | 0x6d | 0x30 | 0x60 | 0x31 | 0x61) => {
            return;
        }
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
        0x48 => Histogram,
        0x50 => Play,
        0x4c => KeepView,
        0x43 => Camera,
        0x44 => Develop,
        0x52 if shift => Counterclockwise,
        0x52 => Clockwise,
        0x70 | 0xbf => Help,
        0x54 => Matte,
        0x74 => Reload,
        0x7a | 0x46 => Full,
        0x0d if access(|a| a.layout().empty) => Open,
        0x0d => Full,
        0x1b if access(|a| a.restore.is_some()) => Full,
        0x1b => Close,
        _ => return,
    };
    if matches!(action, Prev | Next) {
        if repeat {
            // Space can dismiss help. Repeating that press must not start
            // browsing. A press begun before a focus change is also stale.
            access(|a| {
                if a.repeat_key == Some(key) {
                    a.repeating_step(action);
                }
            });
        } else {
            execute(hwnd, action);
            access(|a| a.repeat_key = Some(key));
        }
    } else {
        execute(hwnd, action);
    }
}

fn hit_test(hwnd: HWND, lp: LPARAM) -> LRESULT {
    let [x, y] = client(hwnd, lp);
    let Some((layout, help)) = access(|a| Some((a.layout(), a.help))) else {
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
        if !help && hit == HTCLIENT && y < 40. && x < layout.w - 138. && (x >= 48. || layout.empty)
        {
            hit = HTCAPTION;
        }
    }
    LRESULT(hit as isize)
}

fn cursor() {
    let id = access(|a| {
        if a.hidden {
            None
        } else if a.panning() {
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

/// Consume a shell drop, including selections from different directories.
/// Walk Explorer's UTF-16 block once. Repeated index queries walk the list
/// from the beginning for every path, which stalls on large selections.
unsafe fn dropped_paths(drop: HDROP) -> Vec<PathBuf> {
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    let mut paths = Vec::new();
    // SAFETY: WM_DROPFILES transfers an HDROP. Validate the variable offset
    // and length against that allocation, and copy paths before unlocking.
    unsafe {
        let memory = HGLOBAL(drop.0);
        let size = GlobalSize(memory);
        if size >= size_of::<DROPFILES>() {
            let base = GlobalLock(memory);
            if !base.is_null() {
                let header = base.cast::<DROPFILES>().read_unaligned();
                let start = header.pFiles as usize;
                if (size_of::<DROPFILES>()..size).contains(&start)
                    && header.fWide.as_bool()
                    && start % 2 == 0
                {
                    let data = std::slice::from_raw_parts(
                        base.byte_add(start).cast::<u16>(),
                        (size - start) / 2,
                    );
                    for name in data.split_inclusive(|&ch| ch == 0) {
                        if name.len() < 2 || name.last() != Some(&0) {
                            break;
                        }
                        paths.push(OsString::from_wide(&name[..name.len() - 1]).into());
                    }
                }
                let _ = GlobalUnlock(memory);
                // Ask the shell to handle legacy ANSI encoding.
                if !header.fWide.as_bool() && start < size {
                    let count = DragQueryFileW(drop, u32::MAX, None);
                    let mut file = Vec::new();
                    for index in 0..count {
                        file.resize(DragQueryFileW(drop, index, None) as usize + 1, 0);
                        let n = DragQueryFileW(drop, index, Some(&mut file)) as usize;
                        if n > 0 && n < file.len() {
                            paths.push(OsString::from_wide(&file[..n]).into());
                        }
                    }
                }
            }
        }
        DragFinish(drop);
    }
    paths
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
                if msg == WM_DISPLAYCHANGE
                    && access(|a| a.restore.is_some())
                    && !IsIconic(hwnd).as_bool()
                    && let Some(r) = screen_bounds(hwnd, None)
                {
                    reposition(hwnd, r);
                }
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            WM_DPICHANGED => {
                let r = *(lp.0 as *const RECT);
                let target = if access(|a| a.restore.is_some()) {
                    screen_bounds(hwnd, Some(&r)).unwrap_or(r)
                } else {
                    r
                };
                reposition(hwnd, target);
                access(App::resize);
            }
            WM_SIZE => {
                if wp.0 != SIZE_MINIMIZED as usize {
                    access(App::resize);
                } else {
                    access(App::minimize);
                }
            }
            #[cfg(feature = "window-tests")]
            crate::probe::CAPTURE => return access(crate::probe::capture),
            #[cfg(feature = "window-tests")]
            crate::probe::STATE => return access(|a| a.probe_state()),
            #[cfg(feature = "window-tests")]
            crate::probe::PEEK => access(|a| a.begin_peek(point(lp))),
            #[cfg(feature = "window-tests")]
            crate::probe::HOVER => access(|a| a.motion(point(lp))),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let failure = access(|a| a.paint(|_| {}).err());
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
            crate::inspector::READY => access(App::info_ready),
            crate::histogram::READY => access(App::histogram_ready),
            crate::playback::READY => {
                access(App::play_ready);
            }
            crate::render::DEVICE_READY => access(App::device_ready),
            WM_TIMER => access(|a| a.timer(wp.0)),
            WM_DROPFILES => {
                let paths = dropped_paths(HDROP(wp.0 as *mut _));
                cancel_input(hwnd);
                access(|a| a.open(paths));
            }
            WM_KEYDOWN => key(hwnd, wp.0, lp.0 & (1 << 30) != 0),
            WM_KEYUP | WM_SYSKEYUP => {
                access(|a| {
                    if wp.0 == 0x5a {
                        a.end_peek();
                    }
                    if a.repeat_key == Some(wp.0) {
                        a.repeat_key = None;
                    }
                });
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            WM_KILLFOCUS | WM_CANCELMODE => {
                cancel_input(hwnd);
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
                let (track, changed) = access(|a| {
                    let old = (a.hidden, a.hover, a.panning());
                    a.motion(point(lp));
                    (!a.tracking, old != (a.hidden, a.hover, a.panning()))
                });
                // TME_LEAVE stays armed until Windows reports the exit.
                if track {
                    let mut tracking = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        ..Default::default()
                    };
                    if TrackMouseEvent(&mut tracking).is_ok() {
                        access(|a| a.tracking = true);
                    }
                }
                if changed {
                    cursor();
                }
            }
            WM_MOUSELEAVE => {
                // Moving into the draggable caption also sends WM_MOUSELEAVE,
                // sometimes *after* the first nonclient motion message.
                let mut pt = POINT::default();
                let inside = GetCursorPos(&mut pt).is_ok() && WindowFromPoint(pt) == hwnd;
                access(|a| {
                    a.tracking = false;
                    if !inside {
                        a.leave_chrome();
                    }
                });
            }
            WM_MOUSEWHEEL if access(|a| a.help) => {}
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
                if access(|a| a.help) {
                    execute(hwnd, Help);
                    return ZERO;
                }
                let p = point(lp);
                let open = access(|a| {
                    a.wake();
                    a.dismiss_hint();
                    let layout = a.layout();
                    a.pressed = layout.hit(p[0] as f32 / a.dpi, p[1] as f32 / a.dpi);
                    if a.pressed.is_some() && (layout.edge == Edge::Bottom || layout.empty) {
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
                            a.begin_drag(p);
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
                    if a.pressed.is_some() {
                        a.redraw();
                    }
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
            WM_CAPTURECHANGED => access(App::cancel_pointer),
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
    fn unicode_drop_preserves_the_whole_selection() {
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
            assert_eq!(
                dropped_paths(HDROP(mem.0)),
                [PathBuf::from(first), PathBuf::from("second.jpg")]
            );
        }
    }

    #[test]
    fn picker_accepts_a_full_path_or_multiple_names_with_a_shared_parent() {
        let paths = |s: &str| selected_paths(&s.encode_utf16().collect::<Vec<_>>());
        assert!(paths("\0\0").is_empty());
        assert_eq!(
            paths("D:\\photos\\1.jpg\0\0"),
            [PathBuf::from(r"D:\photos\1.jpg")]
        );
        assert_eq!(
            paths("Q:\\示例图库\0日落 2.raf\0日落 1.jpg\0\0ignored"),
            [
                PathBuf::from(r"Q:\示例图库\日落 2.raf"),
                PathBuf::from(r"Q:\示例图库\日落 1.jpg")
            ]
        );
    }

    #[test]
    fn signed_monitor_coordinates() {
        assert_eq!(point(LPARAM(0xfff6_ffe2)), [-30., -10.]);
    }
}
