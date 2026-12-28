//! Built-in wallpapers: a few soft shapes that move slowly, in light or dark colours.
//! `frame` works out where everything is at a given moment. The GPU draws that with `shader`;
//! `draw` makes the still image that sits underneath. Shared by both backends: no std, no maths library.
extern crate alloc;
use alloc::{format, string::String, vec, vec::Vec};

/// Part of the cached file names; bump it whenever a design changes.
pub const VERSION: u32 = 3;
/// The screen is split into this many columns to place the wavy lines.
pub const COLUMNS: u32 = 192;

/// Enough for motion this slow to look smooth, as long as the frames are evenly spaced.
pub const FPS: f64 = 30.0;
/// Every frame makes the system redraw the whole screen. So a wallpaper moves for this many seconds
/// once someone looks at the desktop, then eases to a stop and costs nothing.
const LIVELY_FOR: f64 = 60.0;

type Pair = [u32; 2]; // 0xRRGGBB, top and bottom

#[derive(Clone, Copy)]
enum Kind {
    /// Glow fading out from (x, y); radii a, b.
    Blob,
    /// Circle at (x, y); radius a.
    Disc,
    /// Outline of a circle at (x, y); outer radius a, line width `thick`.
    Ring,
    /// Rounded box at (x, y); half width a, half height b, corner radius `thick`, turned by `tilt` radians.
    Bar,
    /// Everything below a wavy line; height y, phase x, amplitude a, frequency b.
    Hill,
    /// Sheet hanging from a wavy line: sharp at the line, fading out over `thick` (upwards if negative).
    /// Otherwise as Hill, plus tilt.
    Ribbon,
}

/// Units are screen heights: x runs from the centre, y from the top.
struct Shape {
    kind: Kind,
    x: f32,
    y: f32,
    a: f32,
    b: f32,
    tilt: f32,
    thick: f32,
    alpha: f32,
    light: Pair,
    dark: Pair,
}

pub struct Scene {
    pub name: &'static str,
    /// One of `GROUPS`.
    pub group: &'static str,
    light: [u32; 3], // background: top, middle, bottom
    dark: [u32; 3],
    /// How far shapes wander, in screen heights.
    drift: f32,
    /// How fast wavy lines travel, in radians per second.
    flow: f32,
    /// How much circles swell and shrink, in screen heights, or bars sway, in radians.
    pulse: f32,
    shapes: &'static [Shape],
}

const fn blob(x: f32, y: f32, a: f32, b: f32, light: u32, dark: u32, alpha: f32) -> Shape {
    Shape { kind: Kind::Blob, x, y, a, b, tilt: 0.0, thick: 0.0, alpha, light: [light, light], dark: [dark, dark] }
}
const fn disc(x: f32, y: f32, a: f32, light: Pair, dark: Pair, alpha: f32) -> Shape {
    Shape { kind: Kind::Disc, x, y, a, b: 0.0, tilt: 0.0, thick: 0.0, alpha, light, dark }
}
const fn ring(x: f32, y: f32, a: f32, thick: f32, light: Pair, dark: Pair, alpha: f32) -> Shape {
    Shape { kind: Kind::Ring, x, y, a, b: 0.0, tilt: 0.0, thick, alpha, light, dark }
}
#[allow(clippy::too_many_arguments)]
const fn bar(x: f32, y: f32, a: f32, b: f32, thick: f32, tilt: f32, light: Pair, dark: Pair, alpha: f32) -> Shape {
    Shape { kind: Kind::Bar, x, y, a, b, tilt, thick, alpha, light, dark }
}
const fn hill(y: f32, a: f32, b: f32, x: f32, light: Pair, dark: Pair) -> Shape {
    Shape { kind: Kind::Hill, x, y, a, b, tilt: 0.0, thick: 0.0, alpha: 1.0, light, dark }
}
#[allow(clippy::too_many_arguments)]
const fn ribbon(y: f32, a: f32, b: f32, x: f32, tilt: f32, thick: f32, light: u32, dark: u32, alpha: f32) -> Shape {
    Shape { kind: Kind::Ribbon, x, y, a, b, tilt, thick, alpha, light: [light, light], dark: [dark, dark] }
}

/// Submenus, in order.
pub const GROUPS: [&str; 5] = ["Landscapes", "Water", "Sky", "Shapes", "Abstract"];

pub static SCENES: [Scene; 48] = [
    Scene {
        name: "Dawn",
        group: "Landscapes",
        light: [0xFFE9D6, 0xFFD3CC, 0xF4BFD6],
        dark: [0x17193A, 0x3B2756, 0x8A4468],
        drift: 0.014,
        flow: 0.14,
        pulse: 0.004,
        shapes: &[
            blob(0.0, 0.56, 0.75, 0.6, 0xFFF3DC, 0xC4607A, 0.6),
            disc(0.0, 0.54, 0.17, [0xFFFAEC, 0xFFAF98], [0xFFC49A, 0xE8688A], 1.0),
            hill(0.70, 0.012, 2.2, 0.6, [0xF3B4CC, 0xDDA3D2], [0x5A2F60, 0x2C1C48]),
            hill(0.82, 0.016, 2.8, 2.4, [0xDDA0CB, 0xB994D6], [0x3A2352, 0x17132F]),
        ],
    },
    Scene {
        name: "Dunes",
        group: "Landscapes",
        light: [0xFDF0DC, 0xFCE2C8, 0xF9D2B4],
        dark: [0x1A1B33, 0x2B2442, 0x4A3050],
        drift: 0.010,
        flow: 0.07,
        pulse: 0.000,
        shapes: &[
            disc(0.42, 0.25, 0.065, [0xFFFFFF, 0xFFE9C4], [0xFFF1DC, 0xF5CFA8], 1.0),
            hill(0.50, 0.050, 2.4, 0.4, [0xF9CDA8, 0xF3A98E], [0x6B3F5A, 0x43294C]),
            hill(0.62, 0.060, 2.0, 2.6, [0xF6B592, 0xEA8F85], [0x54304F, 0x30203F]),
            hill(0.76, 0.055, 2.6, 4.4, [0xEE9C86, 0xD87888], [0x3D2443, 0x201730]),
            hill(0.90, 0.045, 1.8, 0.9, [0xDD8389, 0xB9668C], [0x291A35, 0x130F20]),
        ],
    },
    Scene {
        name: "Tide",
        group: "Water",
        light: [0xF1FAF6, 0xD9F2EE, 0xBFE8E8],
        dark: [0x0B1428, 0x0F2238, 0x14344A],
        drift: 0.022,
        flow: 0.30,
        pulse: 0.000,
        shapes: &[
            hill(0.46, 0.035, 3.2, 0.0, [0xB4E6E1, 0x8FD5DC], [0x17465C, 0x123750]),
            hill(0.58, 0.040, 2.7, 1.7, [0x93D8DB, 0x6DBFD6], [0x14506A, 0x10385A]),
            hill(0.71, 0.040, 3.0, 3.5, [0x74C3DA, 0x569FD0], [0x123F63, 0x0D2A4C]),
            hill(0.85, 0.035, 2.4, 5.2, [0x5FA7D6, 0x4C7FC4], [0x0E2C4F, 0x091833]),
        ],
    },
    Scene {
        name: "Aurora",
        group: "Sky",
        light: [0xE8F4FF, 0xEAF0FF, 0xF6EEFF],
        dark: [0x080D20, 0x0C1530, 0x141B3C],
        drift: 0.050,
        flow: 0.24,
        pulse: 0.000,
        shapes: &[
            ribbon(0.80, 0.050, 2.6, 4.0, -0.16, -0.62, 0xC3A2FA, 0x7A48C6, 0.80),
            ribbon(0.62, 0.065, 2.4, 2.2, -0.12, -0.52, 0x86C2FB, 0x2F7BD6, 0.80),
            ribbon(0.44, 0.060, 3.0, 0.3, -0.18, -0.42, 0x84E3BF, 0x25C79C, 0.85),
        ],
    },
    Scene {
        name: "Bloom",
        group: "Abstract",
        light: [0xFFEDE6, 0xFCE3EE, 0xEFE0FB],
        dark: [0x3A1D48, 0x361F52, 0x2A2256],
        drift: 0.260,
        flow: 0.00,
        pulse: 0.000,
        shapes: &[
            blob(-0.62, 0.12, 1.05, 0.95, 0xFFBC9C, 0xC04E6C, 0.95),
            blob(0.60, 0.05, 1.00, 0.85, 0xFFDC82, 0xC4684C, 0.85),
            blob(0.70, 0.95, 1.10, 0.95, 0xAAB4FF, 0x3F4CB8, 0.95),
            blob(-0.45, 1.05, 1.05, 0.85, 0xFF9CC4, 0x8A3398, 0.90),
            disc(-0.16, 0.42, 0.24, [0xFFFFFF, 0xFFB7A8], [0xFFA58C, 0xC04E7C], 0.55),
            disc(0.16, 0.42, 0.24, [0xFFFFFF, 0xFFD58A], [0xFFC27A, 0xC4585C], 0.50),
            disc(0.0, 0.66, 0.24, [0xFFFFFF, 0xB9A6FF], [0xC58CF0, 0x4C46C0], 0.55),
        ],
    },
    Scene {
        name: "Rainbow",
        group: "Shapes",
        light: [0xFFF8EE, 0xFFF3E6, 0xFFEEDF],
        dark: [0x171627, 0x1A182B, 0x1E1B30],
        drift: 0.000,
        flow: 0.00,
        pulse: 0.016,
        shapes: &[
            disc(0.0, 1.06, 0.80, [0xFFB3A7, 0xFFB3A7], [0xB9566A, 0xB9566A], 1.0),
            disc(0.0, 1.06, 0.69, [0xFFCFA0, 0xFFCFA0], [0xC07A52, 0xC07A52], 1.0),
            disc(0.0, 1.06, 0.58, [0xFFE9A8, 0xFFE9A8], [0xB99C58, 0xB99C58], 1.0),
            disc(0.0, 1.06, 0.47, [0xBFE6C3, 0xBFE6C3], [0x4F8F7C, 0x4F8F7C], 1.0),
            disc(0.0, 1.06, 0.36, [0xAFD5F5, 0xAFD5F5], [0x46709F, 0x46709F], 1.0),
            disc(0.0, 1.06, 0.25, [0xCFBFF3, 0xCFBFF3], [0x64528F, 0x64528F], 1.0),
        ],
    },
    Scene {
        name: "Silk",
        group: "Abstract",
        light: [0xFFE3EC, 0xF1DCFA, 0xD9E0FF],
        dark: [0x24123A, 0x1D1741, 0x101B40],
        drift: 0.040,
        flow: 0.20,
        pulse: 0.000,
        shapes: &[
            ribbon(0.05, 0.09, 2.0, 0.0, 0.55, 0.60, 0xFFA3BC, 0xB03C80, 0.90),
            ribbon(0.32, 0.09, 2.1, 0.6, 0.52, 0.60, 0xFFD0B8, 0xD0587E, 0.90),
            ribbon(0.60, 0.09, 1.9, 1.2, 0.55, 0.60, 0xBC92F5, 0x6A40CC, 0.92),
            ribbon(0.88, 0.09, 2.0, 1.8, 0.50, 0.60, 0x86B2FF, 0x2C66D0, 0.95),
        ],
    },
    Scene {
        name: "Pebbles",
        group: "Shapes",
        light: [0xF4F1FB, 0xF0EFFA, 0xEAF0FA],
        dark: [0x14152A, 0x15182E, 0x141C32],
        drift: 0.050,
        flow: 0.00,
        pulse: 0.006,
        shapes: &[
            disc(-0.34, 0.44, 0.27, [0xFFC2A8, 0xFF9DB0], [0xD9705F, 0x9C3F70], 0.88),
            disc(0.04, 0.60, 0.21, [0xFFE3A0, 0xFFC58F], [0xD9A050, 0xB06048], 0.80),
            disc(0.36, 0.41, 0.24, [0xA9E3DA, 0x8EC3F2], [0x2F9A94, 0x2C5A9E], 0.82),
            disc(0.22, 0.79, 0.09, [0xD5BFFA, 0xB3A5F2], [0x8060C4, 0x54429C], 0.90),
        ],
    },
    Scene {
        name: "Meadow",
        group: "Landscapes",
        light: [0xDDF1FB, 0xEAF6EE, 0xFBF6DA],
        dark: [0x0D1830, 0x14283E, 0x1D3C46],
        drift: 0.012,
        flow: 0.09,
        pulse: 0.000,
        shapes: &[
            disc(-0.40, 0.29, 0.080, [0xFFF0B0, 0xFFD98A], [0xF4F0DC, 0xD5DCD8], 1.0),
            hill(0.55, 0.050, 2.0, 3.6, [0xCDEBBD, 0xA9DBB0], [0x255450, 0x1A3E44]),
            hill(0.68, 0.055, 2.3, 1.0, [0xB0DDA3, 0x83C6A0], [0x1E4A44, 0x143338]),
            hill(0.82, 0.050, 1.9, 5.0, [0x8CCB9A, 0x5FAE97], [0x173A38, 0x0D2229]),
        ],
    },
    Scene {
        name: "Halo",
        group: "Sky",
        light: [0xEAF3FF, 0xF0EBFF, 0xFFEAF3],
        dark: [0x0B0C1C, 0x0E0E22, 0x120F26],
        drift: 0.170,
        flow: 0.00,
        pulse: 0.010,
        shapes: &[
            blob(-0.22, 0.32, 0.72, 0.66, 0x9CCBFF, 0x2F6FE0, 0.85),
            blob(0.25, 0.36, 0.70, 0.66, 0xD0A8FF, 0x8A3FD8, 0.80),
            blob(0.05, 0.76, 0.76, 0.60, 0xFFA9C4, 0xE0487F, 0.80),
            disc(0.0, 0.50, 0.235, [0xEEF3FF, 0xFFEFF6], [0x0D0D20, 0x120F26], 1.0),
        ],
    },
    Scene {
        name: "Alpine",
        group: "Landscapes",
        light: [0xE3EEF9, 0xEAF2FA, 0xF6F4F0],
        dark: [0x0B1226, 0x121D38, 0x22304F],
        drift: 0.01,
        flow: 0.05,
        pulse: 0.0,
        shapes: &[
            disc(0.38, 0.22, 0.06, [0xFFFFFF, 0xFFE9C9], [0xF7F4E8, 0xD6DCEA], 1.0),
            hill(0.48, 0.085, 3.3, 0.8, [0xBDD2E8, 0xA7C0DB], [0x30466E, 0x283B5E]),
            hill(0.6, 0.075, 2.8, 2.9, [0x9DB8D5, 0x87A5C8], [0x243657, 0x1C2A47]),
            hill(0.73, 0.065, 3.5, 4.6, [0x7E9DC3, 0x688BB6], [0x182540, 0x101A30]),
            hill(0.87, 0.05, 2.5, 1.2, [0x5E83B0, 0x53739B], [0x0C1529, 0x0B1224]),
        ],
    },
    Scene {
        name: "Mist",
        group: "Landscapes",
        light: [0xF1F3F5, 0xE9EDF1, 0xDFE5EA],
        dark: [0x14181F, 0x1A2029, 0x222A35],
        drift: 0.012,
        flow: 0.05,
        pulse: 0.0,
        shapes: &[
            hill(0.48, 0.085, 3.3, 0.8, [0xD8DFE6, 0xC6D0D9], [0x313B49, 0x29323E]),
            hill(0.6, 0.075, 2.8, 2.9, [0xBFC9D4, 0xADBAC7], [0x262E3A, 0x1E252F]),
            hill(0.73, 0.065, 3.5, 4.6, [0xA5B4C2, 0x94A4B5], [0x1A212A, 0x121820]),
            hill(0.87, 0.05, 2.5, 1.2, [0x8C9EB0, 0x7B8B9B], [0x0F141B, 0x0D1218]),
        ],
    },
    Scene {
        name: "Canyon",
        group: "Landscapes",
        light: [0xFFEBD6, 0xFFD9B8, 0xFFC59C],
        dark: [0x1E1424, 0x3A1E30, 0x6A2F3A],
        drift: 0.01,
        flow: 0.04,
        pulse: 0.0,
        shapes: &[
            disc(-0.34, 0.38, 0.13, [0xFFF8E6, 0xFFD29A], [0xFFC08A, 0xE06A5A], 1.0),
            hill(0.52, 0.045, 2.2, 0.9, [0xF4A880, 0xE29271], [0x7F3C40, 0x693236]),
            hill(0.63, 0.05, 1.9, 3.3, [0xDB886A, 0xC9725B], [0x602D32, 0x4A2229]),
            hill(0.75, 0.05, 2.4, 5.0, [0xC16855, 0xB05246], [0x411E25, 0x2B141B]),
            hill(0.88, 0.04, 2.0, 1.6, [0xA8483F, 0x943F37], [0x220F17, 0x1E0D14]),
        ],
    },
    Scene {
        name: "Savanna",
        group: "Landscapes",
        light: [0xFFF3D2, 0xFFE2A8, 0xFFCB80],
        dark: [0x1A1626, 0x3B2530, 0x7A4430],
        drift: 0.012,
        flow: 0.05,
        pulse: 0.004,
        shapes: &[
            disc(0.26, 0.52, 0.21, [0xFFFAE4, 0xFFB654], [0xFFC878, 0xE0683C], 1.0),
            hill(0.7, 0.018, 2.0, 0.8, [0xE6A552, 0xBB783A], [0x5A3426, 0x2E1C19]),
            hill(0.83, 0.022, 2.6, 3.0, [0xA9652F, 0x955929], [0x1B1113, 0x180F11]),
        ],
    },
    Scene {
        name: "Lavender",
        group: "Landscapes",
        light: [0xF6EFFF, 0xF1E3FB, 0xFCE6EE],
        dark: [0x16122E, 0x241B45, 0x3F2A5C],
        drift: 0.01,
        flow: 0.08,
        pulse: 0.0,
        shapes: &[
            disc(-0.42, 0.24, 0.07, [0xFFFDF2, 0xFFE0C8], [0xF6EEDC, 0xCDBFE6], 1.0),
            hill(0.52, 0.045, 2.2, 0.9, [0xD2BBF2, 0xBDA6E6], [0x4E3E82, 0x41336F]),
            hill(0.63, 0.05, 1.9, 3.3, [0xB59CE1, 0xA087D6], [0x3B2F67, 0x2E2454]),
            hill(0.75, 0.05, 2.4, 5.0, [0x977ED1, 0x8368C5], [0x291F4B, 0x1C1538]),
            hill(0.88, 0.04, 2.0, 1.6, [0x7A5FC0, 0x6B54A9], [0x161030, 0x130E2A]),
        ],
    },
    Scene {
        name: "Autumn",
        group: "Landscapes",
        light: [0xFDF5E8, 0xFCE9D0, 0xF8DAB4],
        dark: [0x1C1518, 0x2F1F20, 0x4F2F26],
        drift: 0.01,
        flow: 0.05,
        pulse: 0.0,
        shapes: &[
            disc(0.44, 0.27, 0.08, [0xFFFFFF, 0xFFDFA8], [0xFFE0B0, 0xE89A5C], 1.0),
            hill(0.52, 0.045, 2.2, 0.9, [0xF3BD74, 0xE4A363], [0x7F492A, 0x693C23]),
            hill(0.63, 0.05, 1.9, 3.3, [0xDD975C, 0xCE7D4C], [0x603621, 0x4A291A]),
            hill(0.75, 0.05, 2.4, 5.0, [0xC87245, 0xB85734], [0x412417, 0x2B1711]),
            hill(0.88, 0.04, 2.0, 1.6, [0xB24C2D, 0x9D4328], [0x22110E, 0x1E0F0C]),
        ],
    },
    Scene {
        name: "Tundra",
        group: "Landscapes",
        light: [0xE6F3F4, 0xEFF7F4, 0xFBF7EC],
        dark: [0x0C1A22, 0x12262E, 0x1E3A3E],
        drift: 0.01,
        flow: 0.05,
        pulse: 0.0,
        shapes: &[
            disc(0.12, 0.26, 0.055, [0xFFFFFF, 0xFFF0CC], [0xF4F4E6, 0xC8DCD8], 1.0),
            hill(0.48, 0.085, 3.3, 0.8, [0xCBE2DE, 0xB3D0CE], [0x2E5256, 0x264549]),
            hill(0.6, 0.075, 2.8, 2.9, [0xA9C8C7, 0x92B6B7], [0x223F44, 0x1A3237]),
            hill(0.73, 0.065, 3.5, 4.6, [0x88AEB1, 0x709CA1], [0x172C31, 0x0E1F24]),
            hill(0.87, 0.05, 2.5, 1.2, [0x66949A, 0x5A8288], [0x0B191F, 0x0A161B]),
        ],
    },
    Scene {
        name: "Vineyard",
        group: "Landscapes",
        light: [0xFFF2E8, 0xFDE9DC, 0xF5E7CF],
        dark: [0x18162A, 0x2A2238, 0x4A3442],
        drift: 0.01,
        flow: 0.06,
        pulse: 0.0,
        shapes: &[
            disc(-0.18, 0.3, 0.09, [0xFFFBEA, 0xFFCFA2], [0xFFD9A8, 0xE08A6C], 1.0),
            hill(0.52, 0.045, 2.2, 0.9, [0xD0D696, 0xB7C384], [0x4A5B3E, 0x3D4C35]),
            hill(0.63, 0.05, 1.9, 3.3, [0xACBB7D, 0x93A86B], [0x374631, 0x2A3727]),
            hill(0.75, 0.05, 2.4, 5.0, [0x889F63, 0x6F8C52], [0x253023, 0x18211A]),
            hill(0.88, 0.04, 2.0, 1.6, [0x64844A, 0x587441], [0x121B16, 0x101813]),
        ],
    },
    Scene {
        name: "Moonrise",
        group: "Landscapes",
        light: [0xDCE6FA, 0xE9E4FA, 0xF9E6EE],
        dark: [0x070B1C, 0x10163A, 0x2A2860],
        drift: 0.016,
        flow: 0.08,
        pulse: 0.003,
        shapes: &[
            blob(0.0, 0.36, 0.7, 0.55, 0xFFFFFF, 0x5A5AB8, 0.6),
            disc(0.0, 0.36, 0.16, [0xFFFFFF, 0xE9DDF6], [0xFBF6E6, 0xC4BFE4], 1.0),
            hill(0.66, 0.03, 2.4, 0.6, [0xB4BEE8, 0x99A4D8], [0x2C3670, 0x202755]),
            hill(0.78, 0.035, 2.0, 2.8, [0x8D98D1, 0x727EC1], [0x1A2149, 0x0E122E]),
            hill(0.89, 0.03, 2.7, 5.0, [0x6673BA, 0x5A65A4], [0x090C22, 0x080B1E]),
        ],
    },
    Scene {
        name: "Lagoon",
        group: "Water",
        light: [0xEAFCF7, 0xD8F7EF, 0xBFF0E6],
        dark: [0x06201F, 0x0A2E2E, 0x0F3F3E],
        drift: 0.02,
        flow: 0.28,
        pulse: 0.0,
        shapes: &[
            hill(0.47, 0.03, 3.4, 0.5, [0x9DE8D8, 0x83D9CB], [0x1B7068, 0x165E57]),
            hill(0.59, 0.036, 2.8, 2.3, [0x78D2C5, 0x5FC3B8], [0x145650, 0x0F433F]),
            hill(0.72, 0.038, 3.1, 4.0, [0x54BDB3, 0x3AAEA6], [0x0D3B38, 0x082927]),
            hill(0.86, 0.032, 2.5, 5.6, [0x2FA7A0, 0x29938D], [0x062120, 0x051D1C]),
        ],
    },
    Scene {
        name: "Coral",
        group: "Water",
        light: [0xFFF3EE, 0xFFE7DF, 0xFFD8D0],
        dark: [0x2A1220, 0x3E182A, 0x5A2234],
        drift: 0.02,
        flow: 0.26,
        pulse: 0.0,
        shapes: &[
            hill(0.47, 0.03, 3.4, 0.5, [0xFFBDAE, 0xF9A7A2], [0xA04456, 0x843748]),
            hill(0.59, 0.036, 2.8, 2.3, [0xF69E9D, 0xF08891], [0x783243, 0x5C2535]),
            hill(0.72, 0.038, 3.1, 4.0, [0xED7F8B, 0xE7697F], [0x50202F, 0x341322]),
            hill(0.86, 0.032, 2.5, 5.6, [0xE4607A, 0xC9546B], [0x280E1C, 0x230C19]),
        ],
    },
    Scene {
        name: "Deep",
        group: "Water",
        light: [0xDCEAFF, 0xC4DBFB, 0xA9C9F6],
        dark: [0x040A1C, 0x071330, 0x0B1F4A],
        drift: 0.02,
        flow: 0.24,
        pulse: 0.0,
        shapes: &[
            hill(0.47, 0.03, 3.4, 0.5, [0x8CB4EF, 0x759CDE], [0x164288, 0x12356F]),
            hill(0.59, 0.036, 2.8, 2.3, [0x6C92D7, 0x557BC7], [0x102F65, 0x0C224C]),
            hill(0.72, 0.038, 3.1, 4.0, [0x4B71C0, 0x3559AF], [0x0A1D41, 0x061029]),
            hill(0.86, 0.032, 2.5, 5.6, [0x2B4FA8, 0x264694], [0x040A1E, 0x04091A]),
        ],
    },
    Scene {
        name: "Shore",
        group: "Water",
        light: [0xE6F7FB, 0xDAF2F9, 0xCDECF5],
        dark: [0x0A1A2A, 0x0F2638, 0x163448],
        drift: 0.03,
        flow: 0.22,
        pulse: 0.0,
        shapes: &[
            hill(0.4, 0.022, 3.2, 0.4, [0x9ADAE8, 0x6BC2DA], [0x1F627A, 0x174D66]),
            hill(0.56, 0.028, 2.8, 2.2, [0x6FC6DC, 0x8ED6E2], [0x174D66, 0x216A80]),
            hill(0.735, 0.03, 2.3, 4.0, [0xFFFFFF, 0xF4FBFB], [0x8FB4BE, 0x6F98A6]),
            hill(0.765, 0.032, 2.3, 4.1, [0xFBE9C9, 0xF0D2A2], [0x6B5A4A, 0x3E342E]),
        ],
    },
    Scene {
        name: "Glacier",
        group: "Water",
        light: [0xF6FBFF, 0xE9F5FC, 0xDAEEF9],
        dark: [0x0C1822, 0x112436, 0x18344C],
        drift: 0.012,
        flow: 0.06,
        pulse: 0.0,
        shapes: &[
            hill(0.44, 0.09, 3.0, 1.8, [0xD2EAF7, 0xBCDCF0], [0x33607E, 0x2A506A]),
            hill(0.58, 0.08, 3.5, 3.9, [0xB2D7ED, 0x9CC9E5], [0x264962, 0x1C394E]),
            hill(0.72, 0.07, 2.7, 0.3, [0x92C3E2, 0x7CB6DB], [0x183346, 0x0F2332]),
            hill(0.87, 0.05, 3.2, 2.4, [0x72B0D8, 0x649BBE], [0x0B1C2A, 0x0A1925]),
        ],
    },
    Scene {
        name: "Harbor",
        group: "Water",
        light: [0xFFEBDC, 0xFFD9CF, 0xF8C8D3],
        dark: [0x1B1636, 0x3B2352, 0x7C3D62],
        drift: 0.016,
        flow: 0.22,
        pulse: 0.003,
        shapes: &[
            disc(0.0, 0.5, 0.16, [0xFFFBEE, 0xFFB08E], [0xFFC890, 0xF0697A], 1.0),
            hill(0.6, 0.014, 3.0, 0.2, [0xE8AAC6, 0xCB9DC4], [0x64407C, 0x51356B]),
            hill(0.7, 0.018, 2.6, 2.0, [0xBE97C3, 0xA18AC0], [0x493163, 0x362652]),
            hill(0.81, 0.02, 3.2, 3.8, [0x9485BF, 0x7778BD], [0x2E214B, 0x1B1739]),
            hill(0.92, 0.018, 2.5, 5.3, [0x6A72BC, 0x5D64A5], [0x131232, 0x11102C]),
        ],
    },
    Scene {
        name: "Eclipse",
        group: "Sky",
        light: [0xF8F2EA, 0xF7EDE4, 0xF4E6DE],
        dark: [0x07070F, 0x0A0912, 0x0C0A14],
        drift: 0.004,
        flow: 0.0,
        pulse: 0.004,
        shapes: &[
            blob(0.0, 0.5, 0.62, 0.62, 0xFFC27E, 0xF07A35, 0.85),
            disc(0.0, 0.5, 0.222, [0xFFF6E2, 0xFFE3B4], [0xFFE9C4, 0xFFB56A], 1.0),
            disc(0.006, 0.503, 0.212, [0x5E5874, 0x3D3852], [0x0B0A14, 0x100D18], 1.0),
        ],
    },
    Scene {
        name: "Sunset",
        group: "Sky",
        light: [0xFFE6CC, 0xFFCFB4, 0xFAB2AE],
        dark: [0x2A1640, 0x6A2A58, 0xC2505A],
        drift: 0.01,
        flow: 0.1,
        pulse: 0.01,
        shapes: &[
            disc(0.0, 0.6, 0.5, [0xFFF4E0, 0xFFF4E0], [0xFF9A78, 0xFF9A78], 0.2),
            disc(0.0, 0.6, 0.38, [0xFFF4E0, 0xFFF4E0], [0xFFA47C, 0xFFA47C], 0.26),
            disc(0.0, 0.6, 0.26, [0xFFF6E4, 0xFFF6E4], [0xFFB284, 0xFFB284], 0.36),
            disc(0.0, 0.6, 0.15, [0xFFFDF2, 0xFFE6B8], [0xFFE0AE, 0xFFB27C], 1.0),
            hill(0.76, 0.014, 2.4, 1.0, [0xE98FA0, 0xC2709C], [0x5A2350, 0x240F30]),
        ],
    },
    Scene {
        name: "Twilight",
        group: "Sky",
        light: [0xE6E6FF, 0xF4DFF4, 0xFFE3D4],
        dark: [0x0D1030, 0x2C1F55, 0x7A3F70],
        drift: 0.01,
        flow: 0.08,
        pulse: 0.0,
        shapes: &[
            disc(0.48, 0.2, 0.038, [0xFFFFFF, 0xFFF0DA], [0xFFF8E8, 0xE6D8F0], 1.0),
            disc(0.36, 0.31, 0.005, [0xFFFFFF, 0xFFFFFF], [0xFFFFFF, 0xFFFFFF], 0.9),
            disc(-0.4, 0.18, 0.004, [0xFFFFFF, 0xFFFFFF], [0xFFFFFF, 0xFFFFFF], 0.8),
            disc(-0.12, 0.27, 0.003, [0xFFFFFF, 0xFFFFFF], [0xFFFFFF, 0xFFFFFF], 0.8),
            hill(0.74, 0.03, 2.2, 0.4, [0xC9AEDD, 0xA58CCB], [0x3A2559, 0x1E153A]),
            hill(0.86, 0.03, 2.7, 2.7, [0xA48BCB, 0x7E6FB4], [0x20173E, 0x0E0B20]),
        ],
    },
    Scene {
        name: "Polar",
        group: "Sky",
        light: [0xEAF7F4, 0xEEF3FC, 0xF7EEFA],
        dark: [0x050B18, 0x08142A, 0x0E2036],
        drift: 0.03,
        flow: 0.22,
        pulse: 0.0,
        shapes: &[
            ribbon(0.62, 0.06, 2.7, 3.0, 0.14, -0.55, 0xF0A2D6, 0xB83C98, 0.75),
            ribbon(0.52, 0.07, 2.3, 0.8, 0.18, -0.46, 0x86E2BC, 0x25C08A, 0.85),
            hill(0.76, 0.05, 2.9, 1.4, [0xCFE2EE, 0xA7C6DC], [0x12283C, 0x0A1828]),
            hill(0.88, 0.04, 2.3, 4.2, [0xA7C6DC, 0x7FA8C8], [0x0A1726, 0x050B14]),
        ],
    },
    Scene {
        name: "Nebula",
        group: "Sky",
        light: [0xF5EFFF, 0xEEEDFF, 0xE8F2FF],
        dark: [0x090616, 0x0E0A22, 0x0B1026],
        drift: 0.14,
        flow: 0.0,
        pulse: 0.0005,
        shapes: &[
            blob(-0.4, 0.35, 0.8, 0.55, 0xD9B6FF, 0x6A2CA8, 0.8),
            blob(0.42, 0.6, 0.85, 0.6, 0xA9CBFF, 0x1F4FAE, 0.8),
            blob(0.05, 0.8, 0.6, 0.4, 0xFFB7D6, 0xA82E78, 0.7),
            disc(-0.52, 0.62, 0.005, [0x8E7CD0, 0x8E7CD0], [0xFFFFFF, 0xFFFFFF], 0.9),
            disc(0.22, 0.2, 0.007, [0x8E7CD0, 0x8E7CD0], [0xFFFFFF, 0xFFFFFF], 0.95),
            disc(0.58, 0.3, 0.004, [0x7C8CD0, 0x7C8CD0], [0xFFFFFF, 0xFFFFFF], 0.8),
            disc(-0.15, 0.44, 0.0035, [0x8E7CD0, 0x8E7CD0], [0xFFFFFF, 0xFFFFFF], 0.8),
            disc(0.3, 0.8, 0.0045, [0x7C8CD0, 0x7C8CD0], [0xFFFFFF, 0xFFFFFF], 0.8),
        ],
    },
    Scene {
        name: "Planet",
        group: "Sky",
        light: [0xF1F2FC, 0xEDEFFA, 0xE8ECF9],
        dark: [0x080A18, 0x0B0D1E, 0x0F1026],
        drift: 0.012,
        flow: 0.0,
        pulse: 0.002,
        shapes: &[
            disc(0.3, 1.08, 0.8, [0xFFD9CC, 0xFFD9CC], [0xE07A70, 0xE07A70], 0.28),
            disc(0.3, 1.08, 0.76, [0xFCD0BC, 0xDB7E9C], [0xE58672, 0x4A2350], 1.0),
            disc(-0.42, 0.26, 0.075, [0xFFFFFF, 0xCBD2EE], [0xE9E6F4, 0x8A86B4], 1.0),
            disc(-0.05, 0.14, 0.016, [0xBFC8EC, 0xA5B0E0], [0xB9C4EE, 0x7F8AC4], 1.0),
        ],
    },
    Scene {
        name: "Horizon",
        group: "Sky",
        light: [0xEAF2FF, 0xDCE9FF, 0xD0E0FF],
        dark: [0x03050E, 0x050A1A, 0x08122C],
        drift: 0.008,
        flow: 0.0,
        pulse: 0.004,
        shapes: &[
            disc(0.0, 2.36, 1.8, [0xFFFFFF, 0xFFFFFF], [0x2A6CF0, 0x2A6CF0], 0.22),
            disc(0.0, 2.36, 1.75, [0xFFFFFF, 0xFFFFFF], [0x4C96FF, 0x4C96FF], 0.35),
            disc(0.0, 2.36, 1.71, [0xFFFFFF, 0xFFFFFF], [0xBFE2FF, 0xBFE2FF], 0.95),
            disc(0.0, 2.37, 1.705, [0x8FB6F4, 0x5E8CE0], [0x0A1836, 0x04060F], 1.0),
        ],
    },
    Scene {
        name: "Bauhaus",
        group: "Shapes",
        light: [0xF8F2E7, 0xF7F0E4, 0xF5EDE0],
        dark: [0x1B1A20, 0x1C1B22, 0x1E1C24],
        drift: 0.012,
        flow: 0.0,
        pulse: 0.0,
        shapes: &[
            bar(-0.42, 0.5, 0.165, 0.165, 0.012, 0.0, [0xE8644A, 0xE8644A], [0xC9503A, 0xC9503A], 1.0),
            disc(0.0, 0.5, 0.165, [0xF4BC4B, 0xF4BC4B], [0xD9A03A, 0xD9A03A], 1.0),
            bar(0.42, 0.5, 0.125, 0.125, 0.012, core::f32::consts::FRAC_PI_4, [0x3F7CC4, 0x3F7CC4], [0x3A6FB0, 0x3A6FB0], 1.0),
        ],
    },
    Scene {
        name: "Orbit",
        group: "Shapes",
        light: [0xF3F1FB, 0xEFEFFA, 0xEAEDF9],
        dark: [0x0F1022, 0x111328, 0x13162E],
        drift: 0.012,
        flow: 0.0,
        pulse: 0.006,
        shapes: &[
            ring(0.0, 0.5, 0.4, 0.004, [0xB9B6E2, 0xB9B6E2], [0x4A4C86, 0x4A4C86], 1.0),
            ring(0.0, 0.5, 0.29, 0.004, [0xA6A6DC, 0xA6A6DC], [0x5C5EA0, 0x5C5EA0], 1.0),
            ring(0.0, 0.5, 0.18, 0.004, [0x9496D4, 0x9496D4], [0x7072BA, 0x7072BA], 1.0),
            disc(0.0, 0.5, 0.085, [0xFFC9A6, 0xFF9A9A], [0xFFB27E, 0xE0607A], 1.0),
            disc(0.4, 0.48, 0.03, [0x9FD8E8, 0x74B4E2], [0x54B4C8, 0x3A78B8], 1.0),
            disc(-0.2, 0.29, 0.02, [0xD8B8F6, 0xB094EC], [0xA682E0, 0x6A50B4], 1.0),
            disc(-0.1, 0.645, 0.013, [0xFFD88A, 0xFFD88A], [0xE8B45C, 0xE8B45C], 1.0),
        ],
    },
    Scene {
        name: "Ripple",
        group: "Shapes",
        light: [0xEAF4FF, 0xE4F0FE, 0xDDEBFC],
        dark: [0x0B1730, 0x0C1A36, 0x0E1E3E],
        drift: 0.0,
        flow: 0.0,
        pulse: 0.018,
        shapes: &[
            ring(0.0, 0.5, 0.1, 0.03, [0x5E9BEA, 0x5E9BEA], [0x5AA0F0, 0x5AA0F0], 1.0),
            ring(0.0, 0.5, 0.18, 0.03, [0x71A7ED, 0x71A7ED], [0x4E8CD5, 0x4E8CD5], 1.0),
            ring(0.0, 0.5, 0.26, 0.03, [0x84B3EF, 0x84B3EF], [0x4378B9, 0x4378B9], 1.0),
            ring(0.0, 0.5, 0.34, 0.03, [0x96BEF2, 0x96BEF2], [0x37649E, 0x37649E], 1.0),
            ring(0.0, 0.5, 0.42, 0.03, [0xA9CAF5, 0xA9CAF5], [0x2B5083, 0x2B5083], 1.0),
            ring(0.0, 0.5, 0.5, 0.03, [0xBCD6F7, 0xBCD6F7], [0x203C67, 0x203C67], 1.0),
            ring(0.0, 0.5, 0.58, 0.03, [0xCFE2FA, 0xCFE2FA], [0x14284C, 0x14284C], 1.0),
            disc(0.0, 0.5, 0.035, [0x4A86DE, 0x4A86DE], [0x86BEFF, 0x86BEFF], 1.0),
        ],
    },
    Scene {
        name: "Echo",
        group: "Shapes",
        light: [0xF6F0FF, 0xF3ECFE, 0xEFE7FD],
        dark: [0x150F28, 0x180F2E, 0x1C1236],
        drift: 0.004,
        flow: 0.0,
        pulse: 0.012,
        shapes: &[
            disc(0.46, 0.8, 0.98, [0xA78BEA, 0xA78BEA], [0x8C5CF0, 0x8C5CF0], 0.17),
            disc(0.46, 0.8, 0.82, [0xA78BEA, 0xA78BEA], [0x8C5CF0, 0x8C5CF0], 0.17),
            disc(0.46, 0.8, 0.66, [0xA78BEA, 0xA78BEA], [0x8C5CF0, 0x8C5CF0], 0.17),
            disc(0.46, 0.8, 0.5, [0xA78BEA, 0xA78BEA], [0x8C5CF0, 0x8C5CF0], 0.17),
            disc(0.46, 0.8, 0.35, [0xA78BEA, 0xA78BEA], [0x8C5CF0, 0x8C5CF0], 0.17),
            disc(0.46, 0.8, 0.21, [0xC9A8FF, 0x9C7CF0], [0xB48CFF, 0x7040D8], 1.0),
        ],
    },
    Scene {
        name: "Balloons",
        group: "Shapes",
        light: [0xEEF7FF, 0xF3F8FF, 0xFFF6F0],
        dark: [0x10172A, 0x141B32, 0x1C1F3A],
        drift: 0.05,
        flow: 0.0,
        pulse: 0.004,
        shapes: &[
            disc(-0.48, 0.34, 0.13, [0xFFC4B4, 0xFF8E8E], [0xF08070, 0xA8405C], 1.0),
            disc(-0.2, 0.6, 0.17, [0xFFE6A6, 0xFFBF6E], [0xF2BC62, 0xB87038], 1.0),
            disc(0.1, 0.28, 0.1, [0xC6EFC8, 0x86D2A8], [0x68BC8C, 0x2F7862], 1.0),
            disc(0.3, 0.62, 0.14, [0xB8E0FF, 0x7FB4F4], [0x5A9CE4, 0x2C549E], 1.0),
            disc(0.56, 0.32, 0.11, [0xE2CBFF, 0xB493F2], [0x9C78DC, 0x5A3C9C], 1.0),
            disc(0.02, 0.84, 0.06, [0xFFCDE4, 0xF59AC4], [0xE07AAC, 0x94406E], 1.0),
        ],
    },
    Scene {
        name: "Stack",
        group: "Shapes",
        light: [0xFBF6F0, 0xFAF3EB, 0xF8EFE5],
        dark: [0x18171F, 0x1A1922, 0x1C1B26],
        drift: 0.03,
        flow: 0.0,
        pulse: 0.0,
        shapes: &[
            bar(0.06, 0.24, 0.22, 0.052, 0.052, 0.0, [0xFFC1B0, 0xFFA8A4], [0xD87464, 0xB4545C], 1.0),
            bar(-0.08, 0.37, 0.34, 0.052, 0.052, 0.0, [0xFFDDA0, 0xFFCB84], [0xD8A450, 0xB87E3C], 1.0),
            bar(0.1, 0.5, 0.42, 0.052, 0.052, 0.0, [0xC4E6C0, 0xA2D6B0], [0x6CAC84, 0x48866C], 1.0),
            bar(-0.05, 0.63, 0.3, 0.052, 0.052, 0.0, [0xB4DAF4, 0x94C2F0], [0x5A98CC, 0x3C70A8], 1.0),
            bar(0.04, 0.76, 0.38, 0.052, 0.052, 0.0, [0xD6C4F6, 0xBCA6F0], [0x8C70CC, 0x644CA4], 1.0),
        ],
    },
    Scene {
        name: "Columns",
        group: "Shapes",
        light: [0xF2F6FD, 0xF0F3FC, 0xEFF0FB],
        dark: [0x11141F, 0x131624, 0x161829],
        drift: 0.034,
        flow: 0.0,
        pulse: 0.0,
        shapes: &[
            bar(-0.6, 0.56, 0.058, 0.17, 0.058, 0.0, [0xFFB59E, 0xFF8FA8], [0xF08060, 0xA83C68], 1.0),
            bar(-0.4, 0.45, 0.058, 0.25, 0.058, 0.0, [0xEEB5AE, 0xEC8EB5], [0xD57F77, 0x973B71], 1.0),
            bar(-0.2, 0.53, 0.058, 0.32, 0.058, 0.0, [0xDEB5BE, 0xD98EC1], [0xBB7D8D, 0x853B7B], 1.0),
            bar(0.0, 0.48, 0.058, 0.21, 0.058, 0.0, [0xCEB4CE, 0xC68ECE], [0xA07CA4, 0x743A84], 1.0),
            bar(0.2, 0.55, 0.058, 0.29, 0.058, 0.0, [0xBDB4DF, 0xB28DDB], [0x857BBB, 0x63398D], 1.0),
            bar(0.4, 0.44, 0.058, 0.23, 0.058, 0.0, [0xACB4EF, 0x9F8CE7], [0x6B79D1, 0x513997], 1.0),
            bar(0.6, 0.52, 0.058, 0.15, 0.058, 0.0, [0x9CB4FF, 0x8C8CF4], [0x5078E8, 0x4038A0], 1.0),
        ],
    },
    Scene {
        name: "Tiles",
        group: "Shapes",
        light: [0xF9F5F1, 0xF7F2EC, 0xF5EEE7],
        dark: [0x17181E, 0x191A21, 0x1B1C25],
        drift: 0.01,
        flow: 0.0,
        pulse: 0.0,
        shapes: &[
            bar(-0.27, 0.365, 0.115, 0.115, 0.036, 0.0, [0xF8B4A6, 0xF8B4A6], [0xC46A5E, 0xC46A5E], 1.0),
            bar(0.0, 0.365, 0.115, 0.115, 0.036, 0.0, [0xF9D79C, 0xF9D79C], [0xC99A50, 0xC99A50], 1.0),
            bar(0.27, 0.365, 0.115, 0.115, 0.036, 0.0, [0xBFDDB4, 0xBFDDB4], [0x6A9A68, 0x6A9A68], 1.0),
            bar(-0.27, 0.635, 0.115, 0.115, 0.036, 0.0, [0xA9D3E4, 0xA9D3E4], [0x4C8CA6, 0x4C8CA6], 1.0),
            bar(0.0, 0.635, 0.115, 0.115, 0.036, 0.0, [0xB7BDEE, 0xB7BDEE], [0x6068B8, 0x6068B8], 1.0),
            bar(0.27, 0.635, 0.115, 0.115, 0.036, 0.0, [0xDDB6E2, 0xDDB6E2], [0x9A5CA4, 0x9A5CA4], 1.0),
        ],
    },
    Scene {
        name: "Arches",
        group: "Shapes",
        light: [0xFDF4EC, 0xFCEFE4, 0xFBE9DB],
        dark: [0x1C1722, 0x1F1926, 0x231C2C],
        drift: 0.006,
        flow: 0.0,
        pulse: 0.0,
        shapes: &[
            bar(0.0, 1.0, 0.46, 0.76, 0.458, 0.0, [0xF6C9B4, 0xF6C9B4], [0x7A4650, 0x7A4650], 1.0),
            bar(0.0, 1.0, 0.36, 0.65, 0.358, 0.0, [0xF1AE98, 0xF1AE98], [0x9A5552, 0x9A5552], 1.0),
            bar(0.0, 1.0, 0.26, 0.54, 0.258, 0.0, [0xE98F82, 0xE98F82], [0xBC6A56, 0xBC6A56], 1.0),
            bar(0.0, 1.0, 0.16, 0.43, 0.158, 0.0, [0xF9D8A8, 0xF9D8A8], [0xE4A468, 0xE4A468], 1.0),
        ],
    },
    Scene {
        name: "Slant",
        group: "Shapes",
        light: [0xF6F4FF, 0xF2F1FE, 0xEDEFFD],
        dark: [0x12132A, 0x141630, 0x161A38],
        drift: 0.04,
        flow: 0.0,
        pulse: 0.0,
        shapes: &[
            bar(-0.52, 0.4, 0.24, 0.05, 0.05, -0.62, [0xFFCDB8, 0xFFA99C], [0xE88A6C, 0xB8505C], 1.0),
            bar(-0.24, 0.62, 0.34, 0.05, 0.05, -0.62, [0xFFB8CE, 0xF692B8], [0xD86494, 0x943868], 1.0),
            bar(0.02, 0.36, 0.3, 0.05, 0.05, -0.62, [0xD9BEFA, 0xB99AF2], [0x9468D8, 0x5E3CA4], 1.0),
            bar(0.26, 0.66, 0.36, 0.05, 0.05, -0.62, [0xB4C6FF, 0x8CA4F8], [0x5C78E0, 0x3848A4], 1.0),
            bar(0.54, 0.4, 0.26, 0.05, 0.05, -0.62, [0xAEE4EE, 0x80CCE4], [0x3CA4BC, 0x246C90], 1.0),
        ],
    },
    Scene {
        name: "Velvet",
        group: "Abstract",
        light: [0xFFEFF3, 0xFBE3EE, 0xF3DAF0],
        dark: [0x18091C, 0x200C26, 0x240F30],
        drift: 0.03,
        flow: 0.16,
        pulse: 0.0,
        shapes: &[
            ribbon(0.08, 0.08, 2.0, 0.0, -0.5, 0.62, 0xF9A9BE, 0xB02C5C, 0.92),
            ribbon(0.34, 0.08, 2.12, 0.6, -0.5, 0.62, 0xEE8DB4, 0x94245E, 0.92),
            ribbon(0.61, 0.08, 2.0, 1.2, -0.5, 0.62, 0xD985C4, 0x74226C, 0.92),
            ribbon(0.88, 0.08, 2.12, 1.8, -0.5, 0.62, 0xB183DC, 0x4C2478, 0.92),
        ],
    },
    Scene {
        name: "Peach",
        group: "Abstract",
        light: [0xFFF8F0, 0xFFF1E4, 0xFFEAD9],
        dark: [0x24140F, 0x2E1914, 0x361E18],
        drift: 0.03,
        flow: 0.16,
        pulse: 0.0,
        shapes: &[
            ribbon(0.22, 0.07, 2.4, 0.0, 0.1, 0.5, 0xFFDFC2, 0x8A4A34, 0.92),
            ribbon(0.42, 0.07, 2.52, 0.6, 0.1, 0.5, 0xFFCBA6, 0xA8553A, 0.92),
            ribbon(0.63, 0.07, 2.4, 1.2, 0.1, 0.5, 0xFFB593, 0xC46440, 0.92),
            ribbon(0.83, 0.07, 2.52, 1.8, 0.1, 0.5, 0xFFA08A, 0xDC7A4C, 0.92),
        ],
    },
    Scene {
        name: "Mint",
        group: "Abstract",
        light: [0xF2FCF7, 0xE8F9F1, 0xDDF5EA],
        dark: [0x08201A, 0x0B2A22, 0x0E342A],
        drift: 0.03,
        flow: 0.16,
        pulse: 0.0,
        shapes: &[
            ribbon(0.14, 0.075, 2.2, 0.0, 0.3, 0.55, 0xC4F0DC, 0x1C6E56, 0.92),
            ribbon(0.38, 0.075, 2.32, 0.6, 0.3, 0.55, 0xA0E4CA, 0x1E8468, 0.92),
            ribbon(0.62, 0.075, 2.2, 1.2, 0.3, 0.55, 0x7CD4BA, 0x249A7C, 0.92),
            ribbon(0.86, 0.075, 2.32, 1.8, 0.3, 0.55, 0x5CC0AE, 0x34B092, 0.92),
        ],
    },
    Scene {
        name: "Citrus",
        group: "Abstract",
        light: [0xFFFCEB, 0xFFF8DC, 0xFFF3CC],
        dark: [0x201A0A, 0x2A200C, 0x34260E],
        drift: 0.03,
        flow: 0.18,
        pulse: 0.0,
        shapes: &[
            ribbon(0.86, 0.06, 2.3, 3.6, 0.12, -0.55, 0xFFB45E, 0xD8702A, 0.85),
            ribbon(0.64, 0.07, 2.6, 1.8, 0.16, -0.48, 0xFFD45C, 0xE0A428, 0.88),
            ribbon(0.42, 0.06, 2.2, 0.2, 0.1, -0.38, 0xCDE578, 0x90A83A, 0.88),
        ],
    },
    Scene {
        name: "Folds",
        group: "Abstract",
        light: [0xF7F8FA, 0xF1F3F6, 0xEAEDF2],
        dark: [0x15171C, 0x191C22, 0x1D2128],
        drift: 0.02,
        flow: 0.1,
        pulse: 0.0,
        shapes: &[
            ribbon(-0.1, 0.07, 1.7, 0.0, 0.95, 0.75, 0xC9D2DE, 0x3A4252, 0.92),
            ribbon(0.28, 0.07, 1.82, 0.6, 0.95, 0.75, 0xBAC5D4, 0x445064, 0.92),
            ribbon(0.66, 0.07, 1.7, 1.2, 0.95, 0.75, 0xAAB7CA, 0x4E5D76, 0.92),
            ribbon(1.04, 0.07, 1.82, 1.8, 0.95, 0.75, 0x9AA9C0, 0x5A6B88, 0.92),
        ],
    },
    Scene {
        name: "Prism",
        group: "Abstract",
        light: [0xFFF1EC, 0xF6EDFA, 0xE9F0FF],
        dark: [0x1A1030, 0x181438, 0x121A3E],
        drift: 0.1,
        flow: 0.0,
        pulse: 0.02,
        shapes: &[
            blob(-0.55, 0.25, 0.95, 0.85, 0xFFC2A8, 0xB0486A, 0.8),
            blob(0.6, 0.75, 1.0, 0.9, 0xA8C2FF, 0x2E50B4, 0.85),
            bar(-0.26, 0.5, 0.13, 0.6, 0.13, 0.42, [0xFFFFFF, 0xFFC0CE], [0xFF9C94, 0x9C3C84], 0.5),
            bar(0.0, 0.5, 0.13, 0.6, 0.13, 0.42, [0xFFFFFF, 0xD4B8FF], [0xD490F0, 0x5C3CB8], 0.5),
            bar(0.26, 0.5, 0.13, 0.6, 0.13, 0.42, [0xFFFFFF, 0xA6CCFF], [0x8CB4FF, 0x2C4CB4], 0.5),
        ],
    },
];

type Rgb = [f32; 3];

fn rgb(c: u32) -> Rgb {
    [(c >> 16 & 255) as f32, (c >> 8 & 255) as f32, (c & 255) as f32]
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

fn unit(t: f32) -> f32 {
    t.clamp(0.0, 1.0)
}

fn sin(t: f32) -> f32 {
    use core::f32::consts::PI;
    let turns = t / (2.0 * PI);
    let mut x = (turns - (turns + if turns < 0.0 { -0.5 } else { 0.5 }) as i32 as f32) * 2.0 * PI; // -PI..PI
    if x > PI / 2.0 {
        x = PI - x;
    } else if x < -PI / 2.0 {
        x = -PI - x;
    }
    let q = x * x;
    x * (1.0 - q / 6.0 * (1.0 - q / 20.0 * (1.0 - q / 42.0)))
}

/// A steady turn, once per `period` seconds, kept small so it stays exact for weeks.
fn turn(t: f64, period: f64) -> f32 {
    let n = t / period;
    ((n - n as i64 as f64) * 2.0 * core::f64::consts::PI) as f32
}

/// The shader for one scene, between a backend's own header and entry points.
pub fn shader(scene: &Scene, header: &str, main: &str) -> String {
    let (mut waves, mut layers, mut line) = (String::new(), String::new(), 0);
    for (i, s) in scene.shapes.iter().enumerate() {
        let i = i * 4;
        let row = |n: usize| format!("U(shapes)[{}]", i + n);
        let (name, y) = match s.kind {
            Kind::Blob => ("blob", String::from("0.0")),
            Kind::Disc => ("disc", String::from("0.0")),
            Kind::Ring => ("ring", String::from("0.0")),
            Kind::Bar => ("bar", format!("{}.w", row(2))),
            Kind::Hill | Kind::Ribbon => {
                line += 1;
                let y = ["x", "y", "z", "w"][line - 1]; // there is room for four
                waves += &format!("w.{y} = wave(x, {}, {}, {}.w);\n", row(0), row(1), row(2));
                (if matches!(s.kind, Kind::Hill) { "hill" } else { "ribbon" }, format!("lines.{y}"))
            }
        };
        layers += &format!("c = {name}(c, p, px, {y}, {}, {}, {}.rgb, {}.rgb);\n", row(0), row(1), row(2), row(3));
    }
    let main = main.replace("COLUMNS", &format!("{COLUMNS}"));
    let body = include_str!("art.shader");
    let body = &body[body.find("\n\n").unwrap_or(0)..]; // the opening comment names the placeholders
    [header, &body.replace("WAVES", &waves).replace("LAYERS", &layers), &main].concat()
}

/// Decides how fast a wallpaper moves.
pub struct Motion {
    pub clock: f64, // seconds of animation shown so far
    pub dark: f32,  // 0 = light, 1 = dark, in between while fading
    pace: f64,      // 0 = still, 1 = full speed
    lively_left: f64,
}

impl Motion {
    pub const NEW: Self = Self { clock: 0.0, dark: 0.0, pace: 0.0, lively_left: 0.0 };

    /// The desktop came to the front, or left it.
    pub fn look(&mut self, looking: bool) {
        self.lively_left = if looking { LIVELY_FOR } else { 0.0 };
    }

    /// Moves on by `dt` seconds. Returns whether there is more to come; if not, stop drawing.
    pub fn step(&mut self, dt: f64, dark: bool) -> bool {
        let dt = dt.min(0.1); // no jump after a pause
        self.lively_left = (self.lively_left - dt).max(0.0);
        let goal = if self.lively_left > 0.0 { 1.0 } else { 0.0 };
        self.pace += (goal - self.pace).clamp(-0.25 * dt, 0.8 * dt);
        self.clock += dt * self.pace * self.pace * (3.0 - 2.0 * self.pace); // eases in and out
        let goal = dark as u32 as f32;
        self.dark += (goal - self.dark).clamp(-dt as f32, dt as f32); // one-second fade
        self.pace > 0.0 || self.lively_left > 0.0 || self.dark != goal
    }
}

pub const MAX_SHAPES: usize = 8;

/// One moment of a scene, laid out exactly as the shader reads it.
#[repr(C)]
pub struct Frame {
    /// width, height, number of shapes, unused
    size: [f32; 4],
    back: [[f32; 4]; 3],
    /// kind x y a | b tilt thick alpha | top colour, second phase | bottom colour, unused
    shapes: [[[f32; 4]; 4]; MAX_SHAPES],
}

/// `dark` runs from 0 (light) to 1 (dark), so a mode change can fade. `t` is in seconds.
pub fn frame(scene: &Scene, dark: f32, t: f64, w: usize, h: usize) -> Frame {
    let tint = |light: u32, night: u32, w: f32| {
        let [r, g, b] = mix(rgb(light), rgb(night), dark);
        [r, g, b, w]
    };
    let mut f = Frame {
        size: [w as f32, h as f32, scene.shapes.len() as f32, 0.0],
        back: [0, 1, 2].map(|i| tint(scene.light[i], scene.dark[i], 0.0)),
        shapes: [[[0.0; 4]; 4]; MAX_SHAPES],
    };
    for (i, (s, out)) in scene.shapes.iter().zip(&mut f.shapes).enumerate() {
        // Unrelated periods, so the picture practically never repeats.
        let n = i as f64;
        let (dx, dy) = (scene.drift * sin(turn(t, 29.0 + 7.0 * n)), scene.drift * sin(turn(t, 19.0 + 5.0 * n)));
        let (mut x, mut y, mut a, mut tilt, mut phase2) = (s.x, s.y, s.a, s.tilt, 0.0);
        match s.kind {
            Kind::Blob => (x, y) = (x + dx, y + 0.7 * dy),
            Kind::Bar => {
                (x, y) = (x + 0.3 * dx, y + dy);
                let angle = s.tilt + scene.pulse * sin(turn(t, 17.0 + 3.0 * n));
                (tilt, phase2) = (sin(angle), sin(angle + core::f32::consts::FRAC_PI_2)); // sine, cosine
            }
            Kind::Disc | Kind::Ring => {
                // Crisp circles stay near their place even where the glows behind them roam.
                let k = (0.05 / scene.drift.max(0.05)).min(1.0);
                (x, y) = (x + 0.5 * k * dx, y + k * dy);
                a += scene.pulse * sin(turn(t, 9.0) - 0.7 * i as f32);
            }
            Kind::Hill | Kind::Ribbon => {
                y += 0.5 * dy;
                phase2 = s.x * 1.7;
                if scene.flow > 0.0 {
                    // Nearer lines move faster; the ripple on top moves the other way.
                    let period = 2.0 * core::f64::consts::PI / (scene.flow as f64 * (1.0 + 0.25 * n));
                    x += turn(t, period);
                    phase2 -= turn(t, period * 1.6);
                }
            }
        }
        *out = [
            [s.kind as u32 as f32, x, y, a],
            [s.b, tilt, s.thick, s.alpha],
            tint(s.light[0], s.dark[0], phase2),
            tint(s.light[1], s.dark[1], 0.0),
        ];
    }
    f
}

/// The header of a 24-bit BMP; rows follow, bottom first, each padded to 4 bytes.
pub fn bmp_head(w: usize, h: usize) -> [u8; 54] {
    let stride = (w * 3 + 3) & !3;
    let mut head = [0u8; 54];
    head[..2].copy_from_slice(b"BM");
    let fields = [(2, 54 + stride * h), (10, 54), (14, 40), (18, w), (22, h), (26, 24 << 16 | 1), (34, stride * h), (38, 3780), (42, 3780)];
    for (at, v) in fields {
        head[at..at + 4].copy_from_slice(&(v as u32).to_le_bytes());
    }
    head
}

/// Draws a scene as a 24-bit BMP, passing it to `out` one row at a time. Stops if `out` fails.
pub fn draw(scene: &Scene, dark: bool, t: f64, w: usize, h: usize, out: &mut dyn FnMut(&[u8]) -> bool) -> bool {
    let stride = (w * 3 + 3) & !3;
    if !out(&bmp_head(w, h)) {
        return false;
    }

    let px = 1.0 / h as f32;
    let column = |x: usize| (x as f32 + 0.5 - w as f32 / 2.0) * px;
    // Wavy lines depend only on the column, so work them out once.
    let f = frame(scene, dark as u32 as f32, t, w, h);
    let rgb = |c: [f32; 4]| [c[0], c[1], c[2]];
    let lines: Vec<Vec<f32>> = scene
        .shapes
        .iter()
        .zip(&f.shapes)
        .map(|(s, [[_, px, py, a], [b, tilt, ..], [.., phase2], _])| match s.kind {
            Kind::Hill | Kind::Ribbon => (0..w)
                .map(|x| {
                    let u = column(x);
                    py + tilt * u + a * (sin(u * b + px) + 0.35 * sin(u * b * 2.1 + phase2))
                })
                .collect(),
            _ => Vec::new(),
        })
        .collect();
    let base = f.back.map(rgb);
    let mut row = vec![0u8; stride];
    let mut noise = 0x9E37_79B9u32;

    for y in (0..h).rev() {
        let v = (y as f32 + 0.5) * px;
        let back = if v < 0.5 { mix(base[0], base[1], v * 2.0) } else { mix(base[1], base[2], v * 2.0 - 1.0) };
        for (x, bgr) in row.as_chunks_mut::<3>().0.iter_mut().take(w).enumerate() {
            let u = column(x);
            let mut c = back;
            for ((s, line), g) in scene.shapes.iter().zip(&lines).zip(&f.shapes) {
                let [_, gx, gy, ga] = g[0];
                let (cover, t) = match s.kind {
                    Kind::Blob => {
                        let (dx, dy) = ((u - gx) / ga, (v - gy) / s.b);
                        let k = unit(1.0 - dx * dx - dy * dy);
                        (k * k, 0.0)
                    }
                    Kind::Disc => {
                        let (dx, dy) = (u - gx, v - gy);
                        // Distance to the edge, accurate where it matters: near the edge.
                        let edge = (ga * ga - dx * dx - dy * dy) / (2.0 * ga);
                        (unit(edge / (1.25 * px) + 0.5), unit(dy / (2.0 * ga) + 0.5))
                    }
                    Kind::Ring => {
                        let (dx, dy) = (u - gx, v - gy);
                        let (q, inner) = (dx * dx + dy * dy, ga - s.thick);
                        let edge = ((ga * ga - q) / (2.0 * ga)).min((q - inner * inner) / (2.0 * inner));
                        (unit(edge / (1.25 * px) + 0.5), unit(dy / (2.0 * ga) + 0.5))
                    }
                    Kind::Bar => {
                        let (dx, dy, sn, cs) = (u - gx, v - gy, g[1][1], g[2][3]);
                        let (lx, ly) = (dx * cs + dy * sn, dy * cs - dx * sn);
                        let (qx, qy) = (lx.max(-lx) - ga + s.thick, ly.max(-ly) - s.b + s.thick);
                        let edge = if qx > 0.0 && qy > 0.0 { (s.thick * s.thick - qx * qx - qy * qy) / (2.0 * s.thick) } else { s.thick - qx.max(qy) };
                        (unit(edge / (1.25 * px) + 0.5), unit(ly / (2.0 * s.b) + 0.5))
                    }
                    Kind::Hill => (unit((v - line[x]) / (1.5 * px) + 0.5), unit((v - line[x]) / 0.35)),
                    Kind::Ribbon => {
                        let d = v - line[x];
                        let k = unit(1.0 - d / s.thick);
                        (k * k * unit(d * s.thick.signum() / (1.5 * px) + 0.5), 0.0)
                    }
                };
                if cover > 0.0 {
                    c = mix(c, mix(rgb(g[2]), rgb(g[3]), t), cover * s.alpha);
                }
            }
            // A pinch of noise hides the banding that smooth gradients otherwise show.
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            let n = ((noise & 0xFFFF) as f32 + (noise >> 16) as f32) / 65536.0 - 0.5;
            for i in 0..3 {
                bgr[i] = (c[2 - i] + n) as u8; // saturates
            }
        }
        if !out(&row) {
            return false;
        }
    }
    true
}
