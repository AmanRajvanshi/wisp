//! macOS backend.
//!
//! Video:  one hardware-decoded AVPlayer shared by a desktop-level window per screen.
//! Static: handed to the system wallpaper, so it costs nothing while displayed.
//! Built-in: drawn by the GPU a few times a second.
//! Lock screen: always shows the system wallpaper. So that is where its picture goes, or a moving clip
//!         (see aerial.rs), while the windows above cover it on the desktop.
//! The window lists the wallpapers and settings; it is made when opened and freed when closed.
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

#[path = "aerial.rs"]
mod aerial; // after `ns!`, which it uses

const VIDEO: &[&str] = &["mp4", "mov", "m4v"];
const IMAGE: &[&str] = &["jpg", "jpeg", "png", "heic", "tif", "tiff", "bmp", "gif", "webp"];
const BACKGROUND: &str = "--background"; // started at login, so without the window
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
    /// Covers a system wallpaper that is only meant for the lock screen.
    Picture(Retained<NSImage>),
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
            let Some(commands) = self.queue.commandBuffer() else { continue };
            self.paint(&commands, &drawable.texture(), &frame);
            commands.presentDrawable(ProtocolObject::from_ref(&*drawable));
            commands.commit();
        }
    }

    fn paint(&self, commands: &ProtocolObject<dyn MTLCommandBuffer>, texture: &ProtocolObject<dyn MTLTexture>, frame: &art::Frame) {
        let pass = MTLRenderPassDescriptor::new();
        let target = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
        target.setTexture(Some(texture));
        target.setLoadAction(MTLLoadAction::DontCare);
        target.setStoreAction(MTLStoreAction::Store);
        let Some(encoder) = commands.renderCommandEncoderWithDescriptor(&pass) else { return };
        encoder.setRenderPipelineState(&self.pipeline);
        unsafe {
            let bytes = std::ptr::NonNull::from(frame).cast();
            encoder.setVertexBytes_length_atIndex(bytes, size_of::<art::Frame>(), 0);
            encoder.setFragmentBytes_length_atIndex(bytes, size_of::<art::Frame>(), 0);
            encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::TriangleStrip, 0, art::COLUMNS as usize * 2 + 2);
        }
        encoder.endEncoding();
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
    ticker: RefCell<Option<Ticker>>, // present only while a built-in wallpaper plays
    last_frame: Cell<Option<Instant>>,
    motion: RefCell<art::Motion>,
    live: RefCell<Option<Live>>,
    paused: Cell<bool>,
    asleep: Cell<bool>,
    playing: Cell<bool>,
    status: RefCell<Option<Retained<NSStatusItem>>>,
    menu: RefCell<Option<Retained<NSMenu>>>, // of the status item, for right clicks
    ui: RefCell<Option<Ui>>,                 // present only while the window is open
    for_lock: Cell<bool>,                    // the window is choosing for the lock screen
    preparing: Cell<usize>,                  // how many pictures or clips are being made
}

// ---- window ----

const SIDE: f64 = 232.0; // width of the settings
const TILE: f64 = 200.0; // least width; tiles grow to fill the row
const GAP: f64 = 12.0;
const MARGIN: f64 = 20.0; // around the gallery, without the room for a ring

struct Ui {
    window: Retained<NSWindow>,
    target: Retained<NSSegmentedControl>,
    now: Retained<NSTextField>,
    state: Retained<NSTextField>,
    pause: Retained<NSButton>,
    remove: Retained<NSButton>,
    battery: Retained<NSControl>, // a switch, or a check box before macOS 10.15
    login: Retained<NSControl>,
    tiles: Vec<Retained<Tile>>,
}

/// A small picture of a scene, made when it first scrolls into view and again for another mode or size.
struct Preview {
    dark: bool,
    pixels: (usize, usize),
    image: Retained<NSImage>,
}

define_class!(
    /// A button showing one built-in wallpaper; its tag is the index of the scene, its state whether it is in use.
    #[unsafe(super(NSButton))]
    #[thread_kind = MainThreadOnly]
    #[name = "WispTile"]
    #[ivars = RefCell<Option<Preview>>]
    struct Tile;

    impl Tile {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _: NSRect) {
            let Some(scene) = art::SCENES.get(self.tag() as usize) else { return };
            let picture = self.picture_rect();
            let ring = NSRect::new(NSPoint::ZERO, NSSize::new(picture.size.width + 8.0, picture.size.height + 8.0));
            let scale = self.window().map_or(2.0, |w| w.backingScaleFactor());
            let pixels = ((picture.size.width * scale) as usize, (picture.size.height * scale) as usize);
            let dark = is_dark();
            let mut preview = self.ivars().borrow_mut();
            if !preview.as_ref().is_some_and(|p| p.dark == dark && (p.pixels == pixels || self.inLiveResize())) {
                let mut bmp = Vec::new();
                art::draw(scene, dark, 0.0, pixels.0, pixels.1, &mut |row| {
                    bmp.extend_from_slice(row);
                    true
                });
                *preview = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(&bmp)).map(|image| Preview { dark, pixels, image });
            }
            let chosen = self.state() == NSControlStateValueOn;
            if let Some(p) = preview.as_ref() {
                NSGraphicsContext::saveGraphicsState_class();
                rounded(picture, 8.0).addClip();
                p.image.drawInRect(picture);
                if self.isHighlighted() {
                    NSColor::colorWithWhite_alpha(0.0, 0.25).setFill();
                    NSBezierPath::fillRect(picture);
                }
                NSGraphicsContext::restoreGraphicsState_class();
            }
            if chosen {
                accent().setStroke();
                let ring = rounded(NSRect::new(NSPoint::new(1.0, 1.0), NSSize::new(ring.size.width - 2.0, ring.size.height - 2.0)), 11.0);
                ring.setLineWidth(2.0);
                ring.stroke();
            }
            let font = if chosen { NSFont::boldSystemFontOfSize(12.0) } else { NSFont::systemFontOfSize(12.0) };
            let color = if chosen { NSColor::labelColor() } else { NSColor::secondaryLabelColor() };
            let name = NSString::from_str(scene.name);
            unsafe {
                let look = NSDictionary::from_slices(
                    &[NSFontAttributeName, NSForegroundColorAttributeName],
                    &[font.as_ref() as &AnyObject, color.as_ref()],
                );
                name.drawAtPoint_withAttributes(NSPoint::new(4.0, ring.size.height + 2.0), Some(&look));
            }
        }

        #[unsafe(method(drawFocusRingMask))]
        fn draw_focus_ring_mask(&self) {
            rounded(self.picture_rect(), 8.0).fill();
        }

        #[unsafe(method(focusRingMaskBounds))]
        fn focus_ring_mask_bounds(&self) -> NSRect {
            self.picture_rect()
        }
    }
);

impl Tile {
    /// Leaves room for the ring around it and the name below.
    fn picture_rect(&self) -> NSRect {
        let size = self.bounds().size;
        NSRect::new(NSPoint::new(4.0, 4.0), NSSize::new(size.width - 8.0, size.height - 32.0))
    }
}

define_class!(
    /// A flat button. The plain kind is just its title until pressed.
    #[unsafe(super(NSButton))]
    #[thread_kind = MainThreadOnly]
    #[name = "WispButton"]
    #[ivars = bool]
    struct FlatButton;

    impl FlatButton {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _: NSRect) {
            let (all, plain, pressed) = (self.bounds(), *self.ivars(), self.isHighlighted());
            if pressed || !plain {
                NSColor::labelColor().colorWithAlphaComponent(if pressed { 0.18 } else { 0.08 }).setFill();
                rounded(all, 6.0).fill();
            }
            let color = match (self.isEnabled(), plain) {
                (false, _) => NSColor::tertiaryLabelColor(),
                (_, true) => NSColor::secondaryLabelColor(),
                _ => NSColor::labelColor(),
            };
            let font = NSFont::systemFontOfSize(13.0);
            let title = self.title();
            unsafe {
                let look = NSDictionary::from_slices(
                    &[NSFontAttributeName, NSForegroundColorAttributeName],
                    &[font.as_ref() as &AnyObject, color.as_ref()],
                );
                let size = title.sizeWithAttributes(Some(&look));
                let at = NSPoint::new((all.size.width - size.width) / 2.0, ((all.size.height - size.height) / 2.0).round());
                title.drawAtPoint_withAttributes(at, Some(&look));
            }
        }

        #[unsafe(method(drawFocusRingMask))]
        fn draw_focus_ring_mask(&self) {
            rounded(self.bounds(), 6.0).fill();
        }

        #[unsafe(method(focusRingMaskBounds))]
        fn focus_ring_mask_bounds(&self) -> NSRect {
            self.bounds()
        }
    }
);

fn rounded(r: NSRect, radius: f64) -> Retained<NSBezierPath> {
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, radius, radius)
}

fn accent() -> Retained<NSColor> {
    #[allow(deprecated)]
    if objc2::available!(macos = 10.14) { NSColor::controlAccentColor() } else { NSColor::alternateSelectedControlColor() }
}

define_class!(
    /// The scrolling part: a heading and rows of tiles for each group. As wide as the window allows.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "WispGallery"]
    #[ivars = Vec<(Retained<NSTextField>, Vec<Retained<Tile>>)>]
    struct Gallery;

    impl Gallery {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            let room = size.width - 2.0 * MARGIN;
            let columns = ((room + GAP) / (TILE + GAP)).floor().max(1.0);
            let width = ((room + GAP) / columns - GAP).floor();
            let height = ((width - 8.0) * 0.625).floor() + 32.0;
            let mut y = 8.0;
            for (heading, tiles) in self.ivars() {
                heading.setFrameOrigin(NSPoint::new(MARGIN + 2.0, y)); // 2 more inside the label
                y += 30.0;
                for (i, tile) in tiles.iter().enumerate() {
                    let (row, column) = ((i / columns as usize) as f64, (i % columns as usize) as f64);
                    tile.setFrame(NSRect::new(
                        NSPoint::new(MARGIN + column * (width + GAP), y + row * (height + 8.0)),
                        NSSize::new(width, height),
                    ));
                }
                y += tiles.len().div_ceil(columns as usize) as f64 * (height + 8.0) + 10.0;
            }
            let _: () = unsafe { msg_send![super(self), setFrameSize: NSSize::new(size.width, y)] };
        }

        #[unsafe(method(viewDidEndLiveResize))]
        fn resized(&self) {
            let _: () = unsafe { msg_send![super(self), viewDidEndLiveResize] };
            for tile in self.ivars().iter().flat_map(|(_, tiles)| tiles) {
                NSView::setNeedsDisplay(tile, true); // until now the old pictures were stretched
            }
        }
    }
);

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
            if let Some(path) = self.ask_for_file() {
                self.apply(&path);
            }
        }

        /// The window's button, which may be about the lock screen.
        #[unsafe(method(chooseHere:))]
        fn choose_here(&self, _: Option<&AnyObject>) {
            let Some(path) = self.ask_for_file() else { return };
            if self.ivars().for_lock.get() { self.set_lock(Some(&path)) } else { self.apply(&path) }
        }

        #[unsafe(method(pickHere:))]
        fn pick_here(&self, tile: &NSButton) {
            if !self.ivars().for_lock.get() {
                return unsafe { msg_send![self, pick: tile] };
            }
            if let Some(scene) = art::SCENES.get(tile.tag() as usize) {
                self.set_lock(Some(&format!("{ART}{}", scene.name)));
            }
        }

        #[unsafe(method(removeHere:))]
        fn remove_here(&self, _: Option<&AnyObject>) {
            if self.ivars().for_lock.get() { self.set_lock(None) } else { unsafe { msg_send![self, stop: None::<&AnyObject>] } }
        }

        #[unsafe(method(switchTarget:))]
        fn switch_target(&self, sender: &NSSegmentedControl) {
            self.ivars().for_lock.set(sender.selectedSegment() == 1);
            self.refresh_window();
        }

        #[unsafe(method(pick:))]
        fn pick(&self, sender: &AnyObject) {
            let tag: isize = unsafe { msg_send![sender, tag] }; // a menu item or a tile
            let Some(scene) = art::SCENES.get(tag as usize) else { return };
            self.save_previous();
            unsafe { defaults().setObject_forKey(Some(&NSString::from_str(scene.name)), ns!("art")) };
            self.remove_live();
            self.ivars().paused.set(false);
            self.start_art(); // first, so the choice shows at once
            self.update_still();
            self.refresh_window();
        }

        // Each Space has its own wallpaper. With Aerials, all of them were set at once.
        #[unsafe(method(spaceChanged:))]
        fn space_changed(&self, _: &NSNotification) {
            if !aerial::supported() {
                self.update_still();
            }
        }

        // Light/dark mode changed.
        #[unsafe(method(refreshArt:))]
        fn refresh_art(&self, _: &NSNotification) {
            self.update_still();
            self.refresh_window();
            if !self.ivars().playing.get() {
                self.draw_now(); // otherwise the next frames fade to the new colours
            }
        }

        /// The still image has been drawn, or could not be.
        #[unsafe(method(stillReady:))]
        fn still_ready(&self, error: Option<&NSString>) {
            self.ivars().preparing.set(self.ivars().preparing.get().saturating_sub(1));
            self.refresh_window();
            if let Some(e) = error {
                eprintln!("wisp: still image: {e}");
                self.put_back(); // rather than keep the picture of an earlier choice
            } else if !aerial::supported() && self.show_still().is_err() {
                eprintln!("wisp: macOS refused the still image");
            }
        }

        #[unsafe(method(tick:))]
        fn tick(&self, _: &AnyObject) {
            self.draw_frame();
        }

        #[unsafe(method(togglePause:))]
        fn toggle_pause(&self, _: Option<&AnyObject>) {
            self.ivars().paused.set(!self.ivars().paused.get());
            self.sync();
            self.refresh_window();
        }

        #[unsafe(method(toggleBattery:))]
        fn toggle_battery(&self, _: Option<&AnyObject>) {
            let d = defaults();
            d.setBool_forKey(!d.boolForKey(ns!("battery")), ns!("battery"));
            self.sync();
            self.refresh_window();
        }

        #[unsafe(method(toggleLogin:))]
        fn toggle_login(&self, _: Option<&AnyObject>) {
            if let Err(e) = set_login(!login_plist().exists()) {
                self.alert(&format!("Could not change the login setting: {e}"));
            }
            self.refresh_window();
        }

        #[unsafe(method(stop:))]
        fn stop(&self, _: Option<&AnyObject>) {
            defaults().removeObjectForKey(ns!("art"));
            self.remove_live();
            self.update_cover();
            self.update_still();
            self.refresh_window();
        }

        #[unsafe(method(openWindow:))]
        fn open_window_action(&self, _: Option<&AnyObject>) {
            self.open_window();
        }

        /// A click opens the window; a right click, or one with Control held, opens the menu.
        #[unsafe(method(statusClicked:))]
        fn status_clicked(&self, _: Option<&AnyObject>) {
            let event = NSApplication::sharedApplication(self.mtm()).currentEvent();
            let menu = event.is_some_and(|e| {
                e.r#type() == NSEventType::RightMouseUp || e.modifierFlags().contains(NSEventModifierFlags::Control)
            });
            if !menu {
                return self.open_window();
            }
            let status = self.ivars().status.borrow().clone();
            let Some(status) = status else { return };
            // With a menu attached, a click shows it, and returns once it closes.
            status.setMenu(self.ivars().menu.borrow().as_deref());
            if let Some(button) = status.button(self.mtm()) {
                unsafe { button.performClick(None) };
            }
            status.setMenu(None);
        }

        /// The app was opened again, from Finder or Launchpad, while running.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn reopened(&self, _: &AnyObject, _: bool) -> bool {
            self.open_window();
            false
        }

        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _: &NSNotification) {
            // Afterwards, because the window is still in use here.
            let _: () = unsafe {
                msg_send![self, performSelectorOnMainThread: sel!(discardWindow:), withObject: None::<&AnyObject>, waitUntilDone: false]
            };
        }

        #[unsafe(method(discardWindow:))]
        fn discard_window(&self, _: Option<&AnyObject>) {
            let open = self.ivars().ui.borrow().as_ref().is_some_and(|ui| ui.window.isVisible() || ui.window.isMiniaturized());
            if !open {
                self.ivars().ui.take();
            }
        }

        // Refresh titles and check marks only when the menu is about to open.
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            let live = self.is_moving();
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
            if self.ivars().ticker.take().is_some() {
                self.wake(); // the old one may belong to a screen that is gone
            }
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

const ART: &str = "art:"; // before the name of a built-in wallpaper, in the setting for the lock screen

enum Choice {
    Art(&'static art::Scene),
    File(PathBuf),
}

/// What was chosen for the lock screen alone.
fn own_lock() -> Option<Choice> {
    let saved = defaults().stringForKey(ns!("lock"))?.to_string();
    match saved.strip_prefix(ART) {
        Some(name) => art::SCENES.iter().find(|s| s.name == name).map(Choice::Art),
        None => Some(Choice::File(PathBuf::from(saved))),
    }
}

/// What the lock screen shows; None if that is not up to Wisp.
fn shown_lock() -> Option<Choice> {
    own_lock().or_else(|| current_art().map(Choice::Art)).or_else(|| current_video().map(Choice::File))
}

fn extension(path: &str) -> String {
    path.rsplit('.').next().unwrap_or("").to_ascii_lowercase()
}

fn is_dark() -> bool {
    defaults().stringForKey(ns!("AppleInterfaceStyle")).is_some_and(|s| s.to_string() == "Dark")
}

const DEFAULT: &str = "DefaultDesktop.heic";

/// The user's own desktop picture, if it can be shown.
fn previous_picture() -> Option<Retained<NSImage>> {
    let path = defaults().stringForKey(ns!("previous"))?;
    NSImage::initWithContentsOfFile(NSImage::alloc(), &path).filter(|i| i.isValid())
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
    name.starts_with("video-") && name.ends_with(".jpg") || name.starts_with("lock-")
        || name.ends_with(".bmp") && art::SCENES.iter().any(|s| name.starts_with(&format!("{}-v", s.name)))
}

/// What goes into the system wallpaper, for the lock screen. `file` is a picture of it.
#[derive(PartialEq)]
enum Still {
    Art { scene: &'static str, dark: bool, w: usize, h: usize },
    Video(PathBuf),
    Picture(PathBuf),
}

impl Still {
    /// Pictures with the same prefix may stay on disk together.
    fn name(&self) -> std::io::Result<(String, String)> {
        Ok(match self {
            Self::Art { scene, dark, w, h } => {
                (format!("{scene}-v{}-{w}x{h}-", art::VERSION), String::from(if *dark { "dark.bmp" } else { "light.bmp" }))
            }
            Self::Video(path) | Self::Picture(path) => {
                use std::hash::{Hash, Hasher};
                let mut id = std::hash::DefaultHasher::new();
                // With the date, so an edited or replaced file gets a new picture.
                (path, std::fs::metadata(path)?.modified()?).hash(&mut id);
                match self {
                    Self::Picture(_) => (format!("lock-{:016x}", id.finish()), format!(".{}", extension(&path.to_string_lossy()))),
                    _ => (format!("video-{:016x}", id.finish()), String::from(".jpg")),
                }
            }
        })
    }

    fn file(&self) -> std::io::Result<PathBuf> {
        self.name().map(|(prefix, suffix)| art_dir().join(prefix + &suffix))
    }

    fn is_current(&self) -> bool {
        match (self, shown_lock()) {
            (Self::Art { scene, dark, .. }, Some(Choice::Art(s))) => s.name == *scene && is_dark() == *dark,
            (Self::Video(path) | Self::Picture(path), Some(Choice::File(p))) => p == *path,
            _ => false,
        }
    }

    /// Makes the file that is needed and, where Aerials exist, shows it.
    fn prepare(&self) -> std::io::Result<()> {
        static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = ONE_AT_A_TIME.lock();
        if !aerial::supported() {
            return self.make();
        }
        let wanted = || self.is_current();
        let title = match self {
            Self::Art { scene, .. } => Some(scene.to_string()),
            Self::Video(path) => path.file_stem().map(|n| n.to_string_lossy().into_owned()),
            Self::Picture(_) => None,
        };
        if let Some(name) = title {
            let moving = match aerial::make(self, &wanted) {
                Ok(Some(id)) => aerial::show(&aerial::Choice::Clip { id, name }, &wanted),
                Ok(None) => return Ok(()), // another choice was made meanwhile
                Err(e) => Err(e),
            };
            match moving {
                Ok(()) => return Ok(()),
                Err(e) => eprintln!("wisp: moving lock screen: {e}"), // a still picture has to do
            }
        }
        self.make()?;
        aerial::show(&aerial::Choice::Picture(self.file()?), &wanted)
    }

    /// Makes the image file unless it exists. Only the current choice stays on disk.
    fn make(&self) -> std::io::Result<()> {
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
            Self::Picture(path) => drop(std::fs::copy(path, &part)?),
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
    if exe.contains("/AppTranslocation/") {
        // macOS runs a fresh download from a temporary copy that is gone after a restart.
        return Err(std::io::Error::other("move Wisp to the Applications folder and open it again."));
    }
    let exe = exe.replace('&', "&amp;").replace('<', "&lt;");
    std::fs::create_dir_all(plist.parent().unwrap())?;
    std::fs::write(
        plist,
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
             <key>Label</key><string>app.wisp</string>\
             <key>ProgramArguments</key><array><string>{exe}</string><string>{BACKGROUND}</string></array>\
             <key>RunAtLoad</key><true/></dict></plist>\n"
        ),
    )
}

/// Starting at login is on until the user switches it off. Later launches only update the path, in
/// case the app was moved.
fn init_login() {
    let in_app = std::env::current_exe().is_ok_and(|p| p.to_string_lossy().contains(".app/Contents/MacOS/"));
    if !in_app || !login_plist().exists() && defaults().boolForKey(ns!("loginSet")) {
        return;
    }
    match set_login(true) {
        Ok(()) => defaults().setBool_forKey(true, ns!("loginSet")),
        Err(e) => eprintln!("wisp: start at login: {e}"), // tried again next time
    }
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
                Source::Picture(image) => {
                    let layer = CALayer::new();
                    layer.setContents(Some(image));
                    layer.setContentsGravity(ns!("resizeAspectFill"));
                    layer.setMasksToBounds(true);
                    layer
                }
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
            menu: RefCell::default(),
            ui: RefCell::default(),
            for_lock: Cell::new(false),
            preparing: Cell::new(0),
        });
        unsafe { msg_send![super(this), init] }
    }

    fn open_window(&self) {
        if self.ivars().ui.borrow().is_none() {
            let ui = self.make_window();
            *self.ivars().ui.borrow_mut() = Some(ui);
            self.refresh_window();
            if let Some(ui) = self.ivars().ui.borrow().as_ref() {
                if let Some(tile) = ui.tiles.iter().find(|t| t.state() == NSControlStateValueOn) {
                    let r = tile.bounds();
                    // With some of what surrounds it.
                    tile.scrollRectToVisible(NSRect::new(NSPoint::new(0.0, -150.0), NSSize::new(r.size.width, r.size.height + 300.0)));
                }
            }
        }
        let window = self.ivars().ui.borrow().as_ref().map(|ui| ui.window.clone());
        NSApplication::sharedApplication(self.mtm()).activate_compat();
        if let Some(window) = window {
            window.makeKeyAndOrderFront(None);
        }
    }

    fn make_window(&self) -> Ui {
        let mtm = self.mtm();
        let me: Option<&AnyObject> = Some(self.as_super().as_super());
        let size = NSSize::new(SIDE + 3.0 * TILE + 2.0 * GAP + 2.0 * MARGIN + 16.0, 660.0);
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::ZERO, size),
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable | NSWindowStyleMask::Resizable
                    | NSWindowStyleMask::FullSizeContentView,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(ns!("Wisp"));
        window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        window.setTitlebarAppearsTransparent(true);
        window.setContentMinSize(NSSize::new(SIDE + TILE + 2.0 * MARGIN + 16.0, 400.0));
        window.setCollectionBehavior(NSWindowCollectionBehavior::MoveToActiveSpace);
        let _: () = unsafe { msg_send![&window, setDelegate: self] };
        window.center();
        let content = window.contentView().unwrap();

        // Settings on the left, on the usual translucent backing.
        let side = NSVisualEffectView::initWithFrame(
            NSVisualEffectView::alloc(mtm),
            NSRect::new(NSPoint::ZERO, NSSize::new(SIDE, size.height)),
        );
        side.setMaterial(NSVisualEffectMaterial::Sidebar);
        side.setAutoresizingMask(NSAutoresizingMaskOptions::ViewHeightSizable);
        content.addSubview(&side);
        // `y` counts from the top, or from the bottom if negative.
        let place = |view: &NSView, x: f64, y: f64, width: f64, height: f64| {
            let bottom = if y < 0.0 { -y - height } else { size.height - y - height };
            view.setFrame(NSRect::new(NSPoint::new(x, bottom), NSSize::new(width, height)));
            view.setAutoresizingMask(if y < 0.0 { NSAutoresizingMaskOptions::ViewMaxYMargin } else { NSAutoresizingMaskOptions::ViewMinYMargin });
            side.addSubview(view);
        };
        let label = |size: f64, bold: bool| {
            let label = NSTextField::labelWithString(ns!(""), mtm);
            let font = if bold { NSFont::boldSystemFontOfSize(size) } else { NSFont::systemFontOfSize(size) };
            label.setFont(Some(&font));
            label.setLineBreakMode(NSLineBreakMode::ByTruncatingMiddle);
            label
        };
        let now = label(19.0, true);
        let target = unsafe {
            NSSegmentedControl::segmentedControlWithLabels_trackingMode_target_action(
                &NSArray::from_slice(&[ns!("Desktop"), ns!("Lock Screen")]), NSSegmentSwitchTracking::SelectOne, me, Some(sel!(switchTarget:)), mtm)
        };
        target.setSelectedSegment(self.ivars().for_lock.get() as isize);
        for i in 0..2 {
            target.setWidth_forSegment((SIDE - 48.0) / 2.0, i);
        }
        place(&target, 20.0, 46.0, SIDE - 40.0, 24.0);
        place(&now, 18.0, 84.0, SIDE - 36.0, 25.0);
        let state = label(12.0, false);
        state.setTextColor(Some(&NSColor::secondaryLabelColor()));
        place(&state, 18.0, 110.0, SIDE - 36.0, 17.0);
        let button = |title: &NSString, action: Sel, target: Option<&AnyObject>, plain: bool| {
            let button = FlatButton::alloc(mtm).set_ivars(plain);
            let button: Retained<FlatButton> = unsafe { msg_send![super(button), initWithFrame: NSRect::ZERO] };
            button.setBordered(false);
            button.setTitle(title);
            unsafe {
                button.setTarget(target);
                button.setAction(Some(action));
            }
            button.into_super()
        };
        let choose = button(ns!("Choose File…"), sel!(chooseHere:), me, false);
        place(&choose, 20.0, 142.0, SIDE - 40.0, 30.0);
        let pause = button(ns!("Pause"), sel!(togglePause:), me, false);
        place(&pause, 20.0, 180.0, 92.0, 30.0);
        let remove = button(ns!("Remove"), sel!(removeHere:), me, false);
        place(&remove, 120.0, 180.0, 92.0, 30.0);
        let quit = button(ns!("Quit Wisp"), sel!(terminate:), None, true);
        place(&quit, 20.0, -50.0, SIDE - 40.0, 30.0);
        let switch = |title: &NSString, action: Sel, y: f64| -> Retained<NSControl> {
            if !objc2::available!(macos = 10.15) {
                let check = unsafe { NSButton::checkboxWithTitle_target_action(title, me, Some(action), mtm) };
                place(&check, 20.0, y, SIDE - 40.0, 22.0);
                return check.into_super();
            }
            let name = label(13.0, false);
            name.setStringValue(title);
            place(&name, 18.0, y + 2.0, SIDE - 80.0, 18.0);
            let switch = NSSwitch::new(mtm);
            switch.setControlSize(NSControlSize::Small);
            unsafe {
                switch.setTarget(me);
                switch.setAction(Some(action));
                let _: () = msg_send![&switch, setAccessibilityLabel: title];
            }
            let fit = switch.fittingSize();
            place(&switch, SIDE - 20.0 - fit.width, y + (22.0 - fit.height) / 2.0, fit.width, fit.height);
            switch.into_super()
        };
        let battery = switch(ns!("Pause on Battery"), sel!(toggleBattery:), 236.0);
        let login = switch(ns!("Start at Login"), sel!(toggleLogin:), 270.0);

        // Wallpapers on the right.
        let mut tiles = Vec::new();
        let groups: Vec<_> = art::GROUPS
            .iter()
            .map(|group| {
                let heading = NSTextField::labelWithString(&NSString::from_str(group), mtm);
                heading.setFont(Some(&NSFont::boldSystemFontOfSize(15.0)));
                heading.sizeToFit();
                let members: Vec<_> = art::SCENES
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.group == *group)
                    .map(|(i, scene)| {
                        let tile = Tile::alloc(mtm).set_ivars(RefCell::default());
                        let tile: Retained<Tile> = unsafe { msg_send![super(tile), initWithFrame: NSRect::ZERO] };
                        tile.setButtonType(NSButtonType::PushOnPushOff);
                        tile.setBordered(false);
                        tile.setTitle(&NSString::from_str(scene.name)); // for VoiceOver
                        tile.setTag(i as isize);
                        unsafe {
                            tile.setTarget(me);
                            tile.setAction(Some(sel!(pickHere:)));
                        }
                        tile
                    })
                    .collect();
                tiles.extend(members.iter().cloned());
                (heading, members)
            })
            .collect();
        let area = NSRect::new(NSPoint::new(SIDE, 0.0), NSSize::new(size.width - SIDE, size.height));
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), area);
        scroll.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
        scroll.setHasVerticalScroller(true);
        scroll.setDrawsBackground(false);
        let gallery = Gallery::alloc(mtm).set_ivars(groups);
        let gallery: Retained<Gallery> = unsafe { msg_send![super(gallery), initWithFrame: NSRect::ZERO] };
        for (heading, members) in gallery.ivars() {
            gallery.addSubview(heading);
            for tile in members {
                gallery.addSubview(tile);
            }
        }
        gallery.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        gallery.setFrameSize(scroll.contentSize());
        scroll.setDocumentView(Some(&gallery));
        content.addSubview(&scroll);
        Ui { window, target, now, state, pause, remove, battery, login, tiles }
    }

    /// Makes the open window, if there is one, show the present choices.
    fn refresh_window(&self) {
        let ui = self.ivars().ui.borrow();
        let Some(ui) = ui.as_ref() else { return };
        let lock = self.ivars().for_lock.get();
        ui.target.setSelectedSegment(lock as isize);
        let live = self.is_moving();
        let file_name = |p: PathBuf| p.file_name().map(|n| n.to_string_lossy().into_owned());
        let mut art = current_art().map(|s| s.name);
        // The buttons share a row on the desktop's page; the lock screen has only the second.
        let row = ui.pause.frame();
        ui.remove.setFrame(NSRect::new(
            NSPoint::new(if lock { row.origin.x } else { row.origin.x + 100.0 }, row.origin.y),
            NSSize::new(if lock { SIDE - 40.0 } else { row.size.width }, row.size.height),
        ));
        if lock {
            let (own, shown) = (own_lock(), shown_lock());
            art = shown.as_ref().and_then(|c| if let Choice::Art(s) = c { Some(s.name) } else { None });
            let moves = match &shown {
                Some(Choice::File(p)) => VIDEO.contains(&extension(&p.to_string_lossy()).as_str()),
                other => other.is_some(),
            };
            ui.now.setStringValue(&NSString::from_str(&match own {
                Some(Choice::Art(s)) => s.name.to_string(),
                Some(Choice::File(ref p)) => file_name(p.clone()).unwrap_or_default(),
                None => String::from("Same as Desktop"),
            }));
            ui.state.setStringValue(match (moves, &shown) {
                _ if self.ivars().preparing.get() > 0 => ns!("Getting ready…"),
                (_, None) => ns!("Your system wallpaper"),
                (true, _) if aerial::supported() => ns!("Moves while locked"),
                _ => ns!("Still picture"),
            });
            ui.remove.setTitle(ns!("Same as Desktop"));
            ui.pause.setHidden(true);
            ui.remove.setHidden(own.is_none());
        } else {
            let video = current_video().filter(|_| live).and_then(file_name);
            ui.now.setStringValue(&NSString::from_str(art.or(video.as_deref()).unwrap_or("System wallpaper")));
            ui.pause.setTitle(if self.ivars().paused.get() { ns!("Resume") } else { ns!("Pause") });
            ui.pause.setEnabled(live);
            ui.state.setStringValue(match (live, art) {
                (true, _) if self.ivars().paused.get() => ns!("Paused"),
                (true, _) => ns!("Live"),
                (false, Some(_)) => ns!("Still image"),
                (false, None) => ns!("Pick one to get started"),
            });
            ui.remove.setTitle(ns!("Remove"));
            for button in [&ui.pause, &ui.remove] {
                button.setHidden(!live && art.is_none());
            }
        }
        for (switch, on) in [(&ui.battery, defaults().boolForKey(ns!("battery"))), (&ui.login, login_plist().exists())] {
            let _: () = unsafe { msg_send![&**switch, setState: on as isize] };
        }
        for tile in &ui.tiles {
            tile.setState((art.is_some() && art == art::SCENES.get(tile.tag() as usize).map(|s| s.name)) as isize);
            NSView::setNeedsDisplay(tile, true);
        }
    }

    fn alert(&self, text: &str) {
        let mtm = self.mtm();
        NSApplication::sharedApplication(mtm).activate_compat();
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str(text));
        alert.runModal();
    }

    fn ask_for_file(&self) -> Option<String> {
        let mtm = self.mtm();
        NSApplication::sharedApplication(mtm).activate_compat();
        let panel = NSOpenPanel::openPanel(mtm);
        let types: Vec<_> = VIDEO.iter().chain(IMAGE).map(|s| NSString::from_str(s)).collect();
        #[allow(deprecated)]
        panel.setAllowedFileTypes(Some(&NSArray::from_retained_slice(&types)));
        if panel.runModal() != NSModalResponseOK {
            return None;
        }
        Some(panel.URL()?.path()?.to_string())
    }

    /// Whether the desktop shows a moving wallpaper of Wisp.
    fn is_moving(&self) -> bool {
        self.ivars().live.borrow().as_ref().is_some_and(|l| !matches!(l.source, Source::Picture(_)))
    }

    /// `choice` is `ART` and a name, or a path. None makes the lock screen follow the desktop again.
    fn set_lock(&self, choice: Option<&str>) {
        if let Some(choice) = choice {
            if !self.is_moving() && own_lock().is_none() {
                // The desktop is about to be covered with the present picture, so that has to be one.
                let now = NSScreen::mainScreen(self.mtm()).and_then(|s| wallpaper_of(&s));
                self.save_previous();
                if now.is_none_or(|p| p.ends_with(DEFAULT)) || previous_picture().is_none() {
                    self.refresh_window();
                    return self.alert("Choose a wallpaper for the desktop first. macOS keeps only one for both, so Wisp can tell them apart only if it shows the one on the desktop.");
                }
            }
            unsafe { defaults().setObject_forKey(Some(&NSString::from_str(choice)), ns!("lock")) };
        } else {
            defaults().removeObjectForKey(ns!("lock"));
        }
        self.update_cover();
        self.update_still();
        self.refresh_window();
    }

    /// Keeps the lock screen's own wallpaper off a desktop where nothing of Wisp moves.
    fn update_cover(&self) {
        if self.is_moving() {
            return;
        }
        let cover = own_lock().and_then(|_| previous_picture()).map(|image| {
            let mut source = Source::Picture(image);
            let windows = make_windows(&mut source, self.mtm());
            Live { source, windows }
        });
        self.set_live(cover);
    }

    /// Starts moving the chosen built-in wallpaper, if there is one.
    fn start_art(&self) {
        let Some(scene) = current_art() else { return };
        let Some(painter) = Painter::new(scene) else { return };
        let mut source = Source::Art(painter);
        let windows = make_windows(&mut source, self.mtm());
        self.set_live(Some(Live { source, windows }));
        self.draw_now();
    }

    /// Starts drawing frames, until the ticker is dropped.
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

    fn draw_frame(&self) {
        let iv = self.ivars();
        let Ok(live) = iv.live.try_borrow() else { return };
        let Some(Live { source: Source::Art(painter), .. }) = live.as_ref() else { return };
        let Some(scene) = current_art() else { return };
        let now = Instant::now();
        let dt = iv.last_frame.replace(Some(now)).map_or(0.0, |l| (now - l).as_secs_f64());
        // Count in whole screen refreshes: when this code runs varies, when the frame shows does not.
        let dt = (dt * 60.0).round() / 60.0;
        let mut motion = iv.motion.borrow_mut();
        motion.step(dt, is_dark());
        painter.draw(scene, motion.dark, motion.clock);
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

    /// What belongs in the system wallpaper; none if it is left to the user.
    fn wanted_still(&self) -> Option<Still> {
        match shown_lock()? {
            Choice::Art(scene) => {
                let (w, h) = self.still_size()?;
                Some(Still::Art { scene: scene.name, dark: is_dark(), w, h })
            }
            Choice::File(path) if VIDEO.contains(&extension(&path.to_string_lossy()).as_str()) => Some(Still::Video(path)),
            Choice::File(path) => Some(Still::Picture(path)),
        }
    }

    /// Makes the still image or clip if needed, on another thread because it takes a moment, then shows it.
    fn update_still(&self) {
        let Some(still) = self.wanted_still() else { return self.put_back() };
        self.ivars().preparing.set(self.ivars().preparing.get() + 1);
        let me = self as *const Self as usize; // the app object lives until the process exits
        std::thread::spawn(move || {
            let error = objc2::rc::autoreleasepool(|_| still.prepare()).err().map(|e| NSString::from_str(&e.to_string()));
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
        // macOS names its default picture while an Aerial shows, such as Wisp's own.
        if !now.starts_with(art_dir()) && !(now.ends_with(DEFAULT) && aerial::supported() && aerial::active()) {
            unsafe { defaults().setObject_forKey(Some(&NSString::from_str(&now.to_string_lossy())), ns!("previous")) };
        }
    }

    /// Replaces Wisp's own still images, and only those, with the wallpaper from before them.
    /// Each Space has its own wallpaper, so this also runs when another one comes into view.
    fn put_back(&self) {
        if aerial::supported() {
            if aerial::active() {
                let old = defaults().stringForKey(ns!("previous")).map(|s| PathBuf::from(s.to_string()));
                if let Err(e) = aerial::restore(old.as_deref()) {
                    eprintln!("wisp: earlier wallpaper: {e}");
                }
            }
            return;
        }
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
            // Wisp shows it, or puts it in place of its own pictures, if the system wallpaper is in use.
            let ours = own_lock().is_some() || aerial::supported() && aerial::active();
            if !ours && self.set_wallpaper(Path::new(path), |_| true).is_err() {
                return self.alert("macOS could not set this image as the wallpaper.");
            }
            unsafe { defaults().setObject_forKey(Some(&NSString::from_str(path)), ns!("previous")) };
            aerial::forget_before();
            defaults().removeObjectForKey(ns!("art"));
            self.remove_live();
            self.update_cover();
            self.update_still();
        } else {
            self.alert("This file type is not supported.");
        }
        self.refresh_window();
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
                Source::Picture(_) => {}
                Source::Art(_) => {
                    self.ivars().ticker.take();
                    if play {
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
        add(ns!("Open Wisp"), sel!(openWindow:), me);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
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
            unsafe {
                button.setTarget(me);
                button.setAction(Some(sel!(statusClicked:)));
            }
            button.sendActionOn(NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp);
        }
        *self.ivars().menu.borrow_mut() = Some(menu);
        *self.ivars().status.borrow_mut() = Some(status);
    }

    /// Never seen, as the app has no menu bar of its own, but it makes the usual keys work in the window.
    fn add_shortcuts(&self) {
        let mtm = self.mtm();
        let bar = NSMenu::new(mtm);
        let entry = NSMenuItem::new(mtm);
        let menu = NSMenu::new(mtm);
        for (title, action, key) in [
            (ns!("Minimize"), sel!(performMiniaturize:), ns!("m")),
            (ns!("Close"), sel!(performClose:), ns!("w")),
            (ns!("Quit Wisp"), sel!(terminate:), ns!("q")),
        ] {
            unsafe { menu.addItemWithTitle_action_keyEquivalent(title, Some(action), key) };
        }
        entry.setSubmenu(Some(&menu));
        bar.addItem(&entry);
        NSApplication::sharedApplication(mtm).setMainMenu(Some(&bar));
    }

    fn observe(&self) {
        let nc = NSNotificationCenter::defaultCenter();
        let ws = NSWorkspace::sharedWorkspace().notificationCenter();
        unsafe {
            nc.addObserver_selector_name_object(self, sel!(occlusionChanged:), Some(NSWindowDidChangeOcclusionStateNotification), None);
            nc.addObserver_selector_name_object(self, sel!(screensChanged:), Some(NSApplicationDidChangeScreenParametersNotification), None);
            ws.addObserver_selector_name_object(self, sel!(screensSlept:), Some(NSWorkspaceScreensDidSleepNotification), None);
            ws.addObserver_selector_name_object(self, sel!(screensWoke:), Some(NSWorkspaceScreensDidWakeNotification), None);
            ws.addObserver_selector_name_object(self, sel!(spaceChanged:), Some(NSWorkspaceActiveSpaceDidChangeNotification), None);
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
    app.add_shortcuts();
    // Only the optional applicationShouldHandleReopen: is used, so skip formal protocol conformance.
    let _: () = unsafe { msg_send![&nsapp, setDelegate: &*app] };
    app.observe();
    init_login();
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
            app.update_cover();
            if !std::env::args().any(|a| a == BACKGROUND) {
                app.open_window();
            }
        }
    }
    nsapp.run();
}
