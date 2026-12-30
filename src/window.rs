//! The Windows app window: every built-in wallpaper on the right, settings on the left.
//! It is made when opened and freed when closed. The controls are ordinary buttons that this file
//! paints, so the keyboard and screen readers work as usual.
use super::*;

// Sizes at 96 dpi.
const SIDE: i32 = 232;
const TILE: i32 = 200; // least width; tiles grow to fill the row
const GAP: i32 = 12;
const MARGIN: i32 = 24; // around the gallery; the scroll bar is in the right one
const BAR: i32 = 14; // width of the scroll bar's place, of which the bar itself takes the middle
const HEADING: i32 = 36;
const NAME_ROOM: i32 = 34; // around the picture: a ring, and the name below
const CONTROL: usize = 1000; // control ids are menu ids plus this; lower ones are Enter and Esc

/// Menu id, name, and place in the settings: left, top (from the bottom, if negative) and width.
const BUTTONS: [(usize, &str, i32, i32, i32); 10] = [
    (TAB_DESKTOP, "Desktop", 20, 16, 94),
    (TAB_LOCK, "Lock screen", 118, 16, 94),
    (1, "Choose file…", 20, 128, 192),
    (2, "Pause", 20, 168, 92),
    (3, "Remove", 120, 168, 92),
    (7, "Show on lock screen", 20, 224, 192),
    (9, "Moving screen saver", 20, 260, 192),
    (4, "Pause on battery", 20, 296, 192),
    (5, "Start with Windows", 20, 332, 192),
    (6, "Quit Wisp", 20, -52, 192),
];
const BUTTON_HEIGHT: i32 = 32;
// What the buttons and the gallery are about. Not in the menu.
const TAB_DESKTOP: usize = 20;
const TAB_LOCK: usize = 21;

pub struct Ui {
    pub hwnd: HWND,
    panel: HWND,
    dpi: i32,
    dark: bool,
    for_lock: bool, // choosing for the lock screen
    sizing: bool, // the user is dragging the border
    scroll: i32,
    drag: Option<i32>, // where the scroll bar was grabbed, from its top
    fonts: [HFONT; 4], // normal, bold, heading, title
    previews: Vec<Preview>,
}

/// A small picture of a scene, made when it first scrolls into view.
#[derive(Clone, Default)]
struct Preview {
    w: usize,
    h: usize,
    bmp: Vec<u8>,
}

struct Colors {
    back: u32,
    line: u32,
    button: u32,
    pressed: u32,
    off: u32, // a switch, or the scroll bar
    text: u32,
    dim: u32,
    accent: u32,
}
const LIGHT: Colors = Colors { back: 0xFFFFFF, line: 0xEBEBEB, button: 0xF2F2F2, pressed: 0xE2E2E2, off: 0xC6C6C6, text: 0x1A1A1A, dim: 0x6B6B6B, accent: 0x1F6FEB };
const DARK: Colors = Colors { back: 0x000000, line: 0x1F1F1F, button: 0x1C1C1C, pressed: 0x2E2E2E, off: 0x454545, text: 0xF2F2F2, dim: 0x9A9A9A, accent: 0x4C8DFF };

impl Ui {
    fn px(&self, n: i32) -> i32 {
        n * self.dpi / 96
    }
    fn colors(&self) -> &'static Colors {
        if self.dark { &DARK } else { &LIGHT }
    }
}

fn ui() -> Option<&'static mut Ui> {
    st().ui.as_mut()
}

// ---- drawing ---------------------------------------------------------------------

/// An off-screen picture of one control, so nothing flickers and round corners can be smooth.
struct Sheet {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    pixels: *mut u32, // 0xRRGGBB, top row first
    w: i32,
    h: i32,
}

impl Sheet {
    unsafe fn new(like: HDC, w: i32, h: i32, fill: u32) -> Option<Self> {
        let mut info: BITMAPINFO = zeroed();
        info.bmiHeader.biSize = size_of_val(&info.bmiHeader) as u32;
        info.bmiHeader.biWidth = w;
        info.bmiHeader.biHeight = -h;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut bits: Ptr = null_mut();
        let bitmap = CreateDIBSection(Some(like), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let dc = CreateCompatibleDC(Some(like));
        let old = SelectObject(dc, HGDIOBJ(bitmap.0));
        let pixels = bits as *mut u32;
        for i in 0..(w * h) as usize {
            *pixels.add(i) = fill;
        }
        Some(Self { dc, bitmap, old, pixels, w, h })
    }

    /// Fills a rounded rectangle; `color` gets the position within it. Call before `text`.
    unsafe fn round(&mut self, (x, y, w, h): (i32, i32, i32, i32), radius: i32, color: impl Fn(i32, i32) -> u32) {
        let r = radius as f32;
        for py in y.max(0)..(y + h).min(self.h) {
            for px in x.max(0)..(x + w).min(self.w) {
                let far = |p: i32, size: i32| ((p as f32 + 0.5) - size as f32 / 2.0).abs() - size as f32 / 2.0 + r;
                let (qx, qy) = (far(px - x, w), far(py - y, h));
                let mut cover = 1.0;
                if qx > 0.0 && qy > 0.0 {
                    cover = ((r * r - qx * qx - qy * qy) / (2.0 * r) + 0.5).clamp(0.0, 1.0);
                }
                let at = self.pixels.add((py * self.w + px) as usize);
                let (new, old) = (color(px - x, py - y), *at);
                let mix = |shift: u32| {
                    let (a, b) = ((old >> shift & 0xFF) as f32, (new >> shift & 0xFF) as f32);
                    ((a + (b - a) * cover + 0.5) as u32) << shift
                };
                *at = mix(16) | mix(8) | mix(0);
            }
        }
    }

    unsafe fn text(&self, text: &str, (x, y, w, h): (i32, i32, i32, i32), font: HFONT, color: u32, center: bool) {
        draw_text(self.dc, text, (x, y, w, h), font, color, center);
    }

    unsafe fn finish(self, to: HDC, x: i32, y: i32) {
        let _ = GdiFlush();
        let _ = BitBlt(to, x, y, self.w, self.h, Some(self.dc), 0, 0, SRCCOPY);
        SelectObject(self.dc, self.old);
        let _ = DeleteDC(self.dc);
        let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
    }
}

fn colorref(c: u32) -> COLORREF {
    COLORREF((c & 0xFF) << 16 | c & 0xFF00 | c >> 16)
}

unsafe fn draw_text(dc: HDC, text: &str, (x, y, w, h): (i32, i32, i32, i32), font: HFONT, color: u32, center: bool) {
    let mut text: Vec<u16> = text.encode_utf16().collect();
    let mut r = RECT { left: x, top: y, right: x + w, bottom: y + h };
    let old = SelectObject(dc, HGDIOBJ(font.0));
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, colorref(color));
    let flags = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS;
    DrawTextW(dc, &mut text, &mut r, if center { flags | DT_CENTER } else { flags });
    SelectObject(dc, old);
}

unsafe fn fill(dc: HDC, r: &RECT, color: u32) {
    let brush = CreateSolidBrush(colorref(color));
    FillRect(dc, r, brush);
    let _ = DeleteObject(HGDIOBJ(brush.0));
}

/// The built-in wallpaper to mark in the gallery.
unsafe fn chosen_art(ui: &Ui) -> Option<&'static art::Scene> {
    if ui.for_lock { lock_scene() } else { current_art() }
}

/// What button `id` says at the moment.
fn label(ui: &Ui, id: usize, name: &'static str) -> &'static str {
    match id {
        2 if st().paused => "Resume",
        3 if ui.for_lock => "Same as desktop",
        _ => name,
    }
}

unsafe fn is_on(id: usize) -> Option<bool> {
    match id {
        7 => Some(reg_flag(w!("Lock"))),
        4 => Some(reg_flag(w!("Battery"))),
        5 => Some(is_autostart()),
        9 => Some(saver::is_on()),
        _ => None,
    }
}

unsafe fn draw_control(d: &DRAWITEMSTRUCT) {
    let Some(ui) = ui() else { return };
    let id = (d.CtlID as usize).wrapping_sub(CONTROL);
    let (c, w, h) = (ui.colors(), d.rcItem.right, d.rcItem.bottom);
    let tile = id.checked_sub(MENU_ART).and_then(|i| Some((i, art::SCENES.get(i)?)));
    let has = |state: ODS_FLAGS| d.itemState.0 & state.0 != 0;
    let (pressed, focus) = (has(ODS_SELECTED), has(ODS_FOCUS) && !has(ODS_NOFOCUSRECT));
    let back = c.back;
    let Some(mut sheet) = Sheet::new(d.hDC, w, h, back) else { return };
    let ring = ui.px(2).max(2);
    let inside = |by: i32, h: i32| (by, by, w - 2 * by, h - 2 * by);

    if let Some((i, scene)) = tile {
        let chosen = chosen_art(ui).is_some_and(|s| s.name == scene.name);
        let edge = ui.px(4);
        let framed = h - ui.px(NAME_ROOM) + 2 * edge;
        if chosen || focus {
            sheet.round(inside(0, framed), ui.px(12), |_, _| if focus { c.text } else { c.accent });
            sheet.round(inside(ring, framed), ui.px(12) - ring, |_, _| back);
        }
        let (x, y, pw, ph) = inside(edge, framed);
        let (dark, sizing) = (ui.dark, ui.sizing);
        let p = &mut ui.previews[i];
        if p.bmp.is_empty() || !sizing && (p.w, p.h) != (pw as usize, ph as usize) {
            *p = Preview { w: pw as usize, h: ph as usize, bmp: Vec::new() };
            art::draw(scene, dark, 0.0, p.w, p.h, &mut |row| {
                p.bmp.extend_from_slice(row);
                true
            });
        }
        let (p, stride) = (&ui.previews[i], (ui.previews[i].w * 3 + 3) & !3);
        sheet.round((x, y, pw, ph), ui.px(8), |px, py| {
            // Stretched only while the window is being resized. The bottom row comes first.
            let (sx, sy) = (px as usize * p.w / pw as usize, py as usize * p.h / ph as usize);
            let at = 54 + (p.h - 1 - sy) * stride + sx * 3;
            let color = (p.bmp[at + 2] as u32) << 16 | (p.bmp[at + 1] as u32) << 8 | p.bmp[at] as u32;
            if pressed { color >> 1 & 0x7F7F7F } else { color }
        });
        sheet.text(scene.name, (edge, framed, w - 2 * edge, ui.px(20)), ui.fonts[chosen as usize], if chosen { c.text } else { c.dim }, false);
    } else if let Some(&(_, name, ..)) = BUTTONS.iter().find(|b| b.0 == id) {
        let radius = ui.px(6);
        if focus {
            sheet.round((0, 0, w, h), radius, |_, _| c.text);
            sheet.round(inside(ring, h), radius - ring, |_, _| back);
        }
        if let Some(on) = is_on(id) {
            let (sw, sh, knob) = (ui.px(34), ui.px(20), ui.px(14));
            let (x, y) = (w - sw - ui.px(4), (h - sh) / 2);
            sheet.round((x, y, sw, sh), sh / 2, |_, _| if on { c.accent } else { c.off });
            let inset = (sh - knob) / 2;
            let kx = if on { x + sw - knob - inset } else { x + inset };
            sheet.round((kx, y + inset, knob, knob), knob / 2, |_, _| 0xFFFFFF);
            sheet.text(name, (ui.px(4), 0, x - ui.px(6), h), ui.fonts[0], c.text, false);
        } else {
            let tab = matches!(id, TAB_DESKTOP | TAB_LOCK);
            let plain = id == 6 || tab && (id == TAB_LOCK) != ui.for_lock; // just its name
            if !plain || pressed {
                let by = if focus { 2 * ring } else { 0 };
                sheet.round(inside(by, h), radius, |_, _| if pressed { c.pressed } else { c.button });
            }
            sheet.text(label(ui, id, name), (0, 0, w, h), ui.fonts[0], if plain || has(ODS_DISABLED) { c.dim } else { c.text }, true);
        }
    }
    sheet.finish(d.hDC, d.rcItem.left, d.rcItem.top);
}

/// The backgrounds and the text that is not part of a button.
unsafe fn paint(hwnd: HWND) {
    let mut p: PAINTSTRUCT = zeroed();
    let dc = BeginPaint(hwnd, &mut p);
    if let Some(ui) = ui() {
        let c = ui.colors();
        if hwnd == ui.panel {
            fill(dc, &p.rcPaint, c.back);
            arrange(ui, |place, (x, y, w, h)| {
                if let Place::Heading(name) = place {
                    draw_text(dc, name, (x + ui.px(4), y, w, h), ui.fonts[2], c.text, false);
                }
            });
            if let Some((x, y, w, h)) = thumb(ui) {
                if let Some(mut sheet) = Sheet::new(dc, w, h, c.back) {
                    sheet.round((0, 0, w, h), w / 2, |_, _| if ui.drag.is_some() { c.dim } else { c.off });
                    sheet.finish(dc, x, y);
                }
            }
        } else {
            fill(dc, &p.rcPaint, c.back);
            let mut line = RECT::default();
            let _ = GetClientRect(hwnd, &mut line);
            (line.left, line.right) = (ui.px(SIDE) - 1, ui.px(SIDE));
            fill(dc, &line, c.line);
            let file = if ui.for_lock { own_lock() } else { st().path.clone() };
            let file = String::from_utf16_lossy(file.strip_suffix(&[0]).unwrap_or(&[]));
            let live = !st().screens.is_empty();
            let now = match chosen_art(ui) {
                _ if ui.for_lock && file.is_empty() => "Same as desktop",
                Some(scene) => scene.name,
                None if !ui.for_lock && !live => "System wallpaper",
                None => file.rsplit(['\\', '/']).next().unwrap_or(""),
            };
            let state = match (live, current_art()) {
                _ if ui.for_lock => if reg_flag(w!("Lock")) { "Still picture" } else { "Off" },
                (true, _) if st().paused => "Paused",
                (true, _) => "Live",
                (false, Some(_)) => "Still image",
                (false, None) => "Pick one to get started",
            };
            let line = |y: i32, h: i32| (ui.px(24), ui.px(y), ui.px(SIDE - 44), ui.px(h));
            draw_text(dc, now, line(64, 28), ui.fonts[3], c.text, false);
            draw_text(dc, state, line(92, 20), ui.fonts[0], c.dim, false);
        }
    }
    let _ = EndPaint(hwnd, &p);
}

// ---- layout ----------------------------------------------------------------------

enum Place {
    Heading(&'static str),
    Tile(usize),
}

/// Works out where everything in the gallery is. Returns the height of it all.
unsafe fn arrange(ui: &Ui, mut each: impl FnMut(Place, (i32, i32, i32, i32))) -> i32 {
    let mut r = RECT::default();
    let _ = GetClientRect(ui.panel, &mut r);
    let (gap, left, room) = (ui.px(GAP), ui.px(MARGIN - 4), r.right - 2 * ui.px(MARGIN - 4)); // 4 for the ring
    let columns = ((room + gap) / (ui.px(TILE) + gap)).max(1);
    let w = ((room + gap) / columns - gap).max(ui.px(40));
    let h = (w - 2 * ui.px(4)) * 5 / 8 + ui.px(NAME_ROOM);
    let mut y = ui.px(14) - ui.scroll;
    for group in art::GROUPS {
        each(Place::Heading(group), (left, y, room, ui.px(HEADING)));
        y += ui.px(HEADING);
        let mut n = 0;
        for (i, _) in art::SCENES.iter().enumerate().filter(|(_, s)| s.group == group) {
            each(Place::Tile(i), (left + n % columns * (w + gap), y + n / columns * (h + ui.px(6)), w, h));
            n += 1;
        }
        y += (n + columns - 1) / columns * (h + ui.px(6)) + ui.px(10);
    }
    y + ui.scroll
}

/// Height of the panel, and of everything in it.
unsafe fn heights(ui: &Ui) -> (i32, i32) {
    let mut r = RECT::default();
    let _ = GetClientRect(ui.panel, &mut r);
    (r.bottom, arrange(ui, |_, _| {}))
}

/// The scroll bar, which is drawn here because the one of Windows is white in a dark window on some
/// versions. None if everything fits.
unsafe fn thumb(ui: &Ui) -> Option<(i32, i32, i32, i32)> {
    let mut r = RECT::default();
    let _ = GetClientRect(ui.panel, &mut r);
    let (seen, all) = heights(ui);
    if all <= seen {
        return None;
    }
    let (w, inset) = (ui.px(6), ui.px(4));
    let track = seen - 2 * inset;
    let h = (track * seen / all).max(ui.px(40)).min(track);
    Some((r.right - (ui.px(BAR) + w) / 2, inset + (track - h) * ui.scroll / (all - seen), w, h))
}

unsafe fn redraw_bar(ui: &Ui) {
    let mut r = RECT::default();
    let _ = GetClientRect(ui.panel, &mut r);
    r.left = r.right - ui.px(BAR);
    let _ = RedrawWindow(Some(ui.panel), Some(&r), None, RDW_INVALIDATE);
}

unsafe fn move_to(hwnd: HWND, (x, y, w, h): (i32, i32, i32, i32)) {
    let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
}

unsafe fn lay_out_side() {
    let Some(ui) = ui() else { return };
    let mut r = RECT::default();
    let _ = GetClientRect(ui.hwnd, &mut r);
    for (id, _, x, y, w) in BUTTONS {
        let (x, w) = if id == 3 && ui.for_lock { (20, 192) } else { (x, w) }; // no Pause beside it
        let y = if y < 0 { r.bottom + ui.px(y) } else { ui.px(y) };
        if let Ok(button) = GetDlgItem(Some(ui.hwnd), (CONTROL + id) as i32) {
            move_to(button, (ui.px(x), y, ui.px(w), ui.px(BUTTON_HEIGHT)));
        }
    }
    move_to(ui.panel, (ui.px(SIDE), 0, (r.right - ui.px(SIDE)).max(0), r.bottom));
    let _ = RedrawWindow(Some(ui.hwnd), None, None, RDW_INVALIDATE);
}

unsafe fn place_tiles(ui: &Ui) {
    arrange(ui, |place, at| {
        if let Place::Tile(i) = place {
            if let Ok(tile) = GetDlgItem(Some(ui.panel), (CONTROL + MENU_ART + i) as i32) {
                move_to(tile, at);
            }
        }
    });
}

unsafe fn lay_out_gallery() {
    let Some(ui) = ui() else { return };
    let (seen, all) = heights(ui);
    ui.scroll = ui.scroll.min(all - seen).max(0);
    place_tiles(ui);
    let _ = RedrawWindow(Some(ui.panel), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN);
}

unsafe fn scroll_to(y: i32) {
    let Some(ui) = ui() else { return };
    let (seen, all) = heights(ui);
    let y = y.min(all - seen).max(0);
    let by = ui.scroll - y;
    if by == 0 {
        return;
    }
    ui.scroll = y;
    let panel = ui.panel;
    let mut r = RECT::default();
    let _ = GetClientRect(panel, &mut r);
    r.right -= ui.px(BAR); // the scroll bar moves by itself
    ScrollWindowEx(panel, 0, by, Some(&r), Some(&r), None, None, SW_SCROLLCHILDREN | SW_INVALIDATE);
    place_tiles(ui); // that moved only the tiles in view
    redraw_bar(ui);
    // Now, or tiles would stay blank for as long as the mouse keeps moving.
    let _ = RedrawWindow(Some(panel), None, None, RDW_UPDATENOW | RDW_ALLCHILDREN);
}

/// Scrolls just enough to show a tile.
unsafe fn reveal(wanted: usize) {
    let Some(ui) = ui() else { return };
    let mut r = RECT::default();
    let _ = GetClientRect(ui.panel, &mut r);
    let mut to = ui.scroll;
    arrange(ui, |place, (_, y, _, h)| {
        if matches!(place, Place::Tile(i) if i == wanted) {
            if y < 0 {
                to += y - ui.px(GAP);
            } else if y + h > r.bottom {
                to += y + h - r.bottom + ui.px(GAP);
            }
        }
    });
    scroll_to(to);
}

// ---- the window --------------------------------------------------------------------

unsafe fn make_fonts(dpi: i32) -> [HFONT; 4] {
    [(13, 400), (13, 600), (16, 600), (20, 600)].map(|(size, weight)| {
        // Default character set, precision and pitch; 5 = ClearType.
        CreateFontW(-size * dpi / 96, 0, 0, 0, weight, 0, 0, 0, FONT_CHARSET(1), FONT_OUTPUT_PRECISION(0), FONT_CLIP_PRECISION(0), FONT_QUALITY(5), 0, w!("Segoe UI"))
    })
}

unsafe fn free_fonts(fonts: [HFONT; 4]) {
    for font in fonts {
        let _ = DeleteObject(HGDIOBJ(font.0));
    }
}

/// Takes over the light or dark mode, also for the title bar.
pub unsafe fn update_theme() {
    let Some(ui) = ui() else { return };
    ui.dark = is_dark();
    ui.previews.fill(Preview::default());
    let (hwnd, dark, back) = (ui.hwnd, ui.dark, colorref(ui.colors().back));
    let flag = BOOL::from(dark);
    let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, addr_of!(flag) as _, 4);
    // One surface with the rest of the window. Windows 11 only; others ignore it.
    let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, addr_of!(back) as _, 4);
    refresh();
}

/// Shows the present choices, if the window is open.
pub unsafe fn refresh() {
    let Some(ui) = ui() else { return };
    let (hwnd, live, art) = (ui.hwnd, !st().screens.is_empty(), current_art().is_some());
    for (id, name, ..) in BUTTONS {
        let Ok(button) = GetDlgItem(Some(hwnd), (CONTROL + id) as i32) else { continue };
        // The text is not shown, but screen readers say it.
        let text = match is_on(id) {
            Some(on) => format!("{name}, {}", if on { "on" } else { "off" }),
            None if id == if ui.for_lock { TAB_LOCK } else { TAB_DESKTOP } => format!("{name}, selected"),
            None => String::from(label(ui, id, name)),
        };
        let _ = SetWindowTextW(button, PCWSTR(wide(&text).as_ptr()));
        let shown = match id {
            2 => !ui.for_lock && (live || art),
            3 if ui.for_lock => !own_lock().is_empty(),
            3 => live || art,
            _ => true,
        };
        let enabled = shown && (id != 2 || live);
        let _ = ShowWindow(button, if shown { SW_SHOWNA } else { SW_HIDE });
        if !enabled && GetFocus() == button {
            let _ = SetFocus(GetDlgItem(Some(hwnd), CONTROL as i32 + 1).ok()); // keep the keyboard working
        }
        let _ = EnableWindow(button, enabled);
    }
    let _ = RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN);
}

/// Carries out a click. Unlike in the menu, it may be about the lock screen.
unsafe fn press(id: usize) {
    let Some(ui) = ui() else { return };
    match id {
        TAB_DESKTOP | TAB_LOCK => {
            ui.for_lock = id == TAB_LOCK;
            lay_out_side();
        }
        1 if ui.for_lock => {
            if let Some(file) = ask_for_file() {
                set_lock(&file);
            }
        }
        3 if ui.for_lock => set_lock(&[]),
        _ if ui.for_lock && id >= MENU_ART => {
            if let Some(scene) = art::SCENES.get(id - MENU_ART) {
                set_lock(&wide(&format!("{ART}{}", scene.name)));
            }
        }
        _ => return act(id),
    }
    refresh();
}

pub unsafe fn open() {
    if let Some(ui) = ui() {
        let hwnd = ui.hwnd;
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
        return;
    }
    let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
    let Ok(hwnd) = CreateWindowExW(WINDOW_EX_STYLE(0), w!("WispWindow"), NAME, WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
        CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT, None, None, Some(instance), None) else { return };
    let button = |parent: HWND, id: usize, name: &str| {
        let style = WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE((BS_OWNERDRAW | BS_NOTIFY) as u32);
        let _ = CreateWindowExW(WINDOW_EX_STYLE(0), w!("BUTTON"), PCWSTR(wide(name).as_ptr()), style, 0, 0, 0, 0,
            Some(parent), Some(HMENU((CONTROL + id) as _)), Some(instance), None);
    };
    for (id, name, ..) in BUTTONS {
        button(hwnd, id, name);
    }
    let Ok(panel) = CreateWindowExW(WS_EX_CONTROLPARENT, w!("WispWindow"), None, WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN,
        0, 0, 0, 0, Some(hwnd), None, Some(instance), None) else {
        let _ = DestroyWindow(hwnd);
        return;
    };
    for group in art::GROUPS {
        for (i, scene) in art::SCENES.iter().enumerate().filter(|(_, s)| s.group == group) {
            button(panel, MENU_ART + i, scene.name); // in the order shown, which the Tab key follows
        }
    }
    let dpi = GetDpiForWindow(hwnd) as i32;
    st().ui = Some(Ui {
        hwnd,
        panel,
        dpi,
        dark: false,
        for_lock: false,
        sizing: false,
        scroll: 0,
        drag: None,
        fonts: make_fonts(dpi),
        previews: alloc::vec![Preview::default(); art::SCENES.len()],
    });
    update_theme();
    let (w, h) = (SIDE + 3 * TILE + 2 * GAP + 2 * MARGIN + 16, 680);
    let _ = SetWindowPos(hwnd, None, 0, 0, w * dpi / 96, h * dpi / 96, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
    lay_out_side();
    lay_out_gallery();
    if let Some(i) = current_art().and_then(|a| art::SCENES.iter().position(|s| s.name == a.name)) {
        reveal(i);
    }
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
    let _ = SetFocus(GetDlgItem(Some(hwnd), CONTROL as i32 + 1).ok());
}

/// Serves the window and, inside it, the scrolling panel.
pub unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(ui) = ui() else { return DefWindowProcW(hwnd, msg, wp, lp) };
    let is_panel = hwnd == ui.panel;
    match msg {
        WM_PAINT => paint(hwnd),
        WM_ERASEBKGND => return LRESULT(1),
        WM_DRAWITEM => {
            draw_control(&*(lp.0 as *const DRAWITEMSTRUCT));
            return LRESULT(1);
        }
        WM_SIZE if is_panel => lay_out_gallery(),
        WM_SIZE => lay_out_side(),
        WM_ENTERSIZEMOVE => ui.sizing = true,
        WM_EXITSIZEMOVE => {
            ui.sizing = false;
            refresh(); // until now the old pictures were stretched
        }
        WM_GETMINMAXINFO if !is_panel => {
            (*(lp.0 as *mut MINMAXINFO)).ptMinTrackSize = POINT { x: ui.px(SIDE + TILE + 2 * MARGIN + 16), y: ui.px(460) };
        }
        WM_DPICHANGED => {
            ui.dpi = (wp.0 & 0xFFFF) as i32;
            free_fonts(core::mem::replace(&mut ui.fonts, make_fonts(ui.dpi)));
            let r = *(lp.0 as *const RECT);
            move_to(hwnd, (r.left, r.top, r.right - r.left, r.bottom - r.top));
            lay_out_side();
            lay_out_gallery();
        }
        WM_LBUTTONDOWN if is_panel => {
            let (x, y) = (lp.0 as u16 as i16 as i32, (lp.0 >> 16) as u16 as i16 as i32);
            if let Some((_, top, _, h)) = thumb(ui).filter(|t| x >= t.0 - ui.px(4)) {
                if y >= top && y < top + h {
                    ui.drag = Some(y - top);
                    SetCapture(hwnd);
                    redraw_bar(ui);
                } else {
                    let page = heights(ui).0 - ui.px(48);
                    scroll_to(ui.scroll + if y < top { -page } else { page });
                }
            }
        }
        WM_MOUSEMOVE if is_panel => {
            if let (Some(grab), Some((.., h))) = (ui.drag, thumb(ui)) {
                let y = (lp.0 >> 16) as u16 as i16 as i32 - grab - ui.px(4);
                let (seen, all) = heights(ui);
                scroll_to(y * (all - seen) / (seen - 2 * ui.px(4) - h).max(1));
            }
        }
        WM_LBUTTONUP if is_panel => {
            let _ = ReleaseCapture();
        }
        WM_CAPTURECHANGED if is_panel => {
            ui.drag = None;
            redraw_bar(ui);
        }
        // Reaches the window when the pointer or the focus is elsewhere in it.
        WM_MOUSEWHEEL => scroll_to(ui.scroll - (wp.0 >> 16) as u16 as i16 as i32 * ui.px(120) / 120),
        WM_SETCURSOR if wp.0 as Ptr != hwnd.0 && wp.0 as Ptr != ui.panel.0 => {
            SetCursor(LoadCursorW(None, IDC_HAND).ok());
            return LRESULT(1);
        }
        WM_COMMAND => {
            let (id, code) = (wp.0 & 0xFFFF, (wp.0 >> 16) as u32);
            match id {
                1 => {
                    let _ = PostMessageW(Some(GetFocus()), BM_CLICK, WPARAM(0), LPARAM(0)); // Enter
                }
                2 => {
                    let _ = PostMessageW(Some(ui.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)); // Esc
                }
                _ if id < CONTROL => {}
                // The second of two quick clicks arrives as a double click.
                _ if code == BN_CLICKED || code == BN_DOUBLECLICKED => press(id - CONTROL),
                // Reached with the keyboard. Not by mouse: the tile would move away from under it.
                _ if code == BN_SETFOCUS && is_panel && GetKeyState(VK_LBUTTON.0 as i32) >= 0 => reveal(id - CONTROL - MENU_ART),
                _ => {}
            }
        }
        WM_DESTROY if !is_panel => {
            if let Some(ui) = st().ui.take() {
                free_fonts(ui.fonts);
            }
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}
