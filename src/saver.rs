//! The screen saver: Windows allows no motion on its lock screen, but it can run a screen saver first
//! and lock when that ends. This copy of the app is started by Windows with /s for that. It shows
//! what was chosen for the lock screen, or a built-in wallpaper if that is a plain picture.
use super::*;

const CHOSEN: PCWSTR = w!("SCRNSAVE.EXE");
/// Settings of Windows that are changed, and the names under which Wisp keeps the earlier values.
const SETTINGS: [(PCWSTR, PCWSTR, &str); 3] = [
    (w!("ScreenSaveActive"), w!("SaverActive"), "1"),
    (w!("ScreenSaverIsSecure"), w!("SaverSecure"), "1"), // sign in afterwards
    (CHOSEN, w!("SaverBefore"), ""),
];

/// Windows only takes files with this ending.
unsafe fn copy_path() -> Option<Vec<u16>> {
    Some(join(&data_dir()?, "Wisp.scr"))
}

/// The path without spaces, which Windows does not expect there.
unsafe fn short(path: &[u16]) -> Vec<u16> {
    let mut out = alloc::vec![0u16; 1024];
    let n = GetShortPathNameW(PCWSTR(path.as_ptr()), Some(&mut out)) as usize;
    if n == 0 || n >= out.len() {
        return path.to_vec();
    }
    out.truncate(n + 1);
    out
}

pub unsafe fn is_on() -> bool {
    copy_path().is_some_and(|p| exists(&p) && reg_string(DESKTOP, CHOSEN) == short(&p))
}

unsafe fn copy() -> Option<Vec<u16>> {
    let to = copy_path()?;
    let mut exe = alloc::vec![0u16; 32768];
    GetModuleFileNameW(None, &mut exe);
    CopyFileW(PCWSTR(exe.as_ptr()), PCWSTR(to.as_ptr()), false).ok()?;
    Some(short(&to))
}

/// Keeps the copy up to date with the app.
pub unsafe fn update() {
    if is_on() {
        copy();
    }
}

unsafe fn announce(on: bool) {
    let _ = SystemParametersInfoW(SPI_SETSCREENSAVEACTIVE, on as u32, None, SPIF_SENDCHANGE);
}

pub unsafe fn toggle() {
    if is_on() {
        for (name, saved, _) in SETTINGS {
            let old = reg_string(KEY, saved);
            if old.is_empty() {
                let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, DESKTOP, name);
            } else {
                reg_set_string(DESKTOP, name, &old);
            }
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, KEY, saved);
        }
        announce(reg_string(DESKTOP, w!("ScreenSaveActive")) == wide("1") && !reg_string(DESKTOP, CHOSEN).is_empty());
        return;
    }
    let Some(file) = copy() else { return alert(w!("The screen saver could not be set up.")) };
    for (name, saved, value) in SETTINGS {
        reg_set_string(KEY, saved, &reg_string(DESKTOP, name));
        reg_set_string(DESKTOP, name, &if value.is_empty() { file.clone() } else { wide(value) });
    }
    let wait = reg_string(DESKTOP, w!("ScreenSaveTimeOut"));
    if wait.is_empty() || wait == wide("0") {
        reg_set_string(DESKTOP, w!("ScreenSaveTimeOut"), &wide("300")); // seconds
    }
    announce(true);
}

/// Has Windows start it now. It locks once somebody touches the mouse or a key.
pub unsafe fn start() {
    DefWindowProcW(st().main, WM_SYSCOMMAND, WPARAM(SC_SCREENSAVE as usize), LPARAM(0));
}

/// Handles the arguments Windows gives to screen savers. False if there are none.
pub unsafe fn serve(arg: &[u16]) -> bool {
    match String::from_utf16_lossy(arg).to_ascii_lowercase().get(..2) {
        Some("/s") => run(),
        Some("/c") => alert(w!("Open Wisp to choose what the screen saver shows.")),
        Some("/p") => {} // the tiny preview in the settings of Windows
        _ => return false,
    }
    true
}

unsafe fn run() {
    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    st().saver = true;
    let file = lock_file();
    if is_video(&file) && exists(&file) && start_media() {
        st().path = file;
    }
    st().motion.dark = is_dark() as u8 as f32;
    let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
    let mut class: WNDCLASSW = zeroed();
    class.hInstance = instance;
    class.lpfnWndProc = Some(saver_proc);
    class.lpszClassName = w!("WispSaver");
    class.hbrBackground = HBRUSH(GetStockObject(BLACK_BRUSH).0);
    RegisterClassW(&class);
    let mut monitors: Vec<(HMONITOR, RECT)> = Vec::new();
    let _ = EnumDisplayMonitors(None, None, Some(add_monitor), LPARAM(addr_of_mut!(monitors) as isize));
    let source = BSTR::from_wide(&st().path[..st().path.len().saturating_sub(1)]);
    for (i, (monitor, r)) in monitors.iter().enumerate() {
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let Ok(hwnd) = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW, w!("WispSaver"), NAME, WS_POPUP | WS_VISIBLE,
            r.left, r.top, w, h, None, None, Some(instance), None) else { continue };
        if st().main.is_invalid() {
            st().main = hwnd; // before the engine, which reports to it
            let _ = SetForegroundWindow(hwnd);
        }
        let show = if st().path.is_empty() {
            make_canvas(hwnd, w, h).map(Show::Art)
        } else {
            make_engine(hwnd, st().generation << 8 | i & 0xFF).and_then(|e| {
                e.SetSource(&source)?;
                e.Play()?;
                Ok(Show::Video(e))
            })
        };
        if let Ok(show) = show {
            st().screens.push(Screen { hwnd, monitor: *monitor, show, playing: true });
        }
    }
    if st().main.is_invalid() {
        return;
    }
    draw_art(true);
    animate();
    let mut m = MSG::default();
    while GetMessageW(&mut m, None, 0, 0).0 > 0 {
        let _ = TranslateMessage(&m);
        DispatchMessageW(&m);
    }
}

unsafe extern "system" fn saver_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_MOUSEWHEEL | WM_CLOSE => PostQuitMessage(0),
        WM_MOUSEMOVE => {
            // Also sent when the window appears under a resting mouse.
            let mut now = POINT::default();
            let _ = GetCursorPos(&mut now);
            let from = *st().mouse.get_or_insert((now.x, now.y));
            if (now.x - from.0).abs().max((now.y - from.1).abs()) > 8 {
                PostQuitMessage(0);
            }
        }
        WM_SETCURSOR => {
            SetCursor(None);
            return LRESULT(1);
        }
        WM_SYSCOMMAND if wp.0 & 0xFFF0 == SC_SCREENSAVE as usize => {} // it already runs
        WM_ENGINE => {
            if let Some(sc) = st().screens.get(lp.0 as usize & 0xFF) {
                fit(sc);
            }
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}
