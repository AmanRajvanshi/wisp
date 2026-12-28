//! Windows 10/11 backend. No std and no C runtime.
//!
//! Video:  one Media Foundation engine (GPU decode) per monitor, drawing into a window
//!         placed between the wallpaper and the desktop icons.
//! Static: handed to the system wallpaper, so it costs nothing while displayed.
//! Built-in: drawn by the GPU a few times a second in the same kind of window, over a matching still image.
extern crate alloc;

use alloc::{format, string::String, vec::Vec};
use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::mem::{size_of, zeroed};
use core::ptr::{addr_of, addr_of_mut, null_mut};

use crate::art;
use crate::bindings::*;
use windows_core::{implement, w, Interface, BOOL, BSTR, GUID, HRESULT, PCWSTR, PWSTR};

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
const DISPLAY_STATE: GUID = GUID::from_u128(0x6fe69556_704a_47a0_8f24_c28d936fda47);
const KEY: PCWSTR = w!("Software\\Wisp");
const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const DESKTOP: PCWSTR = w!("Control Panel\\Desktop");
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
    looking: bool, // the desktop is the active window
    awake: bool,   // something is moving
    drawing: bool, // a still image is being drawn on another thread
    redraw: bool,  // and another one is needed after it
    path: Vec<u16>, // NUL-terminated; empty when no live wallpaper is set
    generation: usize,
    paused: bool,
    locked: bool,
    display_off: bool,
    taskbar_created: u32,
    media_ready: bool,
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
    looking: false,
    awake: false,
    drawing: false,
    redraw: false,
    path: Vec::new(),
    generation: 0,
    paused: false,
    locked: false,
    display_off: false,
    taskbar_created: 0,
    media_ready: false,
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

unsafe fn alert(text: PCWSTR) {
    MessageBoxW(Some(st().main), text, NAME, MB_OK | MB_ICONWARNING | MB_SETFOREGROUND);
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

unsafe fn is_autostart() -> bool {
    !reg_string(RUN, NAME).is_empty()
}

unsafe fn toggle_autostart() {
    if is_autostart() {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME);
        return;
    }
    let mut exe = alloc::vec![0u16; 32768];
    let n = GetModuleFileNameW(None, &mut exe) as usize;
    let mut v = Vec::with_capacity(n + 3);
    v.push(b'"' as u16);
    v.extend_from_slice(&exe[..n]);
    v.extend_from_slice(&[b'"' as u16, 0]);
    reg_set_string(RUN, NAME, &v);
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

/// Turns a late-bound "create" call into the interface it returned.
unsafe fn created<T: Interface>(hr: Option<HRESULT>, p: Ptr) -> windows_core::Result<T> {
    hr.unwrap_or(E_FAIL).ok()?;
    if p.is_null() { Err(E_FAIL.into()) } else { Ok(T::from_raw(p)) }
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

/// Returns the image file for a scene, drawing it the first time. Only the current scene stays on disk.
unsafe fn art_file(scene: &art::Scene, dark: bool, w: usize, h: usize) -> Option<Vec<u16>> {
    let mut dir = alloc::vec![0u16; 1024];
    let n = ExpandEnvironmentStringsW(w!("%LOCALAPPDATA%\\Wisp"), Some(&mut dir)) as usize;
    if n == 0 || n > dir.len() {
        return None;
    }
    dir.truncate(n);
    let _ = CreateDirectoryW(PCWSTR(dir.as_ptr()), None);
    dir.pop();
    let join = |name: &str| -> Vec<u16> { dir.iter().copied().chain(wide(&format!("\\{name}"))).collect() };
    let prefix = format!("{}-v{}-{w}x{h}-", scene.name, art::VERSION);
    let file = join(&format!("{prefix}{}.bmp", if dark { "dark" } else { "light" }));
    if GetFileAttributesW(PCWSTR(file.as_ptr())) != u32::MAX {
        return Some(file);
    }
    let part = join("drawing.part");
    let out = CreateFileW(PCWSTR(part.as_ptr()), GENERIC_WRITE.0, FILE_SHARE_NONE, None, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, None).ok()?;
    let drawn = art::draw(scene, dark, 0.0, w, h, &mut |row| {
        let mut written = 0u32;
        WriteFile(out, Some(row), Some(&mut written), None).is_ok() && written as usize == row.len()
    });
    let _ = CloseHandle(out);
    if !drawn || MoveFileExW(PCWSTR(part.as_ptr()), PCWSTR(file.as_ptr()), MOVEFILE_REPLACE_EXISTING).is_err() {
        return None;
    }
    // Remove earlier drawings, and only those.
    for old in &art::SCENES {
        let mut found: WIN32_FIND_DATAW = zeroed();
        let Ok(search) = FindFirstFileW(PCWSTR(join(&format!("{}-v*.bmp", old.name)).as_ptr()), &mut found) else { continue };
        loop {
            let n = found.cFileName.iter().position(|&c| c == 0).unwrap_or(0);
            let name = String::from_utf16_lossy(&found.cFileName[..n]);
            if !name.starts_with(&prefix) {
                let _ = DeleteFileW(PCWSTR(join(&name).as_ptr()));
            }
            if FindNextFileW(search, &mut found).is_err() {
                break;
            }
        }
        let _ = FindClose(search);
    }
    Some(file)
}

/// Pixels of the largest monitor.
unsafe fn still_size() -> Option<(usize, usize)> {
    let mut monitors: Vec<(HMONITOR, RECT)> = Vec::new();
    let _ = EnumDisplayMonitors(None, None, Some(add_monitor), LPARAM(addr_of_mut!(monitors) as isize));
    monitors.iter().map(|(_, r)| ((r.right - r.left) as usize, (r.bottom - r.top) as usize)).max_by_key(|(w, h)| w * h)
}

unsafe extern "system" fn draw_still(main: *mut c_void) -> u32 {
    if let (Some(scene), Some((w, h))) = (current_art(), still_size()) {
        art_file(scene, is_dark(), w, h);
    }
    let _ = PostMessageW(Some(HWND(main)), WM_STILL, WPARAM(0), LPARAM(0));
    0
}

/// Draws the still image if needed, on another thread because it takes a moment; WM_STILL shows it.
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
unsafe fn show_still() {
    st().drawing = false;
    if st().redraw {
        return update_still(); // the choice or the theme changed meanwhile
    }
    let (Some(scene), Some((w, h))) = (current_art(), still_size()) else { return };
    if let Some(mut file) = art_file(scene, is_dark(), w, h) {
        if system_wallpaper() != file {
            set_system_wallpaper(&mut file);
        }
    }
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
    st().motion.look(true); // show off the new choice
    st().awake = true;
    animate();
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
        let Some(scene) = current_art() else { return Err(E_FAIL.into()) };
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
    let Some(scene) = current_art() else { return };
    let dark = is_dark();
    let s = st();
    let now = seconds();
    let dt = if s.last_frame == 0.0 { 0.0 } else { now - s.last_frame };
    s.last_frame = now;
    if all {
        s.motion.dark = dark as u8 as f32; // no fade
    }
    s.awake = s.motion.step(dt, dark);
    let Some(painter) = &s.painter else { return };
    let mut lost = false;
    for sc in &s.screens {
        if let Show::Art(canvas) = &sc.show {
            if all || sc.playing {
                lost |= painter.draw(canvas, scene, s.motion.dark, s.motion.clock).is_err();
            }
        }
    }
    if lost {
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
}

/// Runs the frame timer only while something moves where it can be seen.
unsafe fn animate() {
    let s = st();
    let on = s.awake && s.screens.iter().any(|sc| sc.playing && matches!(sc.show, Show::Art(_)));
    if on != s.animating {
        s.animating = on;
        s.last_frame = 0.0;
        if on {
            SetCoalescableTimer(Some(s.main), 4, 10, Some(frame_timer), TIMERV_NO_COALESCING);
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

unsafe fn start_live() -> bool {
    stop_live();
    let video = !st().path.is_empty();
    if !video && current_art().is_none() {
        return true;
    }
    if video && !st().media_ready {
        let hr = late!("mfplat.dll", "MFStartup", fn(u32, u32) -> HRESULT, MF_VERSION, MFSTARTUP_LITE);
        if hr.unwrap_or(E_FAIL).is_err() {
            return false; // Windows "N" editions without the Media Feature Pack
        }
        st().media_ready = true;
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
    let mut revealed = false;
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
                revealed |= play;
            }
        }
    }
    let front = GetForegroundWindow();
    let looking = class_is(front, "Progman") || class_is(front, "WorkerW");
    if looking != s.looking {
        s.looking = looking;
        s.motion.look(looking);
        s.awake |= looking;
    }
    if revealed {
        s.motion.look(true); // the desktop just came into view
        s.awake = true;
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
    let s = String::from_utf16_lossy(&path[..path.len() - 1]);
    let ext = s.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    if VIDEO.contains(&ext.as_str()) {
        st().path = path.clone();
        st().paused = false;
        if start_live() {
            restore_previous();
            reg_set_string(KEY, w!("Video"), &path);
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
        } else {
            alert(w!("Windows could not set this image as the wallpaper."));
        }
    } else {
        alert(w!("This file type is not supported."));
    }
}

unsafe fn choose() {
    let mut filter = String::from("Videos and images\0");
    for e in VIDEO.iter().chain(IMAGE) {
        filter.push_str(&format!("*.{e};"));
    }
    filter.push_str("\0\0");
    let filter = wide(&filter);
    let mut file = alloc::vec![0u16; 32768];
    let mut o: OPENFILENAMEW = zeroed();
    o.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    o.hwndOwner = st().main;
    o.lpstrFilter = PCWSTR(filter.as_ptr());
    o.lpstrFile = PWSTR(file.as_mut_ptr());
    o.nMaxFile = file.len() as u32;
    o.Flags = OFN_FILEMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR | OFN_EXPLORER;
    let ok = late!("comdlg32.dll", "GetOpenFileNameW", fn(*mut OPENFILENAMEW) -> BOOL, &mut o);
    if ok.is_some_and(|b| b.as_bool()) {
        let n = file.iter().position(|&c| c == 0).unwrap_or(0);
        apply(file[..=n].to_vec());
    }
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
    let _ = AppendMenuW(menu, check(reg_flag(w!("Battery"))), 4, w!("Pause on battery"));
    let _ = AppendMenuW(menu, check(is_autostart()), 5, w!("Start with Windows"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(menu, MF_STRING, 6, w!("Quit Wisp"));
    let mut p = POINT::default();
    let _ = GetCursorPos(&mut p);
    let _ = SetForegroundWindow(st().main); // so that clicking elsewhere closes the menu
    let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, None, st().main, None);
    let _ = DestroyMenu(menu);
    match cmd.0 {
        1 => choose(),
        2 => {
            st().paused = !st().paused;
            sync();
        }
        3 => {
            remove_live();
            restore_previous();
        }
        4 => {
            let v = !reg_flag(w!("Battery")) as u32;
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, KEY, w!("Battery"), REG_DWORD.0, Some(addr_of!(v) as _), 4);
            sync();
        }
        5 => toggle_autostart(),
        6 => {
            let _ = DestroyWindow(st().main);
        }
        id => {
            if let Some(scene) = (id as usize).checked_sub(MENU_ART).and_then(|i| art::SCENES.get(i)) {
                pick_art(scene);
            }
        }
    }
}

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => sync(),
        WM_STILL => show_still(),
        WM_TRAY if matches!(lp.0 as u32, WM_RBUTTONUP | WM_LBUTTONUP) => show_menu(),
        WM_ENGINE => {
            let (generation, index) = (lp.0 as usize >> 8, lp.0 as usize & 0xFF);
            if generation != st().generation {
                return LRESULT(0);
            }
            if MF_MEDIA_ENGINE_EVENT(wp.0 as i32) == MF_MEDIA_ENGINE_EVENT_ERROR {
                remove_live();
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
    }
}

unsafe extern "system" fn art_timer(hwnd: HWND, _: u32, id: usize, _: u32) {
    let _ = KillTimer(Some(hwnd), id);
    update_still();
    if st().screens.iter().any(|sc| sc.playing) {
        st().awake = true; // fade to the new colours
        animate();
    } else {
        draw_art(true);
    }
}

unsafe extern "system" fn video_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, wp, lp)
}

unsafe fn run() {
    let mutex = CreateMutexW(None, true, w!("Local\\WispSingleInstance"));
    if mutex.is_err() || GetLastError() == ERROR_ALREADY_EXISTS {
        return;
    }
    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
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

    st().taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
    // A hidden top-level window (not message-only) still receives system broadcasts.
    let Ok(main) = CreateWindowExW(WS_EX_TOOLWINDOW, NAME, NAME, WS_POPUP, 0, 0, 0, 0, None, None, Some(instance), None) else {
        return;
    };
    st().main = main;
    tray(NIM_ADD);
    let _ = WTSRegisterSessionNotification(main, NOTIFY_FOR_THIS_SESSION);
    let _ = RegisterPowerSettingNotification(HANDLE(main.0), &DISPLAY_STATE, DEVICE_NOTIFY_WINDOW_HANDLE);

    let mut argc = 0;
    let argv = CommandLineToArgvW(GetCommandLineW(), &mut argc);
    let arg = if argc > 1 && !argv.is_null() { (*argv.add(1)).as_wide().to_vec() } else { Vec::new() };
    if !arg.is_empty() {
        let mut full = alloc::vec![0u16; 32768];
        let arg: Vec<u16> = arg.into_iter().chain(Some(0)).collect();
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
    }

    let mut m = MSG::default();
    while GetMessageW(&mut m, None, 0, 0).0 > 0 {
        let _ = TranslateMessage(&m);
        DispatchMessageW(&m);
    }
}

#[no_mangle]
unsafe extern "system" fn start() -> ! {
    run();
    ExitProcess(0)
}
