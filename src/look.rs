//! How the app looks: light or dark, wallpaper, and the numbers of the glass. The page
//! "Appearance" edits it live, exports it as JSON and reads such JSON again.
//!
//! The defaults are the JSON in `default_look.json`. To change them, put an exported text there.

use crate::wallpaper::{Source, IMAGE, WALLPAPERS};
use rust_glass::prelude::{Material, Theme};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

const DEFAULT_JSON: &str = include_str!("default_look.json");

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Follows the system.
    Auto,
    Light,
    Dark,
}
pub const MODES: [Mode; 3] = [Mode::Auto, Mode::Light, Mode::Dark];

/// All settings of the page. The defaults come from the JSON file, so nothing here has one of
/// its own; `Look::from_value` fills in what a text leaves out.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Look {
    pub appearance: Mode,
    /// One of `WALLPAPERS`, or `IMAGE` for the file in `wallpaper_image`.
    pub wallpaper: String,
    pub wallpaper_image: String,
    /// 0 is the clearest glass, 1 fully tinted.
    pub glass_tint: f32,
    /// Buttons, fields and lists to choose from.
    pub controls: Glass,
    /// The sidebar, dialogs and menus.
    pub panels: Glass,
    /// The thumb of a slider or switch while it is held.
    pub thumbs: Glass,
    /// Height of the lens on the page, in points.
    pub lens_size: f32,
}

pub const TINT_RANGE: (f32, f32) = (0.0, 1.0);
pub const LENS_RANGE: (f32, f32) = (60.0, 230.0);

impl Default for Look {
    fn default() -> Self {
        let v = serde_json::from_str(DEFAULT_JSON).expect("default_look.json is JSON");
        Look::checked(v).expect("default_look.json has every setting")
    }
}

impl Look {
    fn checked(v: Value) -> Result<Look, String> {
        let mut l: Look = serde_json::from_value(v).map_err(|e| e.to_string())?;
        l.glass_tint = l.glass_tint.clamp(TINT_RANGE.0, TINT_RANGE.1);
        l.lens_size = l.lens_size.clamp(LENS_RANGE.0, LENS_RANGE.1);
        if l.wallpaper != IMAGE && !WALLPAPERS.contains(&l.wallpaper.as_str()) {
            l.wallpaper = WALLPAPERS[0].into();
        }
        Ok(l)
    }

    /// Reads settings; what is missing keeps its default. An error if none is in there.
    pub fn from_value(v: Value) -> Result<Look, String> {
        let Value::Object(new) = v else { return Err("no JSON object".into()) };
        let mut all: Map<String, Value> = serde_json::from_str(DEFAULT_JSON).map_err(|e| e.to_string())?;
        let mut known = false;
        for (k, v) in new {
            if let Some(old) = all.get_mut(&k) {
                known = true;
                *old = v;
            }
        }
        if !known {
            return Err("no appearance settings".into());
        }
        Look::checked(all.into())
    }

    /// Reads an exported text, also with something around it, such as a code block.
    pub fn from_text(s: &str) -> Result<Look, String> {
        let json = match (s.find('{'), s.rfind('}')) {
            (Some(a), Some(b)) if a < b => &s[a..=b],
            _ => return Err("{ … }?".into()),
        };
        Look::from_value(serde_json::from_str(json).map_err(|e| e.to_string())?)
    }

    pub fn to_text(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    pub fn dark(&self, system_dark: bool) -> bool {
        match self.appearance {
            Mode::Auto => system_dark,
            Mode::Light => false,
            Mode::Dark => true,
        }
    }

    pub fn source(&self, dark: bool) -> Source {
        if self.wallpaper == IMAGE && !self.wallpaper_image.is_empty() {
            return Source::File(self.wallpaper_image.clone());
        }
        let name = if self.wallpaper == IMAGE { WALLPAPERS[0].to_string() } else { self.wallpaper.clone() };
        Source::Drawn { name, dark }
    }

    pub fn apply(&self, theme: &mut Theme, dark: bool) {
        theme.dark = dark;
        theme.glass_tint = self.glass_tint;
        theme.regular = self.controls.material;
        theme.thick = self.panels.material;
        theme.lens = self.thumbs.material;
        // Thumbs lie on top of their label. The upper ends have no slider, and those of the
        // thicker presets would dim the text of the selected segment.
        theme.lens.light_range.1 = Material::LENS.light_range.1;
        theme.lens.dark_range.1 = Material::LENS.dark_range.1;
    }
}

/// For the config file: settings that cannot be read count as not set, instead of making the
/// whole file unreadable.
pub fn lenient<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Look>, D::Error> {
    Ok(Look::from_value(Value::deserialize(d)?).ok())
}

// ---------------------------------------------------------------- glass

/// The presets of rust-glass by name.
pub const PRESETS: [(&str, Material); 4] = [
    ("regular", Material::REGULAR),
    ("clear", Material::CLEAR),
    ("thick", Material::THICK),
    ("lens", Material::LENS),
];

/// A number of the material that has a slider.
pub struct Field {
    /// Its name in the JSON; the text key is `glass.<name>`.
    pub name: &'static str,
    pub range: (f32, f32),
    at: fn(&mut Material) -> &mut f32,
}

const fn field(name: &'static str, from: f32, to: f32, at: fn(&mut Material) -> &mut f32) -> Field {
    Field { name, range: (from, to), at }
}

pub const FIELDS: [Field; 19] = [
    field("refraction", 0.0, 80.0, |m| &mut m.refraction),
    field("depth", 1.0, 60.0, |m| &mut m.depth),
    field("outer_ring", 0.0, 20.0, |m| &mut m.outer_refraction),
    field("dispersion", 0.0, 1.5, |m| &mut m.dispersion),
    field("blur", 0.0, 24.0, |m| &mut m.blur),
    field("magnify", 0.6, 2.0, |m| &mut m.magnify),
    field("saturation", 0.0, 2.5, |m| &mut m.saturation),
    field("light_floor", 0.0, 1.0, |m| &mut m.light_range.0),
    field("dark_floor", 0.0, 1.0, |m| &mut m.dark_range.0),
    field("rim", 0.0, 1.0, |m| &mut m.rim),
    field("rim_width", 0.3, 4.0, |m| &mut m.rim_width),
    field("dark_edge", 0.0, 1.0, |m| &mut m.dark_edge),
    field("light_spill", 0.0, 1.0, |m| &mut m.light_spill),
    field("inner_glow", 0.0, 1.0, |m| &mut m.inner_glow),
    field("inner_shade", 0.0, 0.5, |m| &mut m.inner_shadow),
    field("shadow", 0.0, 0.6, |m| &mut m.shadow),
    field("shadow_color", 0.0, 1.0, |m| &mut m.shadow_tint),
    field("shadow_size", 2.0, 60.0, |m| &mut m.shadow_radius),
    field("liquidity", 0.0, 1.0, |m| &mut m.liquidity),
];

impl Field {
    pub fn get(&self, m: &Material) -> f32 {
        *(self.at)(&mut m.clone())
    }

    pub fn set(&self, m: &mut Material, v: f32) {
        *(self.at)(m) = v.clamp(self.range.0, self.range.1);
    }
}

/// A preset and what the sliders made of it. In JSON: the preset's name and every slider.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Glass {
    pub preset: usize,
    pub material: Material,
}

impl Glass {
    pub fn preset(preset: usize) -> Glass {
        Glass { preset, material: PRESETS[preset].1 }
    }
}

impl Serialize for Glass {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut map = s.serialize_map(Some(FIELDS.len() + 1))?;
        map.serialize_entry("preset", PRESETS[self.preset].0)?;
        for f in &FIELDS {
            // 0.1, not 0.10000000149011612
            let v = (f.get(&self.material) as f64 * 1e4).round() / 1e4;
            map.serialize_entry(f.name, &v)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for Glass {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let map = Map::<String, Value>::deserialize(d)?;
        let name = map.get("preset").and_then(Value::as_str).unwrap_or(PRESETS[0].0);
        let preset = PRESETS.iter().position(|(n, _)| *n == name);
        let mut g = Glass::preset(preset.ok_or_else(|| D::Error::custom(format!("preset {name}?")))?);
        for f in &FIELDS {
            if let Some(v) = map.get(f.name) {
                let v = v.as_f64().ok_or_else(|| D::Error::custom(format!("{}: {v}?", f.name)))?;
                f.set(&mut g.material, v as f32);
            }
        }
        Ok(g)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_texts::t;

    #[test]
    fn export_reads_back() {
        let mut l = Look::default();
        assert_eq!(Look::from_text(&l.to_text()).unwrap(), l);
        l.appearance = Mode::Light;
        l.wallpaper = "dunes".into();
        l.panels = Glass::preset(3);
        FIELDS[0].set(&mut l.panels.material, 41.5);
        let text = format!("```json\n{}\n```", l.to_text());
        assert_eq!(Look::from_text(&text).unwrap(), l);
    }

    #[test]
    fn reads_parts_and_refuses_the_rest() {
        let l = Look::from_text(r#"{"glass_tint": 7, "thumbs": {"preset": "clear", "blur": 99}, "x": 1}"#).unwrap();
        assert_eq!((l.glass_tint, l.thumbs.preset, l.thumbs.material.blur), (1.0, 1, 24.0));
        assert_eq!(l.thumbs.material.refraction, Material::CLEAR.refraction);
        assert_eq!(l.panels, Look::default().panels);
        for bad in ["", "hello", "{}", r#"{"x": 1}"#, "[1]", r#"{"glass_tint": "much"}"#, r#"{"panels": {"preset": "x"}}"#] {
            assert!(Look::from_text(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn every_slider_and_wallpaper_has_a_name() {
        let keys = FIELDS.iter().map(|f| format!("glass.{}", f.name));
        for key in keys.chain(WALLPAPERS.iter().map(|w| format!("wall.{w}"))) {
            assert_ne!(t(&key), key);
        }
        for (_, m) in PRESETS {
            for f in &FIELDS {
                let v = f.get(&m);
                assert!((f.range.0..=f.range.1).contains(&v), "{} {v}", f.name);
            }
        }
    }
}
