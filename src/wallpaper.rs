//! The picture behind the app: wallpapers drawn in code, each with a light and a dark version,
//! or an image file of the user.

use rust_glass::prelude::{rect, Color, Context, ImageId, Rect, Vec2};
use std::path::Path;

/// Id in the settings; the text key of its name is `wall.<id>`.
pub const WALLPAPERS: [&str; 4] = ["ribbons", "mesh", "dunes", "plain"];
/// The id that stands for an image file.
pub const IMAGE: &str = "image";

/// Size of the drawn wallpapers. Tests only need any picture.
const SIZE: (u32, u32) = if cfg!(test) { (96, 60) } else { (1920, 1200) };
/// Longest side of an image file, larger ones are made smaller.
const MAX_SIDE: u32 = 2560;

pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// What is to be shown.
#[derive(Clone, PartialEq, Debug)]
pub enum Source {
    Drawn { name: String, dark: bool },
    File(String),
}

/// The wallpaper on screen. `App::draw_wallpaper` loads what is missing.
#[derive(Default)]
pub struct Backdrop {
    /// What is shown or being loaded.
    pub wanted: Option<Source>,
    /// Loaded, but not on the GPU yet.
    pub ready: Option<Picture>,
    /// A file that could not be read; the default wallpaper stands in.
    pub broken: Option<String>,
    shown: Option<(ImageId, f32)>,
}

impl Backdrop {
    /// Draws what is loaded. `veil` lays the background color over it, so text stays readable on
    /// any image.
    pub fn draw(&mut self, ctx: &mut Context, veil: f32) {
        if let Some(p) = self.ready.take() {
            if let Some((old, _)) = self.shown.take() {
                ctx.remove_image(old);
            }
            let aspect = p.width as f32 / p.height.max(1) as f32;
            self.shown = Some((ctx.add_image(p.width, p.height, p.rgba), aspect));
        }
        // the scene is larger than the window, so glass at the border has something to bend
        let whole = ctx.screen.expand(64.0);
        let color = ctx.theme.background_color();
        let mut p = ctx.background();
        p.fill(whole, 0.0, color);
        if let Some((image, aspect)) = self.shown {
            p.image(whole, 0.0, image, cover(aspect, whole.size()), Color::WHITE);
            if veil > 0.0 {
                p.fill(whole, 0.0, color.alpha(veil));
            }
        }
    }

    pub fn has_picture(&self) -> bool {
        self.shown.is_some() || self.ready.is_some()
    }

    /// The GPU was reset: everything has to be loaded again.
    pub fn lost(&mut self) {
        *self = Backdrop::default();
    }
}

/// The middle part of an image that fills `size` without distortion.
fn cover(aspect: f32, size: Vec2) -> Rect {
    let want = size.x / size.y.max(1.0);
    let (w, h) = if want > aspect { (1.0, aspect / want) } else { (want / aspect, 1.0) };
    rect((1.0 - w) * 0.5, (1.0 - h) * 0.5, w, h)
}

/// Reads an image file, turned the way the camera noted.
pub fn load(path: &Path) -> Result<Picture, String> {
    use image::{DynamicImage, ImageDecoder, ImageReader};
    let read = || -> Result<DynamicImage, image::ImageError> {
        let mut d = ImageReader::open(path)?.with_guessed_format()?.into_decoder()?;
        let turn = d.orientation()?;
        let mut i = DynamicImage::from_decoder(d)?;
        i.apply_orientation(turn);
        Ok(i)
    };
    let mut i = read().map_err(|e| format!("{}: {e}", path.display()))?;
    if i.width().max(i.height()) > MAX_SIDE {
        i = i.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::Triangle);
    }
    let i = i.into_rgba8();
    Ok(Picture { width: i.width(), height: i.height(), rgba: i.into_raw() })
}

// ---------------------------------------------------------------- drawing

type Rgb = [f32; 3];

const fn hex(c: u32) -> Rgb {
    [((c >> 16) & 255) as f32 / 255.0, ((c >> 8) & 255) as f32 / 255.0, (c & 255) as f32 / 255.0]
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

fn step(from: f32, to: f32, x: f32) -> f32 {
    let t = ((x - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Draws a wallpaper on all cores. Dark versions stay dark and light ones light everywhere, as
/// headings are written right on them.
pub fn render(name: &str, dark: bool) -> Picture {
    let (w, h) = SIZE;
    let shade: fn(f32, f32, bool) -> Rgb = match name {
        "mesh" => mesh,
        "dunes" => dunes,
        "plain" => plain,
        _ => ribbons,
    };
    let mut rgba = vec![255u8; (w * h * 4) as usize];
    let rows = (h as usize).div_ceil(std::thread::available_parallelism().map_or(4, |n| n.get()));
    std::thread::scope(|s| {
        for (i, part) in rgba.chunks_mut(rows * w as usize * 4).enumerate() {
            s.spawn(move || {
                for (j, px) in part.chunks_exact_mut(4).enumerate() {
                    let (x, y) = (j as u32 % w, (i * rows) as u32 + j as u32 / w);
                    let c = shade(x as f32 / h as f32, y as f32 / h as f32, dark);
                    // a little noise hides the steps of 8 bit gradients
                    let n = (x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77)).wrapping_mul(0xC2B2_AE3D);
                    let noise = (n >> 24) as f32 / 255.0 - 0.5;
                    for k in 0..3 {
                        px[k] = (c[k] * 255.0 + 0.5 + noise).clamp(0.0, 255.0) as u8;
                    }
                }
            });
        }
    });
    Picture { width: w, height: h, rgba }
}

/// Glossy bands that cross the window. `x` goes from 0 to 1.6, `y` from 0 to 1.
fn ribbons(x: f32, y: f32, dark: bool) -> Rgb {
    struct Band {
        y: f32,
        slope: f32,
        bow: f32,
        speed: f32,
        phase: f32,
        width: f32,
        dark: (u32, u32),
        light: (u32, u32),
    }
    #[rustfmt::skip]
    const BANDS: [Band; 6] = [
        Band { y: 0.16, slope: -0.10, bow: 0.10, speed: 2.3, phase: 0.4, width: 0.085, dark: (0x17131F, 0x3A2A4C), light: (0xDCD3EE, 0xF8F4FF) },
        Band { y: 0.95, slope: -0.42, bow: 0.09, speed: 2.0, phase: 2.2, width: 0.105, dark: (0x24101E, 0x6B1F49), light: (0xF3C9DD, 0xFFF1F7) },
        Band { y: 0.30, slope:  0.34, bow: 0.12, speed: 1.7, phase: 4.0, width: 0.070, dark: (0x101722, 0x2B4159), light: (0xCBDDEE, 0xF3F9FF) },
        Band { y: 0.72, slope: -0.22, bow: 0.13, speed: 2.6, phase: 5.3, width: 0.060, dark: (0x2A160E, 0x703A24), light: (0xF8D6BF, 0xFFF5EC) },
        Band { y: 0.02, slope:  0.46, bow: 0.08, speed: 2.1, phase: 1.1, width: 0.050, dark: (0x220E1C, 0x7C2454), light: (0xF4C6DB, 0xFFF0F7) },
        Band { y: 1.02, slope: -0.05, bow: 0.10, speed: 1.9, phase: 3.1, width: 0.095, dark: (0x12141B, 0x343A4B), light: (0xD3D8E5, 0xF8FAFF) },
    ];
    let mut c = if dark {
        mix(hex(0x17151D), hex(0x0B0C11), x * 0.35 + y * 0.6)
    } else {
        mix(hex(0xF7F4F8), hex(0xE4E6EF), x * 0.3 + y * 0.6)
    };
    let px = 1.2 / SIZE.1 as f32;
    for b in &BANDS {
        let a = x * b.speed + b.phase;
        let mid = b.y + b.slope * (x - 0.1) + b.bow * a.sin();
        let steep = b.slope + b.bow * b.speed * a.cos();
        let lean = (1.0 + steep * steep).sqrt();
        let w = b.width * (1.0 + 0.35 * (x * 1.3 + b.phase * 2.0).sin());
        // from -1 at the upper edge to 1 at the lower one
        let d = (y - mid) / (w * lean);
        let below = (y - 0.035 - mid) / (w * lean);
        let shadow = step(1.55, 0.7, below.abs()) * if dark { 0.55 } else { 0.10 };
        c = c.map(|v| v * (1.0 - shadow));
        let inside = step(1.0 + px / w, 1.0 - px / w, d.abs());
        if inside > 0.0 {
            let (low, high) = if dark { b.dark } else { b.light };
            let lit = (0.5 - 0.5 * d).clamp(0.0, 1.0).powf(1.4) * (0.75 + 0.25 * (x * 2.1 + b.phase).sin());
            let mut r = mix(hex(low), hex(high), lit);
            let gloss = (-((d + 0.52) / 0.13).powi(2)).exp() + 0.35 * (-((d - 0.72) / 0.10).powi(2)).exp();
            r = mix(r, [1.0; 3], gloss * if dark { 0.14 } else { 0.75 });
            c = mix(c, r, inside);
        }
    }
    c
}

/// Soft clouds of color.
fn mesh(x: f32, y: f32, dark: bool) -> Rgb {
    // center, reach, dark color, light color
    #[rustfmt::skip]
    const SPOTS: [(f32, f32, f32, u32, u32); 6] = [
        (0.10, 0.05, 0.62, 0x6A2F1B, 0xFFD9C2),
        (1.45, 0.02, 0.70, 0x6E1846, 0xFFC9E0),
        (0.80, 0.42, 0.50, 0x241B45, 0xE4DAFF),
        (0.20, 0.98, 0.62, 0x5A1640, 0xFBD0E6),
        (1.05, 1.02, 0.55, 0x12334A, 0xCDE6F7),
        (1.60, 0.72, 0.48, 0x4A2A18, 0xFFE6CC),
    ];
    // a gentle warp, so the clouds are not round
    let (u, v) = (x + 0.10 * (y * 4.1 + 0.6).sin(), y + 0.09 * (x * 3.7 + 1.9).sin());
    let mut c = if dark { hex(0x101016) } else { hex(0xF3F1F6) };
    for (cx, cy, reach, d, l) in SPOTS {
        let r2 = ((u - cx).powi(2) + (v - cy).powi(2)) / (reach * reach);
        c = mix(c, hex(if dark { d } else { l }), (-2.4 * r2).exp() * 0.92);
    }
    c
}

/// Layers of hills in a haze.
fn dunes(x: f32, y: f32, dark: bool) -> Rgb {
    const LAYERS: usize = 6;
    let sky = if dark { (0x1A1524, 0x43203A) } else { (0xEEF1FA, 0xFFE9E2) };
    let hill = if dark { (0x4A2440, 0x0D0E14) } else { (0xFBE3E4, 0xD5DAE8) };
    let mut c = mix(hex(sky.0), hex(sky.1), y * 2.2);
    let sun = ((x - 1.12).powi(2) + (y - 0.24).powi(2)).sqrt();
    let glow = if dark { hex(0x8A4530) } else { hex(0xFFFFFF) };
    c = mix(c, glow, (-(sun / 0.22).powi(2)).exp() * 0.55);
    for i in 0..LAYERS {
        let t = i as f32 / (LAYERS - 1) as f32;
        let f = i as f32;
        let top = 0.30 + 0.125 * f
            + 0.050 * (x * (2.0 + f * 0.37) + f * 1.9).sin()
            + 0.018 * (x * (5.3 - f * 0.45) + f * 2.7).sin();
        let into = y - top;
        if into > -0.002 {
            let base = mix(hex(hill.0), hex(hill.1), t);
            // the ridge catches the light
            let ridge = (-into.max(0.0) / 0.045).exp() * if dark { 0.13 } else { 0.55 };
            let r = mix(base, if dark { hex(0xFFB08A) } else { [1.0; 3] }, ridge);
            c = mix(c, r, step(-0.0015, 0.0015, into));
        }
    }
    c
}

/// Almost one color.
fn plain(x: f32, y: f32, dark: bool) -> Rgb {
    let (from, to) = if dark { (0x24212B, 0x0E0F14) } else { (0xF8F6F9, 0xE3E6EE) };
    mix(hex(from), hex(to), (x * 0.45 + y * 0.75) * 0.8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_glass::vec2;

    /// Text is written right on the wallpaper: near white on dark ones, near black on light ones.
    #[test]
    fn text_is_readable() {
        for name in WALLPAPERS {
            for dark in [true, false] {
                let p = render(name, dark);
                assert_eq!(p.rgba.len(), (p.width * p.height * 4) as usize);
                let luma = |c: &[u8]| {
                    let lin = |v: u8| (v as f32 / 255.0).powf(2.2);
                    0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
                };
                let text = if dark { 0.94 } else { 0.001 };
                for px in p.rgba.chunks(4) {
                    let (a, b) = (luma(px).max(text), luma(px).min(text));
                    assert!((a + 0.05) / (b + 0.05) > 7.0, "{name}, dark {dark}: {px:?}");
                }
            }
        }
    }

    #[test]
    fn covers_without_distortion() {
        let r = cover(1.6, vec2(1000.0, 1000.0));
        assert!((r.width() * 1.6 - r.height()).abs() < 1e-4 && r.height() == 1.0);
        let r = cover(1.0, vec2(2000.0, 1000.0));
        assert_eq!((r.width(), r.height()), (1.0, 0.5));
    }

    #[test]
    fn reads_image_files() {
        assert!(load(Path::new("no such file.png")).is_err());
        let icon = Path::new(env!("CARGO_MANIFEST_DIR")).join("icons/icon.png");
        let p = load(&icon).unwrap();
        assert_eq!(p.rgba.len(), (p.width * p.height * 4) as usize);
    }
}
