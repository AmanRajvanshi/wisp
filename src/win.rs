//! Windows 10/11 backend. No std and no C runtime.
//!
//! Video:  one Media Foundation engine (GPU decode) per monitor, drawing into a window
//!         placed between the wallpaper and the desktop icons.
//! Static: handed to the system wallpaper, so it costs nothing while displayed.
//! Built-in: drawn by the GPU a few times a second in the same kind of window, over a matching still image.
//! Lock screen: if asked, shows the same picture, a frame of the video, or something of its own.
//!         Windows allows no motion there, but it can run a screen saver first: see saver.rs.
extern crate alloc;

use alloc::{format, string::String, vec::Vec};
use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::mem::{size_of, zeroed};
use core::ptr::{addr_of, addr_of_mut, null_mut};

use crate::art;
use crate::bindings::*;
use windows_core::{implement, w, Interface, BOOL, BSTR, GUID, HRESULT, HSTRING, PCSTR, PCWSTR, PWSTR};

// ---- minimal runtime -------------------------------------------------------

struct Heap;
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        HeapAlloc(GetProcessHeap().unwrap_unchecked(), HEAP_FLAGS(0), l.size()) as _
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        HeapAlloc(GetProcessHeap().unwrap_unchecked(), HEAP_ZERO_MEMORY, l.size()) as _
    }
    unsafe fn realloc(&self, p: *mut u8, _: Layout, n: usize) -> *mut u8 {
        HeapReAlloc(GetProcessHeap().unwrap_unchecked(), HEAP_FLAGS(0), Some(p as _), n) as _
    }
    unsafe fn dealloc(&self, p: *mut u8, _: Layout) {
        let _ = HeapFree(GetProcessHeap().unwrap_unchecked(), HEAP_FLAGS(0), Some(p as _));
    }
}
#[global_allocator]
static HEAP: Heap = Heap;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { ExitProcess(101) }
}

// Compiler-generated calls that a C runtime would normally satisfy; ntdll always has them.
#[allow(dead_code)]
#[link(name = "ntdll", kind = "raw-dylib")]
extern "C" {
    fn memcpy(d: *mut c_void, s: *const c_void, n: usize) -> *mut c_void;
    fn memmove(d: *mut c_void, s: *const c_void, n: usize) -> *mut c_void;
    fn memset(d: *mut c_void, c: i32, n: usize) -> *mut c_void;
    fn memcmp(a: *const c_void, b: *const c_void, n: usize) -> i32;
    fn wcslen(s: *const u16) -> usize;
    fn RtlGetNtVersionNumbers(major: *mut u32, minor: *mut u32, build: *mut u32); // not subject to compatibility shims
}

/// Named in unwind tables but never reached, because panics abort. 1 = ExceptionContinueSearch.
#[no_mangle]
extern "C" fn __CxxFrameHandler3() -> i32 {
    1
}

#[no_mangle]
static _fltused: i32 = 0; // expected by the linker when floats are used

// ---- state -----------------------------------------------------------------

const WM_TRAY: u32 = WM_APP + 1;
const WM_ENGINE: u32 = WM_APP + 2;
const WM_STILL: u32 = WM_APP + 3;
const WM_OPEN: u32 = WM_APP + 4; // sent by a second copy of the app
const BACKGROUND: &str = "--background"; // started with Windows, so without the window
const DISPLAY_STATE: GUID = GUID::from_u128(0x6fe69556_704a_47a0_8f24_c28d936fda47);
const KEY: PCWSTR = w!("Software\\Wisp");
const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const DESKTOP: PCWSTR = w!("Control Panel\\Desktop");
const STARTUP_APPROVED: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const THEME: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
const MENU_ART: usize = 100; // menu ids from here on are built-in wallpapers
const NAME: PCWSTR = w!("Wisp");
const VIDEO: &[&str] = &["mp4", "mov", "m4v", "wmv", "avi", "mkv", "webm"];
const IMAGE: &[&str] = &["jpg", "jpeg", "png", "bmp", "gif", "tif", "tiff"];

struct Screen {
    hwnd: HWND,
    monitor: HMONITOR,
    show: Show,
    playing: bool,
}

enum Show {
    Video(IMFMediaEngine),
    Art(Canvas),
}

struct Canvas {
    swap: IDXGISwapChain,
    target: ID3D11RenderTargetView,
    w: u32,
    h: u32,
}

/// Draws built-in wallpapers with Direct3D; shared by all monitors.
struct Painter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    vertex: ID3D11VertexShader,
    pixel: ID3D11PixelShader,
    frame: ID3D11Buffer,
}

struct State {
    main: HWND,
    screens: Vec<Screen>,
    painter: Option<Painter>,
    animating: bool,
    last_frame: f64, // seconds; 0 right after a pause
    motion: art::Motion,
    drawing: bool, // a still image is being drawn on another thread
    redraw: bool,  // and another one is needed after it
    lock_asked: bool, // the user just switched the lock screen on or off, so report problems
    saver: bool,             // this process is the screen saver
    mouse: Option<(i32, i32)>, // where it was when the screen saver started
    path: Vec<u16>, // NUL-terminated; empty when no live wallpaper is set
    generation: usize,
    paused: bool,
    locked: bool,
    display_off: bool,
    taskbar_created: u32,
    media_ready: bool,
    ui: Option<window::Ui>, // present only while the window is open
}

struct Global(UnsafeCell<State>);
unsafe impl Sync for Global {} // only touched from the UI thread
static STATE: Global = Global(UnsafeCell::new(State {
    main: HWND(null_mut()),
    screens: Vec::new(),
    painter: None,
    animating: false,
    last_frame: 0.0,
    motion: art::Motion::NEW,
    drawing: false,
    redraw: false,
    lock_asked: false,
    saver: false,
    mouse: None,
    path: Vec::new(),
    generation: 0,
    paused: false,
    locked: false,
    display_off: false,
    taskbar_created: 0,
    media_ready: false,
    ui: None,
}));

/// Each use is short: never hold the reference across a call that pumps messages.
#[allow(clippy::mut_from_ref)]
fn st() -> &'static mut State {
    unsafe { &mut *STATE.0.get() }
}

// ---- helpers ---------------------------------------------------------------

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// What dialogs belong to.
fn owner() -> HWND {
    st().ui.as_ref().map_or(st().main, |ui| ui.hwnd)
}

unsafe fn alert(text: PCWSTR) {
    MessageBoxW(Some(owner()), text, NAME, MB_OK | MB_ICONWARNING | MB_SETFOREGROUND);
}

unsafe fn reg_flag(name: PCWSTR) -> bool {
    let (mut v, mut n) = (0u32, 4u32);
    RegGetValueW(HKEY_CURRENT_USER, KEY, name, RRF_RT_REG_DWORD, None, Some(addr_of_mut!(v) as _), Some(&mut n)) == ERROR_SUCCESS
        && v != 0
}

unsafe fn reg_string(key: PCWSTR, name: PCWSTR) -> Vec<u16> {
    let mut bytes = 0u32;
    if RegGetValueW(HKEY_CURRENT_USER, key, name, RRF_RT_REG_SZ, None, None, Some(&mut bytes)) != ERROR_SUCCESS {
        return Vec::new();
    }
    let mut buf = alloc::vec![0u16; bytes as usize / 2 + 1];
    bytes = buf.len() as u32 * 2;
    if RegGetValueW(HKEY_CURRENT_USER, key, name, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut bytes)) != ERROR_SUCCESS {
        return Vec::new();
    }
    buf.truncate((bytes as usize / 2).max(1));
    if buf.len() <= 1 { Vec::new() } else { buf }
}

unsafe fn reg_set_string(key: PCWSTR, name: PCWSTR, v: &[u16]) {
    let _ = RegSetKeyValueW(HKEY_CURRENT_USER, key, name, REG_SZ.0, Some(v.as_ptr() as _), v.len() as u32 * 2);
}

unsafe fn reg_set_flag(name: PCWSTR, on: bool) {
    let v = on as u32;
    let _ = RegSetKeyValueW(HKEY_CURRENT_USER, KEY, name, REG_DWORD.0, Some(addr_of!(v) as _), 4);
}

unsafe fn is_autostart() -> bool {
    !reg_string(RUN, NAME).is_empty()
}

unsafe fn toggle_autostart() {
    if is_autostart() {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME);
        return;
    }
    // Forget an earlier "Disabled" in Task Manager, which would win over the entry below.
    let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, STARTUP_APPROVED, NAME);
    set_autostart();
}

/// Starts this copy of the app at sign-in.
unsafe fn set_autostart() {
    let mut exe = alloc::vec![0u16; 32768];
    let n = GetModuleFileNameW(None, &mut exe) as usize;
    let mut v = Vec::with_capacity(n + 3);
    v.push(b'"' as u16);
    v.extend_from_slice(&exe[..n]);
    v.extend(wide(&format!("\" {BACKGROUND}")));
    reg_set_string(RUN, NAME, &v);
}

/// Starting with Windows is on until the user switches it off. Later launches only update the
/// path, in case the app was moved or replaced by a newer download.
unsafe fn init_autostart() {
    if is_autostart() || !reg_flag(w!("AutostartSet")) {
        set_autostart();
        reg_set_flag(w!("AutostartSet"), true);
    }
}

/// Calls a DLL function loaded on first use. The media and dialog libraries stay out of memory
/// until needed, and a missing one (Windows "N" editions) is an error instead of a failed launch.
macro_rules! late {
    ($dll:literal, $name:literal, fn($($t:ty),*) -> $r:ty, $($arg:expr),*) => {
        LoadLibraryW(w!($dll)).ok().and_then(|m| GetProcAddress(m, windows_core::s!($name))).map(|f| {
            let f: unsafe extern "system" fn($($t),*) -> $r = core::mem::transmute(f);
            f($($arg),*)
        })
    };
}
type Ptr = *mut c_void;

#[path = "window.rs"]
mod window; // after `late!`, which it uses
#[path = "saver.rs"]
mod saver;

/// Turns a late-bound "create" call into the interface it returned.
unsafe fn created<T: Interface>(hr: Option<HRESULT>, p: Ptr) -> windows_core::Result<T> {
    hr.unwrap_or(E_FAIL).ok()?;
    if p.is_null() { Err(E_FAIL.into()) } else { Ok(T::from_raw(p)) }
}

/// Windows has no documented calls for dark menus. These uxtheme functions have no
/// names, only numbers, and exist since Windows 10 1809.
unsafe fn uxtheme(number: usize) -> Option<unsafe extern "system" fn() -> isize> {
    let (mut major, mut minor, mut build) = (0u32, 0u32, 0u32);
    RtlGetNtVersionNumbers(&mut major, &mut minor, &mut build);
    if major < 10 || build & 0xFFFF < 17763 {
        return None; // the numbers may mean something else there
    }
    GetProcAddress(LoadLibraryW(w!("uxtheme.dll")).ok()?, PCSTR(number as _))
}

/// Lets menus and the file dialog follow the dark app mode.
unsafe fn follow_dark_mode() {
    if let Some(f) = uxtheme(135) {
        // SetPreferredAppMode(AllowDark); in 1809 AllowDarkModeForApp(true), which takes the same 1.
        let f: unsafe extern "system" fn(i32) -> i32 = core::mem::transmute(f);
        f(1);
    }
    for number in [104, 136] {
        // RefreshImmersiveColorPolicyState, FlushMenuThemes
        if let Some(f) = uxtheme(number) {
            let f: unsafe extern "system" fn() = core::mem::transmute(f);
            f();
        }
    }
}

// ---- desktop integration -----------------------------------------------------

struct Host {
    parent: HWND,
    /// Set on Windows 11 24H2+, where icons and wallpaper are both children of Progman.
    icons: Option<HWND>,
}

unsafe extern "system" fn find_worker(top: HWND, out: LPARAM) -> BOOL {
    if FindWindowExW(Some(top), None, w!("SHELLDLL_DefView"), None).is_ok() {
        if let Ok(w) = FindWindowExW(None, Some(top), w!("WorkerW"), None) {
            *(out.0 as *mut HWND) = w;
        }
    }
    true.into()
}

unsafe fn desktop_host() -> Option<Host> {
    let progman = FindWindowW(w!("Progman"), None).ok()?;
    // Undocumented but long-stable: asks Explorer to split the wallpaper from the icons.
    SendMessageTimeoutW(progman, 0x052C, WPARAM(0xD), LPARAM(1), SMTO_NORMAL, 1000, None);
    if GetWindowLongPtrW(progman, GWL_EXSTYLE) as u32 & WS_EX_NOREDIRECTIONBITMAP.0 != 0 {
        if let Ok(icons) = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None) {
            return Some(Host { parent: progman, icons: Some(icons) });
        }
    }
    let mut worker = HWND(null_mut());
    let _ = EnumWindows(Some(find_worker), LPARAM(addr_of_mut!(worker) as isize));
    Some(Host { parent: if worker.is_invalid() { progman } else { worker }, icons: None })
}

unsafe extern "system" fn add_monitor(m: HMONITOR, _: HDC, r: *mut RECT, out: LPARAM) -> BOOL {
    (*(out.0 as *mut Vec<(HMONITOR, RECT)>)).push((m, *r));
    true.into()
}

unsafe fn repaint_wallpaper() {
    let _ = SystemParametersInfoW(SPI_SETDESKWALLPAPER, 0, None, SPIF_SENDCHANGE);
}

// ---- built-in wallpapers -------------------------------------------------------

unsafe fn current_art() -> Option<&'static art::Scene> {
    let name = reg_string(KEY, w!("Art"));
    art::SCENES.iter().find(|s| wide(s.name) == name)
}

const ART: &str = "art:"; // before the name of a built-in wallpaper, in the setting for the lock screen

/// What was chosen for the lock screen alone: `ART` and a name, or a path. Empty if it follows the desktop.
unsafe fn own_lock() -> Vec<u16> {
    reg_string(KEY, w!("LockChoice"))
}

unsafe fn lock_scene() -> Option<&'static art::Scene> {
    let own = own_lock();
    if own.is_empty() {
        return current_art();
    }
    art::SCENES.iter().find(|s| wide(&format!("{ART}{}", s.name)) == own)
}

/// The file for the lock screen, if it is one that Wisp was given.
unsafe fn lock_file() -> Vec<u16> {
    let own = own_lock();
    if lock_scene().is_some() {
        Vec::new()
    } else if own.is_empty() {
        reg_string(KEY, w!("Video"))
    } else {
        own
    }
}

/// `choice` is as in `own_lock`.
unsafe fn set_lock(choice: &[u16]) {
    if choice.is_empty() {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, KEY, w!("LockChoice"));
    } else {
        reg_set_string(KEY, w!("LockChoice"), choice);
        reg_set_flag(w!("Lock"), true);
    }
    st().lock_asked = true;
    update_still();
}

/// The built-in wallpaper that this process draws.
unsafe fn shown_art() -> Option<&'static art::Scene> {
    if st().saver { lock_scene().or(Some(&art::SCENES[0])) } else { current_art() }
}

/// The file name's ending in lower case. `path` is NUL-terminated.
fn extension(path: &[u16]) -> String {
    let s = String::from_utf16_lossy(path.strip_suffix(&[0]).unwrap_or(path));
    s.rsplit('.').next().unwrap_or("").to_ascii_lowercase()
}

fn is_video(path: &[u16]) -> bool {
    VIDEO.contains(&extension(path).as_str())
}

unsafe fn is_dark() -> bool {
    let (mut light, mut n) = (1u32, 4u32); // the value is missing until the user first picks a mode
    let _ = RegGetValueW(HKEY_CURRENT_USER, THEME, w!("AppsUseLightTheme"), RRF_RT_REG_DWORD, None, Some(addr_of_mut!(light) as _), Some(&mut n));
    light == 0
}

/// The system wallpaper's path, NUL-terminated; just the NUL when it is a plain colour.
unsafe fn system_wallpaper() -> Vec<u16> {
    let mut buf = alloc::vec![0u16; 1024];
    let _ = SystemParametersInfoW(SPI_GETDESKWALLPAPER, buf.len() as u32 - 1, Some(buf.as_mut_ptr() as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
    buf.truncate(n + 1);
    buf
}

unsafe fn set_system_wallpaper(path: &mut [u16]) -> bool {
    SystemParametersInfoW(SPI_SETDESKWALLPAPER, 0, Some(path.as_mut_ptr() as _), SPIF_UPDATEINIFILE | SPIF_SENDCHANGE).is_ok()
}

/// Wisp's own folder, without a NUL.
unsafe fn data_dir() -> Option<Vec<u16>> {
    let mut dir = alloc::vec![0u16; 1024];
    let n = ExpandEnvironmentStringsW(w!("%LOCALAPPDATA%\\Wisp"), Some(&mut dir)) as usize;
    if n == 0 || n > dir.len() {
        return None;
    }
    dir.truncate(n);
    let _ = CreateDirectoryW(PCWSTR(dir.as_ptr()), None);
    dir.pop();
    Some(dir)
}

fn join(dir: &[u16], name: &str) -> Vec<u16> {
    dir.iter().copied().chain(wide(&format!("\\{name}"))).collect()
}

/// `path` is NUL-terminated.
unsafe fn exists(path: &[u16]) -> bool {
    GetFileAttributesW(PCWSTR(path.as_ptr())) != u32::MAX
}

/// Returns the picture `prefix` + `suffix`, having `make` write it if it is missing.
/// Others are then removed, so only the current choices stay on disk.
unsafe fn picture(prefix: &str, suffix: &str, make: impl FnOnce(&mut dyn FnMut(&[u8]) -> bool) -> bool) -> Option<Vec<u16>> {
    let dir = data_dir()?;
    let file = join(&dir, &format!("{prefix}{suffix}"));
    if exists(&file) {
        return Some(file);
    }
    let part = join(&dir, "drawing.part");
    let out = CreateFileW(PCWSTR(part.as_ptr()), GENERIC_WRITE.0, FILE_SHARE_NONE, None, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, None).ok()?;
    let made = make(&mut |row| {
        let mut written = 0u32;
        WriteFile(out, Some(row), Some(&mut written), None).is_ok() && written as usize == row.len()
    });
    let _ = CloseHandle(out);
    if !made || MoveFileExW(PCWSTR(part.as_ptr()), PCWSTR(file.as_ptr()), MOVEFILE_REPLACE_EXISTING).is_err() {
        return None;
    }
    // Remove earlier pictures, and only those. The desktop and the lock screen may each have one.
    let in_use = [current_art(), lock_scene()].map(|s| s.map_or(String::from("video-"), |s| format!("{}-v", s.name)));
    for start in art::SCENES.iter().map(|s| format!("{}-v", s.name)).chain(Some(String::from("video-"))) {
        if in_use.contains(&start) && !prefix.starts_with(&start) {
            continue;
        }
        let pattern = format!("{start}*.bmp");
        let mut found: WIN32_FIND_DATAW = zeroed();
        let Ok(search) = FindFirstFileW(PCWSTR(join(&dir, &pattern).as_ptr()), &mut found) else { continue };
        loop {
            let n = found.cFileName.iter().position(|&c| c == 0).unwrap_or(0);
            let name = String::from_utf16_lossy(&found.cFileName[..n]);
            if !name.starts_with(prefix) {
                let _ = DeleteFileW(PCWSTR(join(&dir, &name).as_ptr()));
            }
            if FindNextFileW(search, &mut found).is_err() {
                break;
            }
        }
        let _ = FindClose(search);
    }
    Some(file)
}

/// Returns the image file for a scene, drawing it the first time.
unsafe fn art_file(scene: &art::Scene, dark: bool, w: usize, h: usize) -> Option<Vec<u16>> {
    let prefix = format!("{}-v{}-{w}x{h}-", scene.name, art::VERSION);
    picture(&prefix, if dark { "dark.bmp" } else { "light.bmp" }, |out| art::draw(scene, dark, 0.0, w, h, out))
}

/// Pixels of the largest monitor.
unsafe fn still_size() -> Option<(usize, usize)> {
    let mut monitors: Vec<(HMONITOR, RECT)> = Vec::new();
    let _ = EnumDisplayMonitors(None, None, Some(add_monitor), LPARAM(addr_of_mut!(monitors) as isize));
    monitors.iter().map(|(_, r)| ((r.right - r.left) as usize, (r.bottom - r.top) as usize)).max_by_key(|(w, h)| w * h)
}

unsafe extern "system" fn draw_still(main: *mut c_void) -> u32 {
    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    if let (Some(scene), Some((w, h))) = (current_art(), still_size()) {
        art_file(scene, is_dark(), w, h);
    }
    let result = update_lock();
    CoUninitialize();
    let _ = PostMessageW(Some(HWND(main)), WM_STILL, WPARAM(result as usize), LPARAM(0));
    0
}

/// Draws the still image if needed and updates the lock screen, on another thread because it takes a
/// moment; WM_STILL then shows the image. Call it whenever the choice of wallpaper changes.
unsafe fn update_still() {
    let s = st();
    if s.drawing {
        s.redraw = true;
        return;
    }
    s.redraw = false;
    if let Ok(thread) = CreateThread(None, 0, Some(draw_still), Some(s.main.0), THREAD_CREATION_FLAGS(0), None) {
        s.drawing = true;
        let _ = CloseHandle(thread);
    }
}

/// Puts up the still image of the chosen wallpaper.
unsafe fn show_still(lock: Lock) {
    st().drawing = false;
    if st().redraw {
        return update_still(); // the choice or the theme changed meanwhile
    }
    if let (Some(scene), Some((w, h))) = (current_art(), still_size()) {
        if let Some(mut file) = art_file(scene, is_dark(), w, h) {
            if system_wallpaper() != file {
                set_system_wallpaper(&mut file);
            }
        }
    }
    if core::mem::take(&mut st().lock_asked) {
        match lock {
            Lock::Done => {}
            Lock::Failed if reg_flag(w!("Lock")) => {
                reg_set_flag(w!("Lock"), false);
                alert(w!("Windows did not accept the lock screen picture."));
            }
            _ => alert(w!("Your earlier lock screen could not be brought back. Choose one in Settings > Personalization > Lock screen.")),
        }
        window::refresh();
    }
}

// ---- lock screen ---------------------------------------------------------------

#[derive(Clone, Copy)]
enum Lock {
    Done,
    Failed,
    NoBackup, // switched off, but there is no earlier picture to put back
}

unsafe fn wait(status: impl Fn() -> windows_core::Result<AsyncStatus>) -> windows_core::Result<()> {
    for _ in 0..1500 {
        match status()? {
            AsyncStatus::Started => Sleep(10),
            _ => return Ok(()), // failures are reported by GetResults
        }
    }
    Err(E_FAIL.into())
}

/// `path` is NUL-terminated.
unsafe fn set_lock_picture(path: &[u16]) -> windows_core::Result<()> {
    let open = StorageFile::GetFileFromPathAsync(&HSTRING::from_wide(&path[..path.len() - 1]))?;
    wait(|| open.Status())?;
    let set = LockScreen::SetImageFileAsync(&open.GetResults()?)?;
    wait(|| set.Status())?;
    set.GetResults()
}

/// Copies the user's own lock screen picture, because Windows does not keep it.
unsafe fn back_up_lock_picture() -> Option<Vec<u16>> {
    let url = LockScreen::OriginalImageFile().ok()?.AbsoluteUri().ok()?;
    let mut path = alloc::vec![0u16; 32768];
    let mut n = path.len() as u32;
    late!("shlwapi.dll", "PathCreateFromUrlW", fn(PCWSTR, *mut u16, *mut u32, u32) -> HRESULT,
        PCWSTR(url.as_ptr()), path.as_mut_ptr(), &mut n, 0)?.ok().ok()?;
    let name = String::from_utf16_lossy(&path[..path.iter().position(|&c| c == 0)?]);
    let dir = data_dir()?;
    if name.to_ascii_lowercase().starts_with(&String::from_utf16_lossy(&dir).to_ascii_lowercase()) {
        return None; // one of ours
    }
    let ext = name.rsplit('.').next().filter(|e| e.len() <= 4).unwrap_or("jpg");
    let copy = join(&dir, &format!("lock-before.{ext}"));
    CopyFileW(PCWSTR(path.as_ptr()), PCWSTR(copy.as_ptr()), false).ok()?;
    Some(copy)
}

/// Makes the lock screen match the wallpaper, or puts the user's own picture back once switched off.
/// Runs on the drawing thread.
unsafe fn update_lock() -> Lock {
    let shown = reg_string(KEY, w!("LockShown")); // the picture Wisp put there; empty if none
    if !reg_flag(w!("Lock")) {
        if shown.is_empty() {
            return Lock::Done;
        }
        let old = reg_string(KEY, w!("LockPrevious"));
        if !old.is_empty() && set_lock_picture(&old).is_err() {
            return Lock::Failed; // tried again next time
        }
        for name in [w!("LockShown"), w!("LockPrevious")] {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, KEY, name);
        }
        if old.is_empty() {
            return Lock::NoBackup;
        }
        let _ = DeleteFileW(PCWSTR(old.as_ptr()));
        return Lock::Done;
    }
    let file = lock_file();
    let picture = if let Some(scene) = lock_scene() {
        still_size().and_then(|(w, h)| art_file(scene, is_dark(), w, h))
    } else if !file.is_empty() {
        if !exists(&file) {
            return Lock::Done; // perhaps an unplugged drive: leave everything as it is
        }
        if is_video(&file) { video_file(&file) } else { Some(file) }
    } else {
        Some(system_wallpaper())
    };
    let Some(picture) = picture else { return Lock::Failed };
    if picture.len() <= 1 || picture == shown {
        return Lock::Done; // a plain colour, or nothing new
    }
    if shown.is_empty() {
        if let Some(copy) = back_up_lock_picture() {
            reg_set_string(KEY, w!("LockPrevious"), &copy);
        }
    }
    if set_lock_picture(&picture).is_err() {
        return Lock::Failed;
    }
    reg_set_string(KEY, w!("LockShown"), &picture);
    Lock::Done
}

/// Returns an image file with a frame of the video, making it the first time.
unsafe fn video_file(video: &[u16]) -> Option<Vec<u16>> {
    let mut found: WIN32_FIND_DATAW = zeroed();
    let _ = FindClose(FindFirstFileW(PCWSTR(video.as_ptr()), &mut found).ok()?);
    let time = found.ftLastWriteTime;
    // FNV-1a over the path and date, so an edited or replaced file gets a new picture.
    let id = video.iter().map(|&c| c as u32).chain([time.dwLowDateTime, time.dwHighDateTime])
        .fold(0xcbf2_9ce4_8422_2325u64, |h, v| (h ^ v as u64).wrapping_mul(0x100_0000_01b3));
    picture(&format!("video-{id:016x}"), ".bmp", |out| {
        let started = late!("mfplat.dll", "MFStartup", fn(u32, u32) -> HRESULT, MF_VERSION, MFSTARTUP_LITE);
        if !started.is_some_and(|hr| hr.is_ok()) {
            return false;
        }
        let done = write_frame(video, out).unwrap_or(false);
        let _ = late!("mfplat.dll", "MFShutdown", fn() -> HRESULT,);
        done
    })
}

/// Writes the frame one second in (the first is often black), or the last of a shorter video.
unsafe fn write_frame(video: &[u16], out: &mut dyn FnMut(&[u8]) -> bool) -> windows_core::Result<bool> {
    const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    let mut p: Ptr = null_mut();
    let hr = late!("mfplat.dll", "MFCreateAttributes", fn(*mut Ptr, u32) -> HRESULT, &mut p, 1);
    let attrs: IMFAttributes = created(hr, p)?;
    attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?; // converts to RGB
    let mut p: Ptr = null_mut();
    let hr = late!("mfreadwrite.dll", "MFCreateSourceReaderFromURL", fn(PCWSTR, Ptr, *mut Ptr) -> HRESULT,
        PCWSTR(video.as_ptr()), attrs.as_raw(), &mut p);
    let reader: IMFSourceReader = created(hr, p)?;
    let mut p: Ptr = null_mut();
    let hr = late!("mfplat.dll", "MFCreateMediaType", fn(*mut Ptr) -> HRESULT, &mut p);
    let rgb: IMFMediaType = created(hr, p)?;
    rgb.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    rgb.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
    reader.SetCurrentMediaType(STREAM, None, &rgb)?;

    let mut last = None;
    for _ in 0..600 {
        let (mut flags, mut time, mut sample) = (0u32, 0i64, None);
        reader.ReadSample(STREAM, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample))?;
        last = sample.or(last);
        if flags & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0) as u32 != 0 || time >= 10_000_000 {
            break;
        }
    }
    let Some(sample): Option<IMFSample> = last else { return Ok(false) };

    let kind = reader.GetCurrentMediaType(STREAM)?;
    let size = kind.GetUINT64(&MF_MT_FRAME_SIZE)?;
    let (full_w, full_h) = ((size >> 32) as usize, size as u32 as usize);
    let stride = kind.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(-(full_w as isize * 4), |s| s as i32 as isize);
    // Decoders pad frames, e.g. 1080 lines to 1088; the aperture is the part to show.
    let (mut left, mut top, mut w, mut h) = (0, 0, full_w, full_h);
    let mut area = [0u8; 16]; // MFVideoArea
    if kind.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None).is_ok()
        || reader.GetNativeMediaType(STREAM, 0)?.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None).is_ok()
    {
        let short = |i: usize| i16::from_le_bytes([area[i], area[i + 1]]).max(0) as usize;
        let long = |i: usize| i32::from_le_bytes([area[i], area[i + 1], area[i + 2], area[i + 3]]).max(0) as usize;
        let (x, y, aw, ah) = (short(2), short(6), long(8), long(12));
        if aw > 0 && ah > 0 && x + aw <= full_w && y + ah <= full_h {
            (left, top, w, h) = (x, y, aw, ah);
        }
    }

    let buffer = sample.ConvertToContiguousBuffer()?;
    let (mut data, mut len): (*mut u8, u32) = (null_mut(), 0);
    buffer.Lock(&mut data, None, Some(&mut len))?;
    let pitch = stride.unsigned_abs();
    let mut ok = !data.is_null() && w > 0 && h > 0 && pitch >= full_w * 4 && len as usize >= pitch * full_h && out(&art::bmp_head(w, h));
    if ok {
        let pixels = core::slice::from_raw_parts(data, len as usize);
        let mut row = alloc::vec![0u8; (w * 3 + 3) & !3];
        for y in (top..top + h).rev() {
            let line = if stride < 0 { full_h - 1 - y } else { y };
            let from = &pixels[line * pitch + left * 4..][..w * 4];
            for (to, px) in row.chunks_exact_mut(3).zip(from.chunks_exact(4)) {
                to.copy_from_slice(&px[..3]);
            }
            ok = out(&row);
            if !ok {
                break;
            }
        }
    }
    let _ = buffer.Unlock();
    Ok(ok)
}

unsafe fn pick_art(scene: &art::Scene) {
    if current_art().is_none() {
        reg_set_string(KEY, w!("Previous"), &system_wallpaper());
        for (name, fill) in [(w!("WallpaperStyle"), "10"), (w!("TileWallpaper"), "0")] {
            let old = reg_string(DESKTOP, name);
            reg_set_string(KEY, name, if old.is_empty() { &[0] } else { &old });
            reg_set_string(DESKTOP, name, &wide(fill));
        }
    }
    reg_set_string(KEY, w!("Art"), &wide(scene.name));
    remove_live();
    st().paused = false;
    start_live(); // first, so the choice shows at once; without a usable GPU the still image has to do
    update_still();
}

/// Stops managing the wallpaper and puts back the user's fill/fit/tile choice.
unsafe fn leave_art() {
    let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, KEY, w!("Art"));
    for name in [w!("WallpaperStyle"), w!("TileWallpaper")] {
        let old = reg_string(KEY, name);
        if !old.is_empty() {
            reg_set_string(DESKTOP, name, &old);
        }
    }
}

/// Leaves the built-in wallpapers and brings back whatever was there before them.
unsafe fn restore_previous() {
    if current_art().is_none() {
        return;
    }
    leave_art();
    let mut old = reg_string(KEY, w!("Previous"));
    if old.is_empty() {
        old.push(0); // a plain colour
    }
    set_system_wallpaper(&mut old);
}

// ---- video -------------------------------------------------------------------

#[implement(IMFMediaEngineNotify)]
struct Notify {
    main: isize,
    /// generation << 8 | screen index
    id: usize,
}
impl IMFMediaEngineNotify_Impl for Notify_Impl {
    fn EventNotify(&self, event: u32, _: usize, _: u32) -> windows_core::Result<()> {
        // Runs on a Media Foundation thread: forward only what matters.
        let e = MF_MEDIA_ENGINE_EVENT(event as i32);
        if e == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA || e == MF_MEDIA_ENGINE_EVENT_FORMATCHANGE || e == MF_MEDIA_ENGINE_EVENT_ERROR {
            unsafe {
                let _ = PostMessageW(Some(HWND(self.main as _)), WM_ENGINE, WPARAM(event as usize), LPARAM(self.id as isize));
            }
        }
        Ok(())
    }
}

unsafe fn make_device(flags: D3D11_CREATE_DEVICE_FLAG) -> windows_core::Result<ID3D11Device> {
    let mut p: Ptr = null_mut();
    let hr = late!("d3d11.dll", "D3D11CreateDevice",
        fn(Ptr, i32, Ptr, u32, Ptr, u32, u32, *mut Ptr, Ptr, Ptr) -> HRESULT,
        null_mut(), D3D_DRIVER_TYPE_HARDWARE.0, null_mut(), flags.0, null_mut(), 0, D3D11_SDK_VERSION, &mut p, null_mut(), null_mut());
    created(hr, p)
}

unsafe fn make_engine(hwnd: HWND, id: usize) -> windows_core::Result<IMFMediaEngine> {
    let device = make_device(D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT)?;
    let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);

    let (mut token, mut p): (u32, Ptr) = (0, null_mut());
    let hr = late!("mfplat.dll", "MFCreateDXGIDeviceManager", fn(*mut u32, *mut Ptr) -> HRESULT, &mut token, &mut p);
    let manager: IMFDXGIDeviceManager = created(hr, p)?;
    manager.ResetDevice(&device, token)?;

    let mut p: Ptr = null_mut();
    let hr = late!("mfplat.dll", "MFCreateAttributes", fn(*mut Ptr, u32) -> HRESULT, &mut p, 3);
    let attrs: IMFAttributes = created(hr, p)?;
    let notify: IMFMediaEngineNotify = Notify { main: st().main.0 as isize, id }.into();
    attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
    attrs.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &manager)?;
    attrs.SetUINT64(&MF_MEDIA_ENGINE_PLAYBACK_HWND, hwnd.0 as u64)?;

    let factory: IMFMediaEngineClassFactory = CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
    let engine = factory.CreateInstance(MF_MEDIA_ENGINE_FORCEMUTE.0 as u32, &attrs)?;
    engine.SetMuted(true)?;
    engine.SetLoop(true)?;
    Ok(engine)
}

// ---- moving built-in wallpapers ------------------------------------------------

const HLSL: &str = "
cbuffer Frame : register(b0) { float4 size; float4 back[3]; float4 shapes[32]; };
#define ARGS
#define U(field) field
#define FRAC frac
";
const HLSL_MAIN: &str = "
struct Corner { float4 pos : SV_Position; float4 lines : LINES; };
Corner corner(uint i : SV_VertexID) {
    float x = float(i / 2) / COLUMNS;
    Corner p;
    p.pos = float4(x * 2 - 1, i % 2 ? 1 : -1, 0, 1); // bottom first: clockwise, or it is culled
    p.lines = waves((x - 0.5) * size.x / size.y);
    return p;
}
float4 pixel(Corner p) : SV_Target { return float4(shade(p.pos.xy, p.lines), 1); }
";

/// `entry` and `model` are NUL-terminated.
unsafe fn compile(source: &str, entry: &[u8], model: &[u8]) -> windows_core::Result<ID3DBlob> {
    let mut p: Ptr = null_mut();
    let hr = late!("d3dcompiler_47.dll", "D3DCompile",
        fn(*const u8, usize, Ptr, Ptr, Ptr, *const u8, *const u8, u32, u32, *mut Ptr, Ptr) -> HRESULT,
        source.as_ptr(), source.len(), null_mut(), null_mut(), null_mut(), entry.as_ptr(), model.as_ptr(), 0, 0, &mut p, null_mut());
    created(hr, p)
}

unsafe fn make_painter(scene: &art::Scene) -> windows_core::Result<Painter> {
    let device = make_device(D3D11_CREATE_DEVICE_BGRA_SUPPORT)?;
    let source = art::shader(scene, HLSL, HLSL_MAIN);
    let code = |b: &ID3DBlob| core::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize());
    let (mut vertex, mut pixel, mut frame) = (None, None, None);
    device.CreateVertexShader(code(&compile(&source, b"corner\0", b"vs_4_0\0")?), None, Some(&mut vertex))?;
    device.CreatePixelShader(code(&compile(&source, b"pixel\0", b"ps_4_0\0")?), None, Some(&mut pixel))?;
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: size_of::<art::Frame>() as u32,
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        ..Default::default()
    };
    device.CreateBuffer(&desc, None, Some(&mut frame))?;
    let context = device.GetImmediateContext()?;
    let (Some(vertex), Some(pixel), Some(frame)) = (vertex, pixel, frame) else { return Err(E_FAIL.into()) };
    Ok(Painter { device, context, vertex, pixel, frame })
}

unsafe fn make_canvas(hwnd: HWND, w: i32, h: i32) -> windows_core::Result<Canvas> {
    if st().painter.is_none() {
        let Some(scene) = shown_art() else { return Err(E_FAIL.into()) };
        st().painter = Some(make_painter(scene)?);
    }
    let Some(painter) = &st().painter else { return Err(E_FAIL.into()) };
    let (w, h) = (w as u32, h as u32);
    let factory: IDXGIFactory = painter.device.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent()?;
    let mut desc: DXGI_SWAP_CHAIN_DESC = zeroed();
    desc.BufferDesc.Width = w;
    desc.BufferDesc.Height = h;
    desc.BufferDesc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
    desc.SampleDesc.Count = 1;
    desc.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
    desc.BufferCount = 1;
    desc.OutputWindow = hwnd;
    desc.Windowed = true.into();
    desc.SwapEffect = DXGI_SWAP_EFFECT_DISCARD; // copies, so it stretches and works in layered child windows
    let (mut swap, mut target) = (None, None);
    factory.CreateSwapChain(&painter.device, &desc, &mut swap).ok()?;
    let Some(swap): Option<IDXGISwapChain> = swap else { return Err(E_FAIL.into()) };
    let buffer: ID3D11Texture2D = swap.GetBuffer(0)?;
    painter.device.CreateRenderTargetView(&buffer, None, Some(&mut target))?;
    let Some(target) = target else { return Err(E_FAIL.into()) };
    Ok(Canvas { swap, target, w, h })
}

impl Painter {
    unsafe fn draw(&self, c: &Canvas, scene: &art::Scene, dark: f32, t: f64) -> HRESULT {
        let frame = art::frame(scene, dark, t, c.w as usize, c.h as usize);
        let x = &self.context;
        x.UpdateSubresource(&self.frame, 0, None, addr_of!(frame) as _, 0, 0);
        x.OMSetRenderTargets(Some(&[Some(c.target.clone())]), None);
        x.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: c.w as f32, Height: c.h as f32, MaxDepth: 1.0, ..Default::default() }]));
        x.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
        x.VSSetShader(&self.vertex, None);
        x.PSSetShader(&self.pixel, None);
        x.VSSetConstantBuffers(0, Some(&[Some(self.frame.clone())]));
        x.PSSetConstantBuffers(0, Some(&[Some(self.frame.clone())]));
        x.Draw(art::COLUMNS * 2 + 2, 0);
        c.swap.Present(0, DXGI_PRESENT(0))
    }
}

/// Moves the animation on and draws it. `all` includes monitors where it is not playing.
unsafe fn draw_art(all: bool) {
    let Some(scene) = shown_art() else { return };
    let dark = is_dark();
    let s = st();
    let now = seconds();
    let dt = if s.last_frame == 0.0 { 0.0 } else { now - s.last_frame };
    s.last_frame = now;
    if all {
        s.motion.dark = dark as u8 as f32; // no fade
    }
    s.motion.step(dt, dark);
    let Some(painter) = &s.painter else { return };
    let mut lost = false;
    for sc in &s.screens {
        if let Show::Art(canvas) = &sc.show {
            if all || sc.playing {
                lost |= painter.draw(canvas, scene, s.motion.dark, s.motion.clock).is_err();
            }
        }
    }
    if lost && s.saver {
        PostQuitMessage(0); // Windows then shows the lock screen
    } else if lost {
        // The graphics driver was updated or reset: start over with a new device.
        stop_live();
        SetCoalescableTimer(Some(st().main), 2, 2000, Some(rebuild_timer), 0);
    }
}

unsafe fn seconds() -> f64 {
    let (mut now, mut rate) = (0i64, 1i64);
    let _ = QueryPerformanceCounter(&mut now);
    let _ = QueryPerformanceFrequency(&mut rate);
    now as f64 / rate as f64
}

/// Window timers are too uneven for smooth motion, so this one only starts each frame early, and
/// then waits for the screen.
unsafe extern "system" fn frame_timer(_: HWND, _: u32, _: usize, _: u32) {
    let due = st().last_frame + 0.75 / art::FPS;
    while DwmFlush().is_ok() && seconds() < due {}
    draw_art(false);
    animate();
    if st().animating {
        start_frame_timer(); // counts from now, so a slow frame cannot crowd out the other timers
    }
}

unsafe fn start_frame_timer() {
    SetCoalescableTimer(Some(st().main), 4, 10, Some(frame_timer), TIMERV_NO_COALESCING);
}

/// Runs the frame timer only while a built-in wallpaper can be seen.
unsafe fn animate() {
    let s = st();
    let on = s.screens.iter().any(|sc| sc.playing && matches!(sc.show, Show::Art(_)));
    if on != s.animating {
        s.animating = on;
        s.last_frame = 0.0;
        if on {
            start_frame_timer();
        } else {
            let _ = KillTimer(Some(s.main), 4);
        }
    }
}

unsafe fn stop_live() {
    let s = st();
    let _ = KillTimer(Some(s.main), 1);
    let _ = KillTimer(Some(s.main), 4);
    s.animating = false;
    let screens = core::mem::take(&mut s.screens);
    s.generation += 1; // makes queued events from the old engines stale
    if screens.is_empty() {
        return;
    }
    for sc in screens {
        if let Show::Video(engine) = &sc.show {
            let _ = engine.Shutdown();
        }
        drop(sc.show);
        let _ = DestroyWindow(sc.hwnd);
    }
    st().painter = None;
    repaint_wallpaper();
}

/// False on Windows "N" editions without the Media Feature Pack.
unsafe fn start_media() -> bool {
    if !st().media_ready {
        let hr = late!("mfplat.dll", "MFStartup", fn(u32, u32) -> HRESULT, MF_VERSION, MFSTARTUP_LITE);
        st().media_ready = hr.unwrap_or(E_FAIL).is_ok();
    }
    st().media_ready
}

unsafe fn start_live() -> bool {
    stop_live();
    let video = !st().path.is_empty();
    if !video && current_art().is_none() {
        return true;
    }
    if video && !start_media() {
        return false;
    }
    let Some(host) = desktop_host() else { return false };
    let mut origin = RECT::default();
    let _ = GetWindowRect(host.parent, &mut origin);
    let mut monitors: Vec<(HMONITOR, RECT)> = Vec::new();
    let _ = EnumDisplayMonitors(None, None, Some(add_monitor), LPARAM(addr_of_mut!(monitors) as isize));
    let source = BSTR::from_wide(&st().path[..st().path.len().saturating_sub(1)]);

    for (i, (monitor, r)) in monitors.iter().enumerate() {
        let (x, y, w, h) = (r.left - origin.left, r.top - origin.top, r.right - r.left, r.bottom - r.top);
        let ex = if host.icons.is_some() { WS_EX_LAYERED | WS_EX_NOACTIVATE } else { WS_EX_NOACTIVATE };
        let Ok(hwnd) = CreateWindowExW(ex, w!("WispVideo"), None, WS_CHILD, x, y, w, h, Some(host.parent), None, None, None) else {
            continue;
        };
        if let Some(icons) = host.icons {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            let _ = SetWindowPos(hwnd, Some(icons), x, y, w, h, SWP_NOACTIVATE);
            if let Ok(worker) = FindWindowExW(Some(host.parent), None, w!("WorkerW"), None) {
                let _ = SetWindowPos(worker, Some(hwnd), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
        let show = if video {
            make_engine(hwnd, st().generation << 8 | i & 0xFF).and_then(|e| e.SetSource(&source).map(|_| Show::Video(e)))
        } else {
            make_canvas(hwnd, w, h).map(Show::Art)
        };
        match show {
            Ok(show) => {
                let _ = ShowWindow(hwnd, SW_SHOWNA);
                st().screens.push(Screen { hwnd, monitor: *monitor, show, playing: false });
            }
            Err(_) => {
                let _ = DestroyWindow(hwnd);
            }
        }
    }
    if st().screens.is_empty() {
        st().painter = None;
        return false;
    }
    draw_art(true);
    sync();
    // One wake-up per second, batched with other system timers.
    SetCoalescableTimer(Some(st().main), 1, 1000, None, 500);
    true
}

/// Scale the video to fill the monitor, cropping whatever does not fit.
unsafe fn fit(sc: &Screen) {
    let Show::Video(engine) = &sc.show else { return };
    let (mut vw, mut vh) = (0u32, 0u32);
    let mut dst = RECT::default();
    let _ = GetClientRect(sc.hwnd, &mut dst);
    if engine.GetNativeVideoSize(Some(&mut vw), Some(&mut vh)).is_err() || vw == 0 || vh == 0 || dst.bottom == 0 {
        return;
    }
    let ratio = (dst.right as f32 / dst.bottom as f32) / (vw as f32 / vh as f32);
    let (w, h) = if ratio < 1.0 { (ratio, 1.0) } else { (1.0, 1.0 / ratio) };
    let src = MFVideoNormalizedRect { left: (1.0 - w) / 2.0, top: (1.0 - h) / 2.0, right: (1.0 + w) / 2.0, bottom: (1.0 + h) / 2.0 };
    if let Ok(ex) = engine.cast::<IMFMediaEngineEx>() {
        let _ = ex.UpdateVideoStream(Some(&src), Some(&dst), None);
    }
}

// ---- pausing -------------------------------------------------------------------

unsafe fn class_is(hwnd: HWND, name: &str) -> bool {
    let mut class = [0u16; 16];
    let n = GetClassNameW(hwnd, &mut class) as usize;
    name.encode_utf16().eq(class[..n].iter().copied())
}

struct Cover {
    work: RECT,
    monitor: HMONITOR,
    covered: bool,
}

unsafe extern "system" fn check_cover(hwnd: HWND, out: LPARAM) -> BOOL {
    let c = &mut *(out.0 as *mut Cover);
    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() || MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) != c.monitor {
        return true.into();
    }
    // Translucent and click-through overlays do not hide the desktop.
    if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & (WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0) != 0 {
        return true.into();
    }
    let mut r = RECT::default();
    if DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, addr_of_mut!(r) as _, size_of::<RECT>() as u32).is_err()
        || r.left > c.work.left || r.top > c.work.top || r.right < c.work.right || r.bottom < c.work.bottom
    {
        return true.into();
    }
    let mut cloaked = 0u32; // other virtual desktops, suspended store apps
    let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, addr_of_mut!(cloaked) as _, 4);
    if cloaked != 0 {
        return true.into();
    }
    if class_is(hwnd, "Progman") || class_is(hwnd, "WorkerW") {
        return true.into();
    }
    c.covered = true;
    false.into()
}

/// Play only on monitors where somebody can actually see the wallpaper.
unsafe fn sync() {
    let s = st();
    let mut power = SYSTEM_POWER_STATUS::default();
    let on_battery = GetSystemPowerStatus(&mut power).is_ok() && power.ACLineStatus == 0;
    let idle = s.paused || s.locked || s.display_off || (on_battery && reg_flag(w!("Battery")));
    for sc in s.screens.iter_mut() {
        let play = !idle && {
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(sc.monitor, &mut mi);
            let mut c = Cover { work: mi.rcWork, monitor: sc.monitor, covered: false };
            let _ = EnumWindows(Some(check_cover), LPARAM(addr_of_mut!(c) as isize));
            !c.covered
        };
        if play != sc.playing {
            let done = match &sc.show {
                Show::Video(engine) if play => engine.Play(),
                Show::Video(engine) => engine.Pause(),
                Show::Art(_) => Ok(()), // the frame timer reads `playing`
            };
            if done.is_ok() {
                sc.playing = play;
            }
        }
    }
    animate();
}

// ---- actions --------------------------------------------------------------------

unsafe fn remove_live() {
    st().path = Vec::new();
    let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, KEY, w!("Video"));
    stop_live();
}

/// `path` is NUL-terminated.
unsafe fn apply(mut path: Vec<u16>) {
    let ext = extension(&path);
    if is_video(&path) {
        st().path = path.clone();
        st().paused = false;
        if start_live() {
            restore_previous();
            reg_set_string(KEY, w!("Video"), &path);
            update_still(); // for the lock screen
        } else {
            remove_live();
            start_live(); // back to the built-in wallpaper, if one was showing
            alert(w!("Could not start video playback. On Windows N editions, install the Media Feature Pack."));
        }
    } else if IMAGE.contains(&ext.as_str()) {
        if current_art().is_some() {
            leave_art();
            stop_live();
        }
        if set_system_wallpaper(&mut path) {
            remove_live();
            update_still(); // for the lock screen
        } else {
            alert(w!("Windows could not set this image as the wallpaper."));
        }
    } else {
        alert(w!("This file type is not supported."));
    }
}

/// NUL-terminated.
unsafe fn ask_for_file() -> Option<Vec<u16>> {
    let mut filter = String::from("Videos and images\0");
    for e in VIDEO.iter().chain(IMAGE) {
        filter.push_str(&format!("*.{e};"));
    }
    filter.push_str("\0\0");
    let filter = wide(&filter);
    let mut file = alloc::vec![0u16; 32768];
    let mut o: OPENFILENAMEW = zeroed();
    o.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    o.hwndOwner = owner();
    o.lpstrFilter = PCWSTR(filter.as_ptr());
    o.lpstrFile = PWSTR(file.as_mut_ptr());
    o.nMaxFile = file.len() as u32;
    o.Flags = OFN_FILEMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR | OFN_EXPLORER;
    let ok = late!("comdlg32.dll", "GetOpenFileNameW", fn(*mut OPENFILENAMEW) -> BOOL, &mut o);
    if !ok.is_some_and(|b| b.as_bool()) {
        return None;
    }
    let n = file.iter().position(|&c| c == 0)?;
    file.truncate(n + 1);
    Some(file)
}

unsafe fn tray(msg: NOTIFY_ICON_MESSAGE) {
    let mut d: NOTIFYICONDATAW = zeroed();
    d.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    d.hWnd = st().main;
    d.uID = 1;
    d.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    d.uCallbackMessage = WM_TRAY;
    if let Ok(module) = GetModuleHandleW(None) {
        d.hIcon = LoadIconW(Some(module.into()), PCWSTR(1 as _)).unwrap_or_default();
    }
    for (dst, src) in d.szTip.iter_mut().zip("Wisp".encode_utf16()) {
        *dst = src;
    }
    let _ = Shell_NotifyIconW(msg, &d);
}

unsafe fn show_menu() {
    let Ok(menu) = CreatePopupMenu() else { return };
    let _ = AppendMenuW(menu, MF_STRING, 8, w!("Open Wisp"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    let live = !st().screens.is_empty();
    let grey = if live { MF_STRING } else { MF_GRAYED };
    let check = |on: bool| if on { MF_CHECKED } else { MF_STRING };
    let art = current_art().map(|s| s.name);
    for group in art::GROUPS {
        let Ok(gallery) = CreatePopupMenu() else { continue };
        let mut current = false;
        for (i, s) in art::SCENES.iter().enumerate().filter(|(_, s)| s.group == group) {
            current |= art == Some(s.name);
            let _ = AppendMenuW(gallery, check(art == Some(s.name)), MENU_ART + i, PCWSTR(wide(s.name).as_ptr()));
        }
        let _ = AppendMenuW(menu, MF_POPUP | check(current), gallery.0 as usize, PCWSTR(wide(group).as_ptr()));
    }
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(menu, MF_STRING, 1, w!("Choose file…"));
    let _ = AppendMenuW(menu, grey, 2, if st().paused { w!("Resume") } else { w!("Pause") });
    let _ = AppendMenuW(menu, if art.is_some() { MF_STRING } else { grey }, 3, w!("Remove wallpaper"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(menu, check(reg_flag(w!("Lock"))), 7, w!("Show on lock screen"));
    let _ = AppendMenuW(menu, check(saver::is_on()), 9, w!("Moving screen saver"));
    let _ = AppendMenuW(menu, check(reg_flag(w!("Battery"))), 4, w!("Pause on battery"));
    let _ = AppendMenuW(menu, check(is_autostart()), 5, w!("Start with Windows"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    if saver::is_on() {
        let _ = AppendMenuW(menu, MF_STRING, 10, w!("Start screen saver and lock"));
    }
    let _ = AppendMenuW(menu, MF_STRING, 6, w!("Quit Wisp"));
    let mut p = POINT::default();
    let _ = GetCursorPos(&mut p);
    let _ = SetForegroundWindow(st().main); // so that clicking elsewhere closes the menu
    let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, None, st().main, None);
    let _ = DestroyMenu(menu);
    act(cmd.0 as usize);
}

/// Carries out a choice from the menu or the window.
unsafe fn act(id: usize) {
    match id {
        1 => {
            if let Some(file) = ask_for_file() {
                apply(file);
            }
        }
        2 => {
            st().paused = !st().paused;
            sync();
        }
        3 => {
            remove_live();
            restore_previous();
            update_still(); // for the lock screen
        }
        4 => {
            reg_set_flag(w!("Battery"), !reg_flag(w!("Battery")));
            sync();
        }
        5 => toggle_autostart(),
        7 => {
            reg_set_flag(w!("Lock"), !reg_flag(w!("Lock")));
            st().lock_asked = true;
            update_still();
        }
        6 => {
            let _ = DestroyWindow(st().main);
            return;
        }
        8 => return window::open(),
        9 => saver::toggle(),
        10 => return saver::start(),
        id => {
            if let Some(scene) = id.checked_sub(MENU_ART).and_then(|i| art::SCENES.get(i)) {
                pick_art(scene);
            }
        }
    }
    window::refresh();
}

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => sync(),
        WM_STILL => show_still(match wp.0 {
            0 => Lock::Done,
            1 => Lock::Failed,
            _ => Lock::NoBackup,
        }),
        WM_TRAY if lp.0 as u32 == WM_LBUTTONUP => window::open(),
        WM_TRAY if lp.0 as u32 == WM_RBUTTONUP => show_menu(),
        WM_OPEN => window::open(),
        WM_ENGINE => {
            let (generation, index) = (lp.0 as usize >> 8, lp.0 as usize & 0xFF);
            if generation != st().generation {
                return LRESULT(0);
            }
            if MF_MEDIA_ENGINE_EVENT(wp.0 as i32) == MF_MEDIA_ENGINE_EVENT_ERROR {
                remove_live();
                update_still(); // for the lock screen
                window::refresh();
                alert(w!("Windows cannot play this video. Try an H.264 .mp4 file."));
            } else if let Some(sc) = st().screens.get(index) {
                fit(sc);
            }
        }
        // Posted, not handled inline: Explorer is still rearranging its own windows.
        WM_DISPLAYCHANGE => {
            SetCoalescableTimer(Some(hwnd), 2, 1000, Some(rebuild_timer), 0);
        }
        // Light/dark mode changed. Posted, because the sender waits for the answer.
        WM_SETTINGCHANGE if lp.0 != 0 && PCWSTR(lp.0 as _).as_wide() == w!("ImmersiveColorSet").as_wide() => {
            SetCoalescableTimer(Some(hwnd), 3, 50, Some(art_timer), 0);
        }
        WM_WTSSESSION_CHANGE => {
            match wp.0 as u32 {
                WTS_SESSION_LOCK => st().locked = true,
                WTS_SESSION_UNLOCK => st().locked = false,
                _ => {}
            }
            sync();
        }
        WM_POWERBROADCAST => {
            if wp.0 as u32 == PBT_POWERSETTINGCHANGE && lp.0 != 0 {
                let p = &*(lp.0 as *const POWERBROADCAST_SETTING);
                if p.PowerSetting == DISPLAY_STATE {
                    st().display_off = p.Data[0] == 0;
                }
            }
            sync();
            return LRESULT(1);
        }
        WM_DESTROY => {
            tray(NIM_DELETE);
            if let Some(hwnd) = st().ui.as_ref().map(|ui| ui.hwnd) {
                let _ = DestroyWindow(hwnd);
            }
            stop_live();
            PostQuitMessage(0);
        }
        _ if msg != 0 && msg == st().taskbar_created => {
            // Explorer restarted and took our child windows with it.
            tray(NIM_ADD);
            SetCoalescableTimer(Some(hwnd), 2, 1000, Some(rebuild_timer), 0);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

unsafe extern "system" fn rebuild_timer(hwnd: HWND, _: u32, id: usize, _: u32) {
    let _ = KillTimer(Some(hwnd), id);
    update_still();
    if !st().path.is_empty() || current_art().is_some() {
        start_live();
        window::refresh();
    }
}

unsafe extern "system" fn art_timer(hwnd: HWND, _: u32, id: usize, _: u32) {
    let _ = KillTimer(Some(hwnd), id);
    follow_dark_mode();
    window::update_theme();
    update_still();
    if !st().animating {
        draw_art(true); // otherwise the next frames fade to the new colours
    }
}

unsafe extern "system" fn video_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// The first command line argument, NUL-terminated; empty if there is none.
unsafe fn argument() -> Vec<u16> {
    let mut argc = 0;
    let argv = CommandLineToArgvW(GetCommandLineW(), &mut argc);
    if argc < 2 || argv.is_null() {
        return Vec::new();
    }
    (*argv.add(1)).as_wide().iter().copied().chain(Some(0)).collect()
}

unsafe fn run() {
    let mut arg = argument();
    if saver::serve(&arg) {
        return;
    }
    let background = arg == wide(BACKGROUND);
    if background {
        arg.clear();
    }
    let mutex = CreateMutexW(None, true, w!("Local\\WispSingleInstance"));
    if mutex.is_err() || GetLastError() == ERROR_ALREADY_EXISTS {
        // Opened again while running: have the first copy show its window.
        if let (false, Ok(first)) = (background, FindWindowW(NAME, NAME)) {
            let mut process = 0;
            GetWindowThreadProcessId(first, Some(&mut process));
            let _ = AllowSetForegroundWindow(process);
            let _ = PostMessageW(Some(first), WM_OPEN, WPARAM(0), LPARAM(0));
        }
        return;
    }
    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    follow_dark_mode();
    init_autostart();
    saver::update();
    let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
    let mut class: WNDCLASSW = zeroed();
    class.hInstance = instance;
    class.lpfnWndProc = Some(main_proc);
    class.lpszClassName = NAME;
    RegisterClassW(&class);
    class.lpfnWndProc = Some(video_proc);
    class.lpszClassName = w!("WispVideo");
    class.hbrBackground = HBRUSH(GetStockObject(BLACK_BRUSH).0);
    RegisterClassW(&class);
    class.lpfnWndProc = Some(window::window_proc);
    class.lpszClassName = w!("WispWindow");
    class.hbrBackground = HBRUSH::default();
    class.hCursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
    class.hIcon = LoadIconW(Some(instance), PCWSTR(1 as _)).unwrap_or_default();
    RegisterClassW(&class);

    st().taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
    // A hidden top-level window (not message-only) still receives system broadcasts.
    let Ok(main) = CreateWindowExW(WS_EX_TOOLWINDOW, NAME, NAME, WS_POPUP, 0, 0, 0, 0, None, None, Some(instance), None) else {
        return;
    };
    st().main = main;
    tray(NIM_ADD);
    let _ = WTSRegisterSessionNotification(main, NOTIFY_FOR_THIS_SESSION);
    let _ = RegisterPowerSettingNotification(HANDLE(main.0), &DISPLAY_STATE, DEVICE_NOTIFY_WINDOW_HANDLE);

    if !arg.is_empty() {
        let mut full = alloc::vec![0u16; 32768];
        let n = GetFullPathNameW(PCWSTR(arg.as_ptr()), Some(&mut full), None) as usize;
        full.truncate(n + 1);
        apply(full);
    } else {
        update_still();
        st().path = reg_string(KEY, w!("Video"));
        // Keep the saved path if the file is only temporarily missing (e.g. unplugged drive).
        if !st().path.is_empty()
            && GetFileAttributesW(PCWSTR(st().path.as_ptr())) == u32::MAX
        {
            st().path = Vec::new();
        }
        start_live();
        if !background {
            window::open();
        }
    }

    let mut m = MSG::default();
    while GetMessageW(&mut m, None, 0, 0).0 > 0 {
        if st().ui.as_ref().is_some_and(|ui| IsDialogMessageW(ui.hwnd, &m).as_bool()) {
            continue; // Tab, arrows and so on
        }
        let _ = TranslateMessage(&m);
        DispatchMessageW(&m);
    }
}

#[no_mangle]
unsafe extern "system" fn start() -> ! {
    run();
    ExitProcess(0)
}
