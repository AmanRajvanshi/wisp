<p align="center">
  <img src="docs/banner.webp" alt="Aurora, one of Wisp's built-in wallpapers, slowly moving" width="100%">
</p>

<h1 align="center">Wisp</h1>

<p align="center">
  <b>Tiny live wallpapers for macOS and Windows.</b><br>
  48 calm, moving scenes in light and dark, or any video or picture of your own.
</p>

<p align="center">
  <a href="../../releases/latest"><b>Download</b></a> ·
  <a href="#wallpapers">Wallpapers</a> ·
  <a href="#install">Install</a> ·
  <a href="#build-it-yourself">Build it</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/mac-dark.webp">
    <img src="docs/mac-light.webp" alt="The Wisp window on a Mac: settings on the left, a gallery of wallpapers on the right" width="820">
  </picture>
</p>

## Why Wisp

- **Tiny.** The Windows app is a single file of about 120 KB. The Mac app is about 1 MB. Neither bundles a browser or a video player; they use what the system already has.
- **Light on power.** The graphics chip does the drawing, and motion on the desktop stops when a window covers it, the screen is locked or the display is off. It can also pause on battery.
- **Follows light and dark mode.** Every built-in wallpaper has both versions and fades from one to the other.
- **A lock screen of its own.** Show the same wallpaper there or a different one. On macOS 26 and later it moves.
- **Your own files too.** Play a video behind your icons, always muted and looping, or set a picture.
- **Stays out of the way.** It lives in the menu bar or tray and can start when you sign in.

## Wallpapers

All 48, each split between its light and dark version:

<p align="center">
  <img src="docs/wallpapers.webp" alt="All 48 built-in wallpapers, each shown half in light mode and half in dark mode" width="100%">
</p>

They come in five groups: Landscapes, Water, Sky, Shapes and Abstract.

## Install

Get the file for your computer from the [latest release](../../releases/latest):

| Download | For |
|---|---|
| `Wisp-mac.zip` | Mac, Intel and Apple Silicon, macOS 10.13 or later |
| `Wisp-x64.exe` | Most Windows 10 and 11 PCs |
| `Wisp-arm64.exe` | Windows on ARM |

**Mac:** unzip it, move Wisp to Applications, then open it.

**Windows:** there is no installer. Put the file somewhere permanent, then open it.

> [!NOTE]
> Wisp is not signed by a registered developer yet, so your computer warns you the first time.
> On a Mac, allow it under **System Settings > Privacy & Security > Open Anyway**.
> On Windows, choose **More info > Run anyway**.

## Use

Open Wisp, or click its icon in the menu bar or tray, and pick a wallpaper. Right-click the icon for a quick menu. Closing the window leaves the wallpaper running; **Quit Wisp** stops it.

<p align="center">
  <img src="docs/windows-dark.webp" alt="The Wisp window on Windows in dark mode" width="820">
</p>

### Lock screen

Switch from **Desktop** to **Lock Screen** at the top left of the window, then pick a wallpaper or choose a file. **Same as Desktop** undoes that.

| | What the lock screen shows |
|---|---|
| **macOS 26 or later** | A moving wallpaper. The first time, Wisp needs a few seconds to prepare it. Videos are used up to their first minute |
| **Older macOS** | A still picture |
| **Windows** | A still picture, because Windows allows no motion there. Turn on **Moving screen saver** to have the wallpaper move before that: it starts when the PC is idle, or from Wisp's tray menu, and Windows asks you to sign in when it ends |

On a Mac, the lock screen always shows the system wallpaper. So Wisp puts your lock screen there and draws the desktop over it. If you quit Wisp, you see the lock screen's wallpaper on the desktop too; choose **Same as Desktop** and **Remove** first to get your earlier wallpaper back. Apple offers no official way to add a moving one, so a macOS update may turn it into a still picture.

### Settings

| Setting | What it does |
|---|---|
| Choose file | Uses your own video or picture |
| Pause on battery | Stops the motion while unplugged |
| Start at login / Start with Windows | Opens Wisp in the background when you sign in. On by default |
| Show on lock screen (Windows) | Puts the wallpaper on the lock screen |
| Moving screen saver (Windows) | Shows the lock screen's wallpaper, moving, when the PC is idle |

| | Videos | Pictures |
|---|---|---|
| **Mac** | mp4, mov, m4v | jpg, png, heic, tiff, bmp, gif, webp |
| **Windows** | mp4, mov, m4v, wmv, avi, mkv, webm | jpg, png, bmp, gif, tiff |

H.264 `.mp4` files are the safest choice. Whether others play depends on the codecs your system has. Pictures, including GIFs, are shown still.

## Build it yourself

Wisp is written in Rust and needs [rustup](https://rustup.rs).

```sh
# Mac app, on a Mac
rustup target add x86_64-apple-darwin aarch64-apple-darwin
./tools/build-mac.sh

# Windows apps, from any system with a Unix shell; Visual Studio is not needed
rustup target add x86_64-pc-windows-msvc aarch64-pc-windows-msvc
./tools/build-win.sh
```

The results go to `dist/`.

| File | What is in it |
|---|---|
| [`src/art.rs`](src/art.rs) | The wallpapers: a few soft shapes each, and how they move |
| [`src/art.shader`](src/art.shader) | The shader that draws them on both systems |
| [`src/mac.rs`](src/mac.rs) | The Mac app: AppKit, Metal and AVFoundation |
| [`src/aerial.rs`](src/aerial.rs) | The moving lock screen on macOS |
| [`src/win.rs`](src/win.rs) | The Windows app: Win32, Direct3D 11 and Media Foundation |
| [`src/window.rs`](src/window.rs) | The Windows app's window |
| [`src/saver.rs`](src/saver.rs) | The Windows screen saver |

To add a wallpaper, add a `Scene` to `SCENES` in `src/art.rs` and raise the count in its type. Both apps pick it up.
