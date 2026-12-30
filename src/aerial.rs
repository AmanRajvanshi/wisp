//! The moving lock screen on macOS 26 and later.
//!
//! The lock screen shows the system wallpaper, and moves only if that is an "Aerial": a video from
//! Apple's catalog. There is no public way to add one, so this adds Wisp's clip to the catalog, and
//! then chooses it in the file where macOS keeps the wallpaper of every display and Space.
//! What was chosen before is kept in `before()` and put back by `restore`.
//! Any of this may change in a later macOS; then an error here makes Wisp use a still picture instead.
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::{Error, Result};
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::Mutex;
use std::time::Duration;

use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{msg_send, AnyThread};
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep};
use objc2_av_foundation::*;
use objc2_core_foundation::CFRetained;
use objc2_core_media::{kCMTimeZero, CMTime, CMTimeRange};
use objc2_core_video::*;
use objc2_foundation::*;
use objc2_metal::*;

use super::{art, art_dir, home, Painter, Still};

type Dict = NSMutableDictionary<NSString, AnyObject>;

/// How long the clip of a built-in wallpaper is, in seconds.
const LOOP: f64 = 60.0;
/// The most that is used of the user's own videos, which have to be converted.
const LONGEST: f64 = 60.0;
const PREFIX: &str = "57495350-"; // "WISP"; all ids made here start with it
const CATEGORY: &str = "57495350-0000-4000-8000-000000000001";
const SUBCATEGORY: &str = "57495350-0000-4000-8000-000000000002";

/// Held while the files of macOS are changed.
static STORE: Mutex<()> = Mutex::new(());

pub fn supported() -> bool {
    objc2::available!(macos = 26.0)
}

fn root() -> PathBuf {
    home().join("Library/Application Support/com.apple.wallpaper")
}
fn store_file() -> PathBuf {
    root().join("Store/Index.plist")
}
fn catalog_file() -> PathBuf {
    root().join("aerials/manifest/entries.json")
}
fn video_file(id: &str) -> PathBuf {
    root().join(format!("aerials/videos/{id}.mov"))
}
fn thumbnail_file(id: &str) -> PathBuf {
    root().join(format!("aerials/thumbnails/{id}.png"))
}
/// The user's own choices, from before the first change.
fn before() -> PathBuf {
    art_dir().join("wallpaper-before.plist")
}

fn failed(e: Retained<NSError>) -> Error {
    Error::other(e.to_string())
}
fn odd(what: &str) -> Error {
    Error::other(format!("{what} is not as expected"))
}

fn url(path: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
}

/// So that no other program ever sees half a file.
fn write(path: &Path, data: &NSData) -> Result<()> {
    let part = path.with_extension("wisp-part");
    std::fs::write(&part, data.to_vec())?;
    std::fs::rename(part, path)
}

// ---- making the clip -----------------------------------------------------------

/// Makes the clip for `still` unless it exists. Returns its id, or None once `wanted` says no.
pub fn make(still: &Still, wanted: &dyn Fn() -> bool) -> Result<Option<String>> {
    let id = {
        let (mut a, mut b) = (DefaultHasher::new(), DefaultHasher::new());
        (still.name()?, 1).hash(&mut a);
        (2, still.name()?).hash(&mut b);
        let (a, b) = (a.finish(), b.finish());
        format!("{PREFIX}{:04X}-4{:03X}-8{:03X}-{:012X}", a & 0xFFFF, a >> 16 & 0xFFF, a >> 28 & 0xFFF, b & 0xFFFF_FFFF_FFFF)
    };
    let file = video_file(&id);
    if file.exists() && thumbnail_file(&id).exists() {
        return Ok(Some(id));
    }
    if !catalog_file().exists() {
        return Err(Error::other("macOS has no catalog of Aerials yet"));
    }
    let part = art_dir().join("clip.mov");
    std::fs::create_dir_all(art_dir())?;
    let _ = std::fs::remove_file(&part); // the writer refuses to replace a file
    let done = match still {
        Still::Art { scene, dark, w, h } => {
            let scene = art::SCENES.iter().find(|s| s.name == *scene).ok_or_else(|| odd("the scene"))?;
            film_art(scene, *dark, *w & !1, *h & !1, &part, wanted)?
        }
        Still::Video(path) => film_video(path, &part, wanted)?,
        Still::Picture(_) => return Err(odd("the choice")),
    };
    if !done {
        let _ = std::fs::remove_file(&part);
        return Ok(None);
    }
    for file in [file.clone(), thumbnail_file(&id)] {
        std::fs::create_dir_all(file.parent().unwrap())?;
    }
    std::fs::write(thumbnail_file(&id), thumbnail(&part)?)?;
    std::fs::rename(&part, &file)?;
    Ok(Some(id))
}

/// A video file being written, in the HEVC format that Aerials have.
struct Film {
    writer: Retained<AVAssetWriter>,
    input: Retained<AVAssetWriterInput>,
    adaptor: Retained<AVAssetWriterInputPixelBufferAdaptor>,
}

impl Film {
    unsafe fn new(file: &Path, w: usize, h: usize, bits_per_pixel: f64) -> Result<Self> {
        let no = || odd("AVFoundation");
        let writer = AVAssetWriter::assetWriterWithURL_fileType_error(&url(file), AVFileTypeQuickTimeMovie.ok_or_else(no)?).map_err(failed)?;
        let number = |n: usize| NSNumber::new_usize(n);
        let (rate, order) = (number((w * h) as usize * (bits_per_pixel * 100.0) as usize / 100), NSNumber::new_bool(false));
        // Frames in plain order: the lock screen's player stumbles over reordered ones.
        let compression = NSDictionary::<NSString, AnyObject>::from_slices(
            &[AVVideoAverageBitRateKey.ok_or_else(no)?, AVVideoAllowFrameReorderingKey.ok_or_else(no)?],
            &[rate.as_ref() as &AnyObject, order.as_ref()],
        );
        let settings = NSDictionary::<NSString, AnyObject>::from_slices(
            &[AVVideoCodecKey.ok_or_else(no)?, AVVideoWidthKey.ok_or_else(no)?, AVVideoHeightKey.ok_or_else(no)?, AVVideoCompressionPropertiesKey.ok_or_else(no)?],
            &[AVVideoCodecTypeHEVC.ok_or_else(no)?.as_ref() as &AnyObject, number(w).as_ref(), number(h).as_ref(), compression.as_ref()],
        );
        let input = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(AVMediaTypeVideo.ok_or_else(no)?, Some(&settings));
        let (format, surface) = (NSNumber::new_u32(kCVPixelFormatType_32BGRA), NSDictionary::<NSString, AnyObject>::new());
        let yes = NSNumber::new_bool(true);
        let buffers = NSDictionary::<NSString, AnyObject>::from_slices(
            &[ns!("PixelFormatType"), ns!("Width"), ns!("Height"), ns!("IOSurfaceProperties"), ns!("MetalCompatibility")],
            &[format.as_ref() as &AnyObject, number(w).as_ref(), number(h).as_ref(), surface.as_ref(), yes.as_ref()],
        );
        let adaptor = AVAssetWriterInputPixelBufferAdaptor::assetWriterInputPixelBufferAdaptorWithAssetWriterInput_sourcePixelBufferAttributes(&input, Some(&buffers));
        writer.addInput(&input);
        Ok(Self { writer, input, adaptor })
    }

    fn error(&self) -> Error {
        unsafe { self.writer.error() }.map_or_else(|| odd("the video writer"), failed)
    }

    unsafe fn start(&self) -> Result<()> {
        if !self.writer.startWriting() {
            return Err(self.error());
        }
        self.writer.startSessionAtSourceTime(kCMTimeZero);
        Ok(())
    }

    unsafe fn add(&self, picture: &CVPixelBuffer, at: CMTime) -> Result<()> {
        while !self.input.isReadyForMoreMediaData() {
            if self.writer.status() != AVAssetWriterStatus::Writing {
                return Err(self.error());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        if self.adaptor.appendPixelBuffer_withPresentationTime(picture, at) { Ok(()) } else { Err(self.error()) }
    }

    unsafe fn finish(&self) -> Result<()> {
        self.input.markAsFinished();
        #[allow(deprecated)]
        if self.writer.finishWriting() { Ok(()) } else { Err(self.error()) }
    }
}

/// Films a built-in wallpaper. It swings forth and back, at most at its usual speed, so the end meets the start.
fn film_art(scene: &art::Scene, dark: bool, w: usize, h: usize, file: &Path, wanted: &dyn Fn() -> bool) -> Result<bool> {
    unsafe {
        let painter = Painter::new(scene).ok_or_else(|| Error::other("no Metal"))?;
        let film = Film::new(file, w, h, 2.0)?;
        film.start()?;
        let pool = film.adaptor.pixelBufferPool().ok_or_else(|| film.error())?;
        let look = MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(MTLPixelFormat::BGRA8Unorm, w, h, false);
        look.setUsage(MTLTextureUsage::RenderTarget);
        for i in 0..(LOOP * art::FPS) as i64 {
            if i % 30 == 0 && !wanted() {
                film.writer.cancelWriting();
                return Ok(false);
            }
            autoreleasepool(|_| {
                let mut buffer = std::ptr::null_mut();
                CVPixelBufferPool::create_pixel_buffer(None, &pool, NonNull::from(&mut buffer));
                let buffer = CFRetained::from_raw(NonNull::new(buffer).ok_or_else(|| odd("the video buffer"))?);
                let surface = CVPixelBufferGetIOSurface(Some(&buffer)).ok_or_else(|| odd("the video buffer"))?;
                let texture: Option<Retained<ProtocolObject<dyn MTLTexture>>> =
                    msg_send![&*painter.device, newTextureWithDescriptor: &*look, iosurface: &*surface, plane: 0usize];
                let texture = texture.ok_or_else(|| odd("the video buffer"))?;
                let turn = i as f64 / art::FPS / LOOP * std::f64::consts::TAU;
                let t = LOOP / std::f64::consts::TAU * (1.0 - turn.cos());
                let commands = painter.queue.commandBuffer().ok_or_else(|| odd("Metal"))?;
                painter.paint(&commands, &texture, &art::frame(scene, dark as u8 as f32, t, w, h));
                commands.commit();
                commands.waitUntilCompleted();
                film.add(&buffer, CMTime::new(i, art::FPS as i32))
            })?;
        }
        film.finish()?;
        Ok(true)
    }
}

/// Converts the user's video, without its sound.
fn film_video(path: &Path, file: &Path, wanted: &dyn Fn() -> bool) -> Result<bool> {
    unsafe {
        let asset = AVURLAsset::URLAssetWithURL_options(&url(path), None);
        #[allow(deprecated)]
        let track = asset.tracksWithMediaType(AVMediaTypeVideo.unwrap()).firstObject().ok_or_else(|| Error::other("no video in the file"))?;
        #[allow(deprecated)]
        let (size, turned) = (track.naturalSize(), track.preferredTransform());
        let film = Film::new(file, size.width as usize & !1, size.height as usize & !1, 5.0)?;
        film.input.setTransform(turned);
        let reader = AVAssetReader::assetReaderWithAsset_error(&asset).map_err(failed)?;
        reader.setTimeRange(CMTimeRange { start: kCMTimeZero, duration: CMTime::with_seconds(LONGEST, 600) });
        let format = NSNumber::new_u32(kCVPixelFormatType_32BGRA);
        let look = NSDictionary::<NSString, AnyObject>::from_slices(&[ns!("PixelFormatType")], &[format.as_ref() as &AnyObject]);
        let output = AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(&track, Some(&look));
        reader.addOutput(&output);
        let unread = || reader.error().map_or_else(|| odd("the video"), failed);
        if !reader.startReading() {
            return Err(unread());
        }
        film.start()?;
        let mut n = 0;
        let mut first = None;
        loop {
            if n % 30 == 0 && !wanted() {
                film.writer.cancelWriting();
                return Ok(false);
            }
            let more = autoreleasepool(|_| {
                let Some(sample) = output.copyNextSampleBuffer() else { return Ok::<_, Error>(false) };
                if let Some(picture) = sample.image_buffer() {
                    let at = sample.presentation_time_stamp();
                    let first = *first.get_or_insert(at);
                    film.add(&picture, at.subtract(first))?;
                    n += 1;
                }
                Ok(true)
            })?;
            if !more {
                break;
            }
        }
        if n == 0 || reader.status() == AVAssetReaderStatus::Failed {
            return Err(unread());
        }
        film.finish()?;
        Ok(true)
    }
}

/// A small PNG of the first frame, for System Settings.
fn thumbnail(clip: &Path) -> Result<Vec<u8>> {
    unsafe {
        let maker = AVAssetImageGenerator::assetImageGeneratorWithAsset(&AVURLAsset::URLAssetWithURL_options(&url(clip), None));
        maker.setAppliesPreferredTrackTransform(true);
        maker.setMaximumSize(NSSize::new(640.0, 640.0));
        #[allow(deprecated)]
        let image = maker.copyCGImageAtTime_actualTime_error(kCMTimeZero, std::ptr::null_mut()).map_err(failed)?;
        let bitmap = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), &image);
        let data = bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new());
        data.map(|d| d.to_vec()).ok_or_else(|| odd("the thumbnail"))
    }
}

// ---- the catalog -----------------------------------------------------------------

fn dict(pairs: &[(&'static str, &AnyObject)]) -> Retained<Dict> {
    let d = Dict::new();
    for (key, value) in pairs {
        d.insert(&*NSString::from_str(key), value);
    }
    d
}

fn list(items: &[&AnyObject]) -> Retained<NSArray<AnyObject>> {
    NSArray::from_slice(items)
}

/// Makes the clip `id` the only one of Wisp in the catalog; with None, takes Wisp out of it.
fn list_in_catalog(clip: Option<(&str, &str)>) -> Result<()> {
    let file = catalog_file();
    if clip.is_none() && !file.exists() {
        return Ok(());
    }
    let data = NSData::with_bytes(&std::fs::read(&file)?);
    let catalog = NSJSONSerialization::JSONObjectWithData_options_error(&data, NSJSONReadingOptions::MutableContainers).map_err(failed)?;
    let catalog: Retained<Dict> = unsafe { Retained::cast_unchecked(catalog.downcast::<NSMutableDictionary>().map_err(|_| odd("the catalog"))?) };
    let rows = |key: &NSString| -> Result<Vec<Retained<AnyObject>>> {
        let rows = catalog.objectForKey(key).and_then(|v| v.downcast::<NSArray>().ok()).ok_or_else(|| odd("the catalog"))?;
        Ok(rows.iter().filter(|row| {
            let id = row.downcast_ref::<NSDictionary>().and_then(|d| d.objectForKey(ns!("id")));
            !id.and_then(|v| v.downcast::<NSString>().ok()).is_some_and(|s| s.to_string().starts_with(PREFIX))
        }).collect())
    };
    let (mut assets, mut categories) = (rows(ns!("assets"))?, rows(ns!("categories"))?);
    if let Some((id, name)) = clip {
        let text = NSString::from_str;
        let link = |path: PathBuf| url(&path).absoluteString().unwrap();
        let (id_text, name, wisp) = (text(id), text(name), text("Wisp"));
        let (category, subcategory) = (text(CATEGORY), text(SUBCATEGORY));
        let (picture, video) = (link(thumbnail_file(id)), link(video_file(id)));
        let (zero, last) = (NSNumber::new_i32(0), NSNumber::new_i32(1000));
        let heading = |id: &NSString, order: &NSNumber| dict(&[
            ("id", id), ("localizedNameKey", &wisp), ("localizedDescriptionKey", &wisp), ("previewImage", &picture),
            ("representativeAssetID", &id_text), ("preferredOrder", order),
        ]);
        let group = heading(&category, &last);
        group.insert(ns!("subcategories"), &*list(&[&heading(&subcategory, &zero)]) as &AnyObject);
        categories.push(group.into_super().into_super().into());
        assets.push(dict(&[
            ("id", &id_text), ("shotID", &id_text), ("localizedNameKey", &name), ("accessibilityLabel", &name),
            ("categories", &list(&[&category])), ("subcategories", &list(&[&subcategory])),
            ("previewImage", &picture), ("url-4K-SDR-240FPS", &video), ("pointsOfInterest", &Dict::new()),
            ("includeInShuffle", &NSNumber::new_bool(false)), ("showInTopLevel", &NSNumber::new_bool(true)), ("preferredOrder", &zero),
        ]).into_super().into_super().into());
    }
    catalog.insert(ns!("assets"), &*NSArray::from_retained_slice(&assets) as &AnyObject);
    catalog.insert(ns!("categories"), &*NSArray::from_retained_slice(&categories) as &AnyObject);
    let new = unsafe { NSJSONSerialization::dataWithJSONObject_options_error(&catalog, NSJSONWritingOptions(0)) }.map_err(failed)?;
    write(&file, &new)?;
    if objc2::available!(macos = 27.0) {
        // From there on, macOS reads the file only if told to.
        if let Some(settings) = NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(ns!("com.apple.wallpaper.aerial"))) {
            let (path, force) = (ns!("AerialManifestLocalPathOverride"), ns!("AerialManifestForceLocal"));
            if clip.is_some() {
                unsafe { settings.setObject_forKey(Some(&NSString::from_str(&file.to_string_lossy())), path) };
                settings.setBool_forKey(true, force);
            } else {
                settings.removeObjectForKey(path);
                settings.removeObjectForKey(force);
            }
        }
    }
    Ok(())
}

/// Deletes all clips but one, and the pictures that stood in for them unless one is `shown`.
fn clean(keep: Option<&str>, shown: bool) {
    for file in std::fs::read_dir(art_dir()).into_iter().flatten().flatten().filter(|_| !shown) {
        if super::is_still(&file.file_name().to_string_lossy()) {
            let _ = std::fs::remove_file(file.path());
        }
    }
    for folder in ["aerials/videos", "aerials/thumbnails"] {
        for file in std::fs::read_dir(root().join(folder)).into_iter().flatten().flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            if name.starts_with(PREFIX) && !keep.is_some_and(|id| name.starts_with(id)) {
                let _ = std::fs::remove_file(file.path());
            }
        }
    }
}

// ---- the choice --------------------------------------------------------------------

#[derive(PartialEq)]
pub enum Choice {
    Clip { id: String, name: String },
    Picture(PathBuf),
}

impl Choice {
    fn is_ours(&self) -> bool {
        match self {
            Self::Clip { id, .. } => id.starts_with(PREFIX),
            Self::Picture(path) => path.starts_with(art_dir()),
        }
    }
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Clip { id: a, .. }, Self::Clip { id: b, .. }) => a == b,
            _ => self == other,
        }
    }
}

fn read_plist(path: &Path) -> Result<Retained<Dict>> {
    let data = NSData::with_bytes(&std::fs::read(path)?);
    let plist = unsafe {
        NSPropertyListSerialization::propertyListWithData_options_format_error(&data, NSPropertyListMutabilityOptions::MutableContainers, std::ptr::null_mut())
    }.map_err(failed)?;
    Ok(unsafe { Retained::cast_unchecked(plist.downcast::<NSMutableDictionary>().map_err(|_| odd("the wallpaper file"))?) })
}

fn plist_data(plist: &AnyObject) -> Result<Retained<NSData>> {
    unsafe { NSPropertyListSerialization::dataWithPropertyList_format_options_error(plist, NSPropertyListFormat::BinaryFormat_v1_0, 0) }.map_err(failed)
}

fn child(d: &Dict, key: &NSString) -> Option<Retained<Dict>> {
    let child = d.objectForKey(key)?.downcast::<NSMutableDictionary>().ok()?;
    Some(unsafe { Retained::cast_unchecked(child) })
}

/// Calls `f` with the holder and key of everything that decides a desktop, and thus the lock screen.
/// Screen savers ("Idle") are left out, unless one is linked to the desktop.
fn each(d: &Dict, path: &str, f: &mut dyn FnMut(&Dict, &NSString, &str)) {
    for key in d.allKeys().iter() {
        let Some(inner) = child(d, &key) else { continue };
        let path = format!("{path}/{key}");
        if inner.objectForKey(ns!("Content")).is_none() {
            each(&inner, &path, f);
        } else if matches!(key.to_string().as_str(), "Desktop" | "Linked") {
            f(d, &key, &path);
        }
    }
}

fn choice_in(node: &Dict) -> Option<Choice> {
    let choices = child(node, ns!("Content"))?.objectForKey(ns!("Choices"))?.downcast::<NSArray>().ok()?;
    let first = choices.firstObject()?.downcast::<NSDictionary>().ok()?;
    let data = first.objectForKey(ns!("Configuration"))?.downcast::<NSData>().ok()?;
    let plist = unsafe {
        NSPropertyListSerialization::propertyListWithData_options_format_error(&data, NSPropertyListMutabilityOptions::MutableContainers, std::ptr::null_mut())
    }.ok()?;
    let plist: Retained<Dict> = unsafe { Retained::cast_unchecked(plist.downcast::<NSMutableDictionary>().ok()?) };
    if let Some(id) = plist.objectForKey(ns!("assetID")) {
        return Some(Choice::Clip { id: id.downcast::<NSString>().ok()?.to_string(), name: String::new() });
    }
    let link = child(&plist, ns!("url"))?.objectForKey(ns!("relative"))?.downcast::<NSString>().ok()?;
    Some(Choice::Picture(PathBuf::from(NSURL::URLWithString(&link)?.path()?.to_string())))
}

fn put(node: &Dict, choice: &Choice) -> Result<()> {
    let (provider, settings) = match choice {
        Choice::Clip { id, .. } => ("com.apple.wallpaper.choice.aerials", dict(&[("assetID", &NSString::from_str(id))])),
        Choice::Picture(path) => {
            let link = url(path).absoluteString().ok_or_else(|| odd("the path"))?;
            ("com.apple.wallpaper.choice.image", dict(&[("type", ns!("imageFile")), ("url", &dict(&[("relative", &link)]))]))
        }
    };
    let settings = plist_data(&settings)?;
    let entry = dict(&[
        ("Provider", &NSString::from_str(provider)),
        ("Files", &list(&[])),
        ("Configuration", &settings),
    ]);
    let content = child(node, ns!("Content")).ok_or_else(|| odd("the wallpaper file"))?;
    content.insert(ns!("Choices"), &*list(&[&entry]) as &AnyObject);
    content.insert(ns!("Shuffle"), ns!("$null") as &AnyObject);
    for key in [ns!("LastSet"), ns!("LastUse")] {
        node.insert(key, &*NSDate::now() as &AnyObject);
    }
    Ok(())
}

/// macOS reads its files again when these start, which they do by themselves.
fn reload() {
    let _ = std::process::Command::new("/usr/bin/killall")
        .args(["WallpaperAgent", "WallpaperAerialsExtension"])
        .stderr(std::process::Stdio::null())
        .status();
}

/// Whether any display or Space shows something of Wisp.
pub fn active() -> bool {
    let mut found = false;
    if let Ok(store) = read_plist(&store_file()) {
        each(&store, "", &mut |d, key, _| found |= child(d, key).and_then(|n| choice_in(&n)).is_some_and(|c| c.is_ours()));
    }
    found
}

/// Shows `choice` on the lock screen, and behind Wisp's own windows, on every display and Space.
pub fn show(choice: &Choice, wanted: &dyn Fn() -> bool) -> Result<()> {
    let _guard = STORE.lock();
    if !wanted() {
        return Ok(());
    }
    let clip = match choice {
        Choice::Clip { id, name } => Some((id.as_str(), name.as_str())),
        Choice::Picture(_) => None,
    };
    let store = read_plist(&store_file())?;
    let (mut all, mut others) = (0, 0);
    each(&store, "", &mut |d, key, _| {
        all += 1;
        others += !child(d, key).and_then(|n| choice_in(&n)).is_some_and(|c| c.same(choice)) as usize;
    });
    if all == 0 {
        return Err(odd("the wallpaper file"));
    }
    // macOS downloads its catalog anew now and then, without the clip.
    let listed = clip.is_none_or(|(id, _)| std::fs::read_to_string(catalog_file()).is_ok_and(|s| s.contains(id)));
    if others == 0 && listed {
        return Ok(());
    }
    if clip.is_some() {
        list_in_catalog(clip)?;
    }
    if others > 0 {
        if !before().exists() {
            std::fs::create_dir_all(art_dir())?;
            std::fs::copy(store_file(), before())?;
        }
        let mut result = Ok(());
        each(&store, "", &mut |d, key, _| {
            if let (Some(node), Ok(())) = (child(d, key), &result) {
                result = put(&node, choice);
            }
        });
        result?;
        write(&store_file(), &*plist_data(&store)?)?;
    }
    if clip.is_none() {
        let _ = list_in_catalog(None);
    }
    reload();
    clean(clip.map(|(id, _)| id), clip.is_none());
    Ok(())
}

/// Forgets what was chosen before Wisp, so `restore` uses its `picture` everywhere.
pub fn forget_before() {
    let _ = std::fs::remove_file(before());
}

/// Puts back what each display and Space showed before Wisp, or else `picture`.
pub fn restore(picture: Option<&Path>) -> Result<()> {
    let _guard = STORE.lock();
    let store = read_plist(&store_file())?;
    let mut old = std::collections::HashMap::new();
    if let Ok(before) = read_plist(&before()) {
        each(&before, "", &mut |d, key, path| {
            if let Some(node) = child(d, key).filter(|n| !choice_in(n).is_some_and(|c| c.is_ours())) {
                old.insert(path.to_string(), node);
            }
        });
    }
    let picture = picture.filter(|p| p.exists()).map(|p| Choice::Picture(p.to_path_buf()));
    let mut changed = false;
    let mut result = Ok(());
    each(&store, "", &mut |d, key, path| {
        let Some(node) = child(d, key).filter(|n| choice_in(n).is_some_and(|c| c.is_ours())) else { return };
        if let Some(old) = old.get(path) {
            d.insert(key, &**old as &AnyObject);
            changed = true;
        } else if let (Some(picture), Ok(())) = (&picture, &result) {
            result = put(&node, picture);
            changed = true;
        }
    });
    result?;
    if changed {
        write(&store_file(), &*plist_data(&store)?)?;
        list_in_catalog(None)?;
        reload();
        clean(None, false);
    }
    forget_before();
    Ok(())
}
