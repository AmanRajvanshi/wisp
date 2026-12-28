//! macOS backend.
//!
//! Video:  one hardware-decoded AVPlayer shared by a desktop-level window per screen.
//!         A frame of it becomes the system wallpaper, which is what the lock screen shows.
//! Static: handed to the system wallpaper, so it costs nothing while displayed.
//! Built-in: drawn by the GPU a few times a second, over a matching still image.
//! The only timer runs while a built-in wallpaper is visible; everything else reacts to notifications.
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, AnyThread, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::*;
use objc2_av_foundation::*;
use objc2_core_media::{kCMTimeZero, CMTime, CMTimeRange};
use objc2_foundation::*;
use objc2_metal::*;
use objc2_quartz_core::{CADisplayLink, CAFrameRateRange, CALayer, CAMetalDrawable, CAMetalLayer};

use crate::art;

/// Static NSString from a literal.
macro_rules! ns {
    ($s:literal) => {
        objc2_foundation::ns_string!($s)
    };
}

const VIDEO: &[&str] = &["mp4", "mov", "m4v"];
const IMAGE: &[&str] = &["jpg", "jpeg", "png", "heic", "tif", "tiff", "bmp", "gif", "webp"];
const DESKTOP_LEVEL: isize = i32::MIN as isize + 25; // kCGDesktopWindowLevel: above the wallpaper, below icons

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOPSGetTimeRemainingEstimate() -> f64;
    fn IOPSNotificationCreateRunLoopSource(cb: extern "C" fn(*mut c_void), ctx: *mut c_void) -> *mut c_void;
}
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRunLoopGetMain() -> *mut c_void;
    fn CFRunLoopAddSource(rl: *mut c_void, src: *mut c_void, mode: *const c_void);
    static kCFRunLoopCommonModes: *const c_void;
}

fn on_battery() -> bool {
    unsafe { IOPSGetTimeRemainingEstimate() != -2.0 } // -2 = unlimited, i.e. plugged in
}

extern "C" fn power_changed(ctx: *mut c_void) {
    unsafe { &*(ctx as *const App) }.sync();
}

enum Source {
    Video { player: Retained<AVQueuePlayer>, looper: Retained<AVPlayerLooper> },
    Art(Painter),
}

struct Live {
    source: Source,
    windows: Vec<Retained<NSWindow>>,
}

impl Drop for Live {
    fn drop(&mut self) {
        if let Source::Video { player, looper } = &self.source {
            unsafe {
                looper.disableLooping();
                player.pause();
                player.removeAllItems();
            }
        }
        for w in &self.windows {
            w.close();
        }
    }
}

/// Draws built-in wallpapers with Metal.
struct Painter {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    pipeline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    layers: Vec<Retained<CAMetalLayer>>,
}

const METAL: &str = "#include <metal_stdlib>
using namespace metal;
struct Frame { float4 size; float4 back[3]; float4 shapes[32]; };
#define ARGS , constant Frame &f
#define U(field) f.field
#define FRAC fract
#define lerp mix
";
const METAL_MAIN: &str = "
struct Point { float4 pos [[position]]; float4 lines; };
vertex Point corner(uint i [[vertex_id]], constant Frame &f [[buffer(0)]]) {
    float x = float(i / 2) / COLUMNS;
    Point p;
    p.pos = float4(x * 2 - 1, i % 2 ? 1 : -1, 0, 1);
    p.lines = waves((x - 0.5) * f.size.x / f.size.y, f);
    return p;
}
fragment float4 pixel(Point p [[stage_in]], constant Frame &f [[buffer(0)]]) { return float4(shade(p.pos.xy, p.lines, f), 1); }
";

impl Painter {
    /// None on the few old Macs without Metal; they keep the still image.
    fn new(scene: &art::Scene) -> Option<Self> {
        let all = MTLCopyAllDevices();
        // Never wake a power-hungry second GPU for a wallpaper.
        let device = all.iter().find(|d| d.isLowPower()).or_else(|| MTLCreateSystemDefaultDevice())?;
        let source = NSString::from_str(&art::shader(scene, METAL, METAL_MAIN));
        let library = device
            .newLibraryWithSource_options_error(&source, None)
            .map_err(|e| eprintln!("wisp: {e}"))
            .ok()?;
        let desc = MTLRenderPipelineDescriptor::new();
        desc.setVertexFunction(library.newFunctionWithName(ns!("corner")).as_deref());
        desc.setFragmentFunction(library.newFunctionWithName(ns!("pixel")).as_deref());
        unsafe { desc.colorAttachments().objectAtIndexedSubscript(0) }.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        let pipeline = device.newRenderPipelineStateWithDescriptor_error(&desc).ok()?;
        Some(Self { queue: device.newCommandQueue()?, device, pipeline, layers: Vec::new() })
    }

    fn add_layer(&mut self, screen: &NSScreen) -> Retained<CALayer> {
        let layer = CAMetalLayer::new();
        layer.setDevice(Some(&self.device));
        layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        layer.setFramebufferOnly(true);
        layer.setMaximumDrawableCount(2);
        let scale = screen.backingScaleFactor();
        let size = screen.frame().size;
        layer.setDrawableSize(NSSize::new(size.width * scale, size.height * scale));
        self.layers.push(layer.clone());
        layer.into_super()
    }

    fn draw(&self, scene: &art::Scene, dark: f32, t: f64) {
        for layer in &self.layers {
            let size = layer.drawableSize();
            let frame = art::frame(scene, dark, t, size.width as usize, size.height as usize);
            let Some(drawable) = layer.nextDrawable() else { continue };
            let pass = MTLRenderPassDescriptor::new();
            let target = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
            target.setTexture(Some(&drawable.texture()));
            target.setLoadAction(MTLLoadAction::DontCare);
            target.setStoreAction(MTLStoreAction::Store);
            let Some(commands) = self.queue.commandBuffer() else { continue };
            let Some(encoder) = commands.renderCommandEncoderWithDescriptor(&pass) else { continue };
            encoder.setRenderPipelineState(&self.pipeline);
            unsafe {
                let bytes = std::ptr::NonNull::from(&frame).cast();
                encoder.setVertexBytes_length_atIndex(bytes, size_of::<art::Frame>(), 0);
                encoder.setFragmentBytes_length_atIndex(bytes, size_of::<art::Frame>(), 0);
                encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::TriangleStrip, 0, art::COLUMNS as usize * 2 + 2);
            }
            encoder.endEncoding();
            commands.presentDrawable(ProtocolObject::from_ref(&*drawable));
            commands.commit();
        }
    }
}

/// Calls `tick:` for every frame until dropped.
enum Ticker {
    Link(Retained<CADisplayLink>),
    Timer(Retained<NSTimer>),
}

impl Drop for Ticker {
    fn drop(&mut self) {
        match self {
            Self::Link(l) => l.invalidate(),
            Self::Timer(t) => t.invalidate(),
        }
    }
}

struct Ivars {
    ticker: RefCell<Option<Ticker>>, // present only while something moves
    last_frame: Cell<Option<Instant>>,
    motion: RefCell<art::Motion>,
    live: RefCell<Option<Live>>,
    paused: Cell<bool>,
    asleep: Cell<bool>,
    playing: Cell<bool>,
    status: RefCell<Option<Retained<NSStatusItem>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "WispApp"]
    #[ivars = Ivars]
    struct App;

    unsafe impl NSObjectProtocol for App {}

    impl App {
        #[unsafe(method(choose:))]
        fn choose(&self, _: Option<&AnyObject>) {
            let mtm = self.mtm();
            NSApplication::sharedApplication(mtm).activate_compat();
            let panel = NSOpenPanel::openPanel(mtm);
            let types: Vec<_> = VIDEO.iter().chain(IMAGE).map(|s| NSString::from_str(s)).collect();
            #[allow(deprecated)]
            panel.setAllowedFileTypes(Some(&NSArray::from_retained_slice(&types)));
            if panel.runModal() == NSModalResponseOK {
                if let Some(path) = panel.URL().and_then(|u| u.path()) {
                    self.apply(&path.to_string());
                }
            }
        }

        #[unsafe(method(pick:))]
        fn pick(&self, item: &NSMenuItem) {
            let Some(scene) = art::SCENES.get(item.tag() as usize) else { return };
            self.save_previous();
            unsafe { defaults().setObject_forKey(Some(&NSString::from_str(scene.name)), ns!("art")) };
            self.remove_live();
            self.ivars().paused.set(false);
            self.start_art(); // first, so the choice shows at once
            self.update_still();
        }

        // Light/dark mode changed, or a Space (which has its own wallpaper) came into view.
        #[unsafe(method(refreshArt:))]
        fn refresh_art(&self, _: &NSNotification) {
            self.update_still();
            if self.ivars().playing.get() {
                self.wake();
            } else {
                self.draw_now();
            }
        }

        /// The still image has been drawn, or could not be.
        #[unsafe(method(stillReady:))]
        fn still_ready(&self, error: Option<&NSString>) {
            if let Some(e) = error {
                eprintln!("wisp: still image: {e}");
                self.put_back(); // rather than keep the picture of an earlier choice
            } else if self.show_still().is_err() {
                eprintln!("wisp: macOS refused the still image");
            }
        }

        #[unsafe(method(appActivated:))]
        fn app_activated(&self, _: &NSNotification) {
            self.look();
        }

        #[unsafe(method(tick:))]
        fn tick(&self, _: &AnyObject) {
            if !self.draw_frame() {
                self.ivars().ticker.take();
            }
        }

        #[unsafe(method(togglePause:))]
        fn toggle_pause(&self, _: Option<&AnyObject>) {
            self.ivars().paused.set(!self.ivars().paused.get());
            self.sync();
        }

        #[unsafe(method(toggleBattery:))]
        fn toggle_battery(&self, _: Option<&AnyObject>) {
            let d = defaults();
            d.setBool_forKey(!d.boolForKey(ns!("battery")), ns!("battery"));
            self.sync();
        }

        #[unsafe(method(toggleLogin:))]
        fn toggle_login(&self, _: Option<&AnyObject>) {
            if let Err(e) = set_login(!login_plist().exists()) {
                self.alert(&format!("Could not change the login setting: {e}"));
            }
        }

        #[unsafe(method(stop:))]
        fn stop(&self, _: Option<&AnyObject>) {
            defaults().removeObjectForKey(ns!("art"));
            self.remove_live();
            self.put_back();
        }

        // Refresh titles and check marks only when the menu is about to open.
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            let live = self.ivars().live.borrow().is_some();
            let art = current_art().map(|s| s.name);
            for item in menu.itemArray().iter() {
                let action = item.action();
                if let Some(gallery) = item.submenu() {
                    // Mark the group that holds the current wallpaper.
                    let has = |i: Retained<NSMenuItem>| art.is_some() && art::SCENES.get(i.tag() as usize).map(|s| s.name) == art;
                    item.setState(gallery.itemArray().iter().any(has) as isize);
                } else if action == Some(sel!(togglePause:)) {
                    item.setTitle(if self.ivars().paused.get() { ns!("Resume") } else { ns!("Pause") });
                    item.setEnabled(live);
                } else if action == Some(sel!(stop:)) {
                    item.setEnabled(live || art.is_some());
                } else if action == Some(sel!(pick:)) {
                    let name = art::SCENES.get(item.tag() as usize).map(|s| s.name);
                    item.setState((name == art) as isize);
                } else if action == Some(sel!(toggleBattery:)) {
                    item.setState(defaults().boolForKey(ns!("battery")) as isize);
                } else if action == Some(sel!(toggleLogin:)) {
                    item.setState(login_plist().exists() as isize);
                }
            }
        }

        #[unsafe(method(occlusionChanged:))]
        fn occlusion_changed(&self, _: &NSNotification) {
            self.sync();
        }

        #[unsafe(method(screensSlept:))]
        fn screens_slept(&self, _: &NSNotification) {
            self.ivars().asleep.set(true);
            self.sync();
        }

        #[unsafe(method(screensWoke:))]
        fn screens_woke(&self, _: &NSNotification) {
            self.ivars().asleep.set(false);
            self.sync();
        }

        #[unsafe(method(screensChanged:))]
        fn screens_changed(&self, _: &NSNotification) {
            if let Some(live) = self.ivars().live.borrow_mut().as_mut() {
                for w in live.windows.drain(..) {
                    w.close();
                }
                live.windows = make_windows(&mut live.source, self.mtm());
            }
            self.sync();
            self.update_still();
            self.draw_now();
        }
    }
);


trait ActivateCompat {
    fn activate_compat(&self);
}
impl ActivateCompat for NSApplication {
    fn activate_compat(&self) {
        #[allow(deprecated)]
        self.activateIgnoringOtherApps(true);
    }
}

fn defaults() -> Retained<NSUserDefaults> {
    NSUserDefaults::standardUserDefaults()
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

fn current_art() -> Option<&'static art::Scene> {
    let name = defaults().stringForKey(ns!("art"))?.to_string();
    art::SCENES.iter().find(|s| s.name == name)
}

fn current_video() -> Option<PathBuf> {
    defaults().stringForKey(ns!("video")).map(|s| PathBuf::from(s.to_string()))
}

fn is_dark() -> bool {
    defaults().stringForKey(ns!("AppleInterfaceStyle")).is_some_and(|s| s.to_string() == "Dark")
}

fn wallpaper_of(screen: &NSScreen) -> Option<PathBuf> {
    let url = NSWorkspace::sharedWorkspace().desktopImageURLForScreen(screen)?;
    Some(PathBuf::from(url.path()?.to_string()))
}

fn art_dir() -> PathBuf {
    home().join("Library/Application Support/Wisp")
}

/// Whether a file in `art_dir` is a picture Wisp made.
fn is_still(name: &str) -> bool {
    name.starts_with("video-") && name.ends_with(".jpg")
        || name.ends_with(".bmp") && art::SCENES.iter().any(|s| name.starts_with(&format!("{}-v", s.name)))
}

/// The picture standing in for a moving wallpaper wherever only the system one shows.
enum Still {
    Art { scene: &'static str, dark: bool, w: usize, h: usize },
    Video(PathBuf),
}

impl Still {
    /// Pictures with the same prefix may stay on disk together.
    fn name(&self) -> std::io::Result<(String, &'static str)> {
        Ok(match self {
            Self::Art { scene, dark, w, h } => {
                (format!("{scene}-v{}-{w}x{h}-", art::VERSION), if *dark { "dark.bmp" } else { "light.bmp" })
            }
            Self::Video(path) => {
                use std::hash::{Hash, Hasher};
                let mut id = std::hash::DefaultHasher::new();
                // With the date, so an edited or replaced file gets a new picture.
                (path, std::fs::metadata(path)?.modified()?).hash(&mut id);
                (format!("video-{:016x}", id.finish()), ".jpg")
            }
        })
    }

    fn file(&self) -> std::io::Result<PathBuf> {
        self.name().map(|(prefix, suffix)| art_dir().join(prefix + suffix))
    }

    fn is_current(&self) -> bool {
        match self {
            Self::Art { scene, .. } => current_art().is_some_and(|s| s.name == *scene),
            Self::Video(path) => current_art().is_none() && current_video().as_ref() == Some(path),
        }
    }

    /// Makes the image file unless it exists. Only the current choice stays on disk.
    fn make(&self) -> std::io::Result<()> {
        static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = ONE_AT_A_TIME.lock();
        let (dir, (prefix, _), file) = (art_dir(), self.name()?, self.file()?);
        if file.exists() || !self.is_current() {
            return Ok(());
        }
        std::fs::create_dir_all(&dir)?;
        let part = dir.join("drawing.part");
        match self {
            Self::Art { scene, dark, w, h } => {
                let Some(scene) = art::SCENES.iter().find(|s| s.name == *scene) else { return Ok(()) };
                let mut out = std::fs::File::create(&part)?;
                let mut result = Ok(());
                art::draw(scene, *dark, 0.0, *w, *h, &mut |row| {
                    result = out.write_all(row);
                    result.is_ok()
                });
                result?;
            }
            Self::Video(path) => std::fs::write(&part, video_frame(path)?)?,
        }
        if !self.is_current() {
            return std::fs::remove_file(&part);
        }
        std::fs::rename(&part, &file)?;
        for old in std::fs::read_dir(&dir)?.flatten() {
            let name = old.file_name().to_string_lossy().into_owned();
            if is_still(&name) && !name.starts_with(&prefix) {
                let _ = std::fs::remove_file(old.path());
            }
        }
        Ok(())
    }
}

/// A JPEG of the video about one second in, because the first frame is often black.
fn video_frame(path: &Path) -> std::io::Result<Vec<u8>> {
    let failed = |e: Retained<NSError>| std::io::Error::other(e.to_string());
    unsafe {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        let asset = AVURLAsset::URLAssetWithURL_options(&url, None);
        #[allow(deprecated)]
        let length = asset.duration().seconds();
        let at = if length.is_finite() { (length / 2.0).min(1.0) } else { 0.0 };
        let maker = AVAssetImageGenerator::assetImageGeneratorWithAsset(&asset);
        maker.setAppliesPreferredTrackTransform(true);
        #[allow(deprecated)]
        let image = maker.copyCGImageAtTime_actualTime_error(CMTime::with_seconds(at, 600), std::ptr::null_mut()).map_err(failed)?;
        let bitmap = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), &image);
        let quality = NSNumber::new_f64(0.9);
        let options = NSDictionary::from_slices(&[NSImageCompressionFactor], &[quality.as_ref() as &AnyObject]);
        let data = bitmap.representationUsingType_properties(NSBitmapImageFileType::JPEG, &options);
        data.map(|d| d.to_vec()).ok_or_else(|| std::io::Error::other("could not encode the frame"))
    }
}

fn login_plist() -> PathBuf {
    home().join("Library/LaunchAgents/app.wisp.plist")
}

fn set_login(on: bool) -> std::io::Result<()> {
    let plist = login_plist();
    if !on {
        return std::fs::remove_file(plist);
    }
    let exe = std::env::current_exe()?.display().to_string();
    let exe = exe.replace('&', "&amp;").replace('<', "&lt;");
    std::fs::create_dir_all(plist.parent().unwrap())?;
    std::fs::write(
        plist,
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
             <key>Label</key><string>app.wisp</string>\
             <key>ProgramArguments</key><array><string>{exe}</string></array>\
             <key>RunAtLoad</key><true/></dict></plist>\n"
        ),
    )
}

fn make_windows(source: &mut Source, mtm: MainThreadMarker) -> Vec<Retained<NSWindow>> {
    if let Source::Art(painter) = source {
        painter.layers.clear();
    }
    NSScreen::screens(mtm)
        .iter()
        .map(|screen| unsafe {
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                screen.frame(),
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            window.setLevel(DESKTOP_LEVEL);
            window.setCollectionBehavior(
                NSWindowCollectionBehavior::CanJoinAllSpaces
                    | NSWindowCollectionBehavior::Stationary
                    | NSWindowCollectionBehavior::IgnoresCycle,
            );
            window.setIgnoresMouseEvents(true);
            window.setHasShadow(false);
            window.setBackgroundColor(Some(&NSColor::blackColor()));
            let layer: Retained<CALayer> = match source {
                Source::Video { player, .. } => {
                    let layer = AVPlayerLayer::playerLayerWithPlayer(Some(player));
                    if let Some(gravity) = AVLayerVideoGravityResizeAspectFill {
                        layer.setVideoGravity(gravity);
                    }
                    layer.into_super()
                }
                Source::Art(painter) => painter.add_layer(&screen),
            };
            let view = window.contentView().unwrap();
            view.setLayer(Some(&layer)); // layer-hosting: no extra backing store
            view.setWantsLayer(true);
            window.orderFrontRegardless();
            window
        })
        .collect()
}

fn make_live(path: &str, mtm: MainThreadMarker) -> Option<Live> {
    unsafe {
        let url = NSURL::fileURLWithPath(&NSString::from_str(path));
        let asset = AVURLAsset::URLAssetWithURL_options(&url, None);
        #[allow(deprecated)]
        let track = asset.tracksWithMediaType(AVMediaTypeVideo?).firstObject()?;
        // Copy just the video track so no audio pipeline is ever created.
        let comp = AVMutableComposition::composition();
        let out = comp.addMutableTrackWithMediaType_preferredTrackID(AVMediaTypeVideo?, 0)?;
        #[allow(deprecated)]
        let range: CMTimeRange = track.timeRange();
        out.insertTimeRange_ofTrack_atTime_error(range, &track, kCMTimeZero).ok()?;
        #[allow(deprecated)]
        out.setPreferredTransform(track.preferredTransform());

        let item = AVPlayerItem::playerItemWithAsset(&comp, mtm);
        let player = AVQueuePlayer::queuePlayerWithItems(&NSArray::new(), mtm);
        player.setMuted(true);
        let _: () = msg_send![&player, setPreventsDisplaySleepDuringVideoPlayback: false];
        let looper = AVPlayerLooper::playerLooperWithPlayer_templateItem(&player, &item);
        let mut source = Source::Video { player, looper };
        let windows = make_windows(&mut source, mtm);
        Some(Live { source, windows })
    }
}

impl App {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            ticker: RefCell::default(),
            last_frame: Cell::new(None),
            motion: RefCell::new(art::Motion::NEW),
            live: RefCell::default(),
            paused: Cell::new(false),
            asleep: Cell::new(false),
            playing: Cell::new(false),
            status: RefCell::default(),
        });
        unsafe { msg_send![super(this), init] }
    }

    fn alert(&self, text: &str) {
        let mtm = self.mtm();
        NSApplication::sharedApplication(mtm).activate_compat();
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str(text));
        alert.runModal();
    }

    /// Starts moving the chosen built-in wallpaper, if there is one.
    fn start_art(&self) {
        let Some(scene) = current_art() else { return };
        let Some(painter) = Painter::new(scene) else { return };
        let mut source = Source::Art(painter);
        let windows = make_windows(&mut source, self.mtm());
        self.set_live(Some(Live { source, windows }));
        self.draw_now();
        self.ivars().motion.borrow_mut().look(true); // show off the new choice
        if self.ivars().playing.get() {
            self.wake();
        }
    }

    /// Finder in front means the desktop is what the user is looking at.
    fn look(&self) {
        let front = NSWorkspace::sharedWorkspace().frontmostApplication().and_then(|a| a.bundleIdentifier());
        let looking = front.is_some_and(|id| id.to_string() == "com.apple.finder");
        self.ivars().motion.borrow_mut().look(looking);
        if looking && self.ivars().playing.get() {
            self.wake();
        }
    }

    /// Starts drawing frames; `tick:` stops again once nothing moves.
    fn wake(&self) {
        if self.ivars().ticker.borrow().is_some() {
            return;
        }
        self.ivars().last_frame.set(None);
        let run_loop = NSRunLoop::mainRunLoop();
        let ticker = match NSScreen::mainScreen(self.mtm()) {
            // In step with the screen, so frames are evenly spaced.
            Some(screen) if objc2::available!(macos = 14.0) => unsafe {
                let link: Retained<CADisplayLink> = msg_send![&screen, displayLinkWithTarget: self, selector: sel!(tick:)];
                let fps = art::FPS as f32;
                link.setPreferredFrameRateRange(CAFrameRateRange { minimum: fps, maximum: fps, preferred: fps });
                link.addToRunLoop_forMode(&run_loop, NSRunLoopCommonModes);
                Ticker::Link(link)
            },
            _ => unsafe {
                let timer = NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(1.0 / art::FPS, self, sel!(tick:), None, true);
                run_loop.addTimer_forMode(&timer, NSRunLoopCommonModes);
                Ticker::Timer(timer)
            },
        };
        *self.ivars().ticker.borrow_mut() = Some(ticker);
    }

    /// Redraws in the current mode's colours without fading or moving on.
    fn draw_now(&self) {
        self.ivars().motion.borrow_mut().dark = is_dark() as u8 as f32;
        self.ivars().last_frame.set(None);
        self.draw_frame();
    }

    /// Returns whether another frame is needed.
    fn draw_frame(&self) -> bool {
        let iv = self.ivars();
        let Ok(live) = iv.live.try_borrow() else { return true };
        let Some(Live { source: Source::Art(painter), .. }) = live.as_ref() else { return false };
        let Some(scene) = current_art() else { return false };
        let now = Instant::now();
        let dt = iv.last_frame.replace(Some(now)).map_or(0.0, |l| (now - l).as_secs_f64());
        // Count in whole screen refreshes: when this code runs varies, when the frame shows does not.
        let dt = (dt * 60.0).round() / 60.0;
        let mut motion = iv.motion.borrow_mut();
        let more = motion.step(dt, is_dark());
        painter.draw(scene, motion.dark, motion.clock);
        more
    }

    fn set_live(&self, live: Option<Live>) {
        self.ivars().ticker.take();
        self.ivars().playing.set(false);
        *self.ivars().live.borrow_mut() = live;
        self.sync();
    }

    fn remove_live(&self) {
        defaults().removeObjectForKey(ns!("video"));
        self.set_live(None);
    }

    /// Pixels of the largest screen.
    fn still_size(&self) -> Option<(usize, usize)> {
         NSScreen::screens(self.mtm())
            .iter()
            .map(|s| {
                let (f, k) = (s.frame().size, s.backingScaleFactor());
                ((f.width * k) as usize, (f.height * k) as usize)
            })
            .max_by_key(|(w, h)| w * h)
    }

    /// The still image that belongs to the current choice; none for a plain image.
    fn wanted_still(&self) -> Option<Still> {
        if let Some(scene) = current_art() {
            let (w, h) = self.still_size()?;
            return Some(Still::Art { scene: scene.name, dark: is_dark(), w, h });
        }
        current_video().map(Still::Video)
    }

    /// Makes the still image if needed, on another thread because it takes a moment, then shows it.
    fn update_still(&self) {
        let Some(still) = self.wanted_still() else { return self.put_back() };
        let me = self as *const Self as usize; // the app object lives until the process exits
        std::thread::spawn(move || {
            let error = objc2::rc::autoreleasepool(|_| still.make()).err().map(|e| NSString::from_str(&e.to_string()));
            unsafe {
                let me = &*(me as *const AnyObject);
                let _: () = msg_send![me, performSelectorOnMainThread: sel!(stillReady:), withObject: error.as_deref(), waitUntilDone: false];
            }
        });
    }

    /// Puts the still image of the current choice on every screen that lacks it, if it is made.
    fn show_still(&self) -> Result<(), Retained<NSError>> {
        match self.wanted_still().and_then(|s| s.file().ok()) {
            Some(file) if file.exists() => self.set_wallpaper(&file, |_| true),
            _ => Ok(()), // another choice was made meanwhile; its own image is on the way
        }
    }

    /// Sets the wallpaper of the screens whose present one passes `replace`.
    fn set_wallpaper(&self, file: &Path, replace: impl Fn(&Path) -> bool) -> Result<(), Retained<NSError>> {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&file.to_string_lossy()));
        let ws = NSWorkspace::sharedWorkspace();
        // Fill the screen with a video's frame, as the video itself does.
        let options = if file.extension().is_some_and(|e| e == "jpg") && file.starts_with(art_dir()) {
            let fill = NSNumber::new_usize(NSImageScaling::ScaleProportionallyUpOrDown.0);
            let clip = NSNumber::new_bool(true);
            unsafe {
                NSDictionary::from_slices(
                    &[NSWorkspaceDesktopImageScalingKey, NSWorkspaceDesktopImageAllowClippingKey],
                    &[fill.as_ref() as &AnyObject, clip.as_ref()],
                )
            }
        } else {
            NSDictionary::new()
        };
        for screen in NSScreen::screens(self.mtm()).iter() {
            let now = wallpaper_of(&screen);
            if now.as_deref() == Some(file) || !replace(now.as_deref().unwrap_or(Path::new(""))) {
                continue;
            }
            unsafe { ws.setDesktopImageURL_forScreen_options_error(&url, &screen, &options) }?;
        }
        Ok(())
    }

    /// Remembers the user's own wallpaper before covering it.
    fn save_previous(&self) {
        let Some(now) = NSScreen::mainScreen(self.mtm()).and_then(|s| wallpaper_of(&s)) else { return };
        if !now.starts_with(art_dir()) {
            unsafe { defaults().setObject_forKey(Some(&NSString::from_str(&now.to_string_lossy())), ns!("previous")) };
        }
    }

    /// Replaces Wisp's own still images, and only those, with the wallpaper from before them.
    /// Each Space has its own wallpaper, so this also runs when another one comes into view.
    fn put_back(&self) {
        let Some(old) = defaults().stringForKey(ns!("previous")).map(|s| PathBuf::from(s.to_string())) else { return };
        if old.exists() {
            let _ = self.set_wallpaper(&old, |now| now.starts_with(art_dir()));
        }
    }

    fn apply(&self, path: &str) {
        let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        if VIDEO.contains(&ext.as_str()) {
            match make_live(path, self.mtm()) {
                Some(live) => {
                    self.save_previous();
                    defaults().removeObjectForKey(ns!("art"));
                    unsafe { defaults().setObject_forKey(Some(&NSString::from_str(path)), ns!("video")) };
                    self.ivars().paused.set(false);
                    self.set_live(Some(live));
                    self.update_still();
                }
                None => self.alert("macOS cannot play this video. Try an H.264 or HEVC .mp4 or .mov file."),
            }
        } else if IMAGE.contains(&ext.as_str()) {
            if self.set_wallpaper(Path::new(path), |_| true).is_err() {
                return self.alert("macOS could not set this image as the wallpaper.");
            }
            self.save_previous(); // for other Spaces that still show Wisp's picture
            defaults().removeObjectForKey(ns!("art"));
            self.remove_live();
        } else {
            self.alert("This file type is not supported.");
        }
    }

    /// Play only while somebody can actually see the wallpaper.
    fn sync(&self) {
        let iv = self.ivars();
        // Closing or opening windows can call back in here while `live` is being replaced.
        let Ok(live) = iv.live.try_borrow() else { return };
        let Some(live) = live.as_ref() else { return };
        let visible = live.windows.iter().any(|w| w.occlusionState().contains(NSWindowOcclusionState::Visible));
        let play = visible
            && !iv.paused.get()
            && !iv.asleep.get()
            && !(defaults().boolForKey(ns!("battery")) && on_battery());
        if iv.playing.replace(play) != play {
            match &live.source {
                Source::Video { player, .. } => unsafe { if play { player.play() } else { player.pause() } },
                Source::Art(_) => {
                    self.ivars().ticker.take();
                    if play {
                        iv.motion.borrow_mut().look(true); // the desktop just came into view
                        self.wake();
                    }
                }
            }
        }
    }

    fn build_menu(&self) {
        let mtm = self.mtm();
        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        let add = |title: &NSString, action: Sel, target: Option<&AnyObject>| {
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(NSMenuItem::alloc(mtm), title, Some(action), ns!(""))
            };
            unsafe { item.setTarget(target) };
            menu.addItem(&item);
        };
        let me: Option<&AnyObject> = Some(self.as_super().as_super());
        for group in art::GROUPS {
            let gallery = NSMenu::new(mtm);
            gallery.setAutoenablesItems(false);
            for (i, scene) in art::SCENES.iter().enumerate().filter(|(_, s)| s.group == group) {
                let item = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm), &NSString::from_str(scene.name), Some(sel!(pick:)), ns!(""))
                };
                unsafe { item.setTarget(me) };
                item.setTag(i as isize);
                gallery.addItem(&item);
            }
            let _: () = unsafe { msg_send![&gallery, setDelegate: self] };
            let entry = NSMenuItem::new(mtm);
            entry.setTitle(&NSString::from_str(group));
            entry.setSubmenu(Some(&gallery));
            menu.addItem(&entry);
        }
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        add(ns!("Choose File…"), sel!(choose:), me);
        add(ns!("Pause"), sel!(togglePause:), me);
        add(ns!("Remove Wallpaper"), sel!(stop:), me);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        add(ns!("Pause on Battery"), sel!(toggleBattery:), me);
        add(ns!("Start at Login"), sel!(toggleLogin:), me);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        add(ns!("Quit Wisp"), sel!(terminate:), None);
        // Only the optional menuNeedsUpdate: is used, so skip formal protocol conformance.
        let _: () = unsafe { msg_send![&menu, setDelegate: self] };

        let status = NSStatusBar::systemStatusBar().statusItemWithLength(-1.0);
        if let Some(button) = status.button(mtm) {
            // SF Symbols exist from macOS 11; older systems get a text glyph.
            let has_symbols = objc2::available!(macos = 11.0);
            let icon = has_symbols
                .then(|| NSImage::imageWithSystemSymbolName_accessibilityDescription(ns!("wind"), Some(ns!("Wisp"))))
                .flatten();
            match icon {
                Some(i) => button.setImage(Some(&i)),
                None => button.setTitle(ns!("≋")),
            }
        }
        status.setMenu(Some(&menu));
        *self.ivars().status.borrow_mut() = Some(status);
    }

    fn observe(&self) {
        let nc = NSNotificationCenter::defaultCenter();
        let ws = NSWorkspace::sharedWorkspace().notificationCenter();
        unsafe {
            nc.addObserver_selector_name_object(self, sel!(occlusionChanged:), Some(NSWindowDidChangeOcclusionStateNotification), None);
            nc.addObserver_selector_name_object(self, sel!(screensChanged:), Some(NSApplicationDidChangeScreenParametersNotification), None);
            ws.addObserver_selector_name_object(self, sel!(screensSlept:), Some(NSWorkspaceScreensDidSleepNotification), None);
            ws.addObserver_selector_name_object(self, sel!(screensWoke:), Some(NSWorkspaceScreensDidWakeNotification), None);
            ws.addObserver_selector_name_object(self, sel!(refreshArt:), Some(NSWorkspaceActiveSpaceDidChangeNotification), None);
            ws.addObserver_selector_name_object(self, sel!(appActivated:), Some(NSWorkspaceDidActivateApplicationNotification), None);
            // Immediately: by default these wait until the app is active, which a menu bar app rarely is.
            NSDistributedNotificationCenter::defaultCenter().addObserver_selector_name_object_suspensionBehavior(
                self, sel!(refreshArt:), Some(ns!("AppleInterfaceThemeChangedNotification")), None,
                NSNotificationSuspensionBehavior::DeliverImmediately);
            let src = IOPSNotificationCreateRunLoopSource(power_changed, self as *const App as *mut c_void);
            if !src.is_null() {
                CFRunLoopAddSource(CFRunLoopGetMain(), src, kCFRunLoopCommonModes);
            }
        }
    }
}

pub fn run() {
    let mtm = MainThreadMarker::new().unwrap();
    let nsapp = NSApplication::sharedApplication(mtm);
    nsapp.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let app = App::new(mtm); // lives until the process exits
    app.build_menu();
    app.observe();
    match std::env::args().nth(1).filter(|a| !a.starts_with('-')) {
        Some(path) => match std::fs::canonicalize(&path) {
            Ok(p) => app.apply(&p.to_string_lossy()),
            Err(e) => eprintln!("wisp: {path}: {e}"),
        },
        None => {
            app.start_art();
            app.update_still();
            // A saved file that has since been moved is skipped silently.
            if let Some(p) = defaults().stringForKey(ns!("video")).map(|s| s.to_string()) {
                if std::path::Path::new(&p).exists() {
                    app.apply(&p);
                }
            }
        }
    }
    nsapp.run();
}
