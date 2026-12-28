//! The app's own settings: %APPDATA%\runner-manager\config.json
//! (Linux: ~/.config/runner-manager/config.json).

use crate::gh::Scope;
use crate::look::{self, Look};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// The folder holding one sub-folder per runner (runner-1, runner-2, ...).
    pub root: String,
    /// Repositories/organizations whose runners are shown even without a local folder.
    pub scopes: Vec<Scope>,
    /// Refresh interval of the runner list in seconds.
    pub refresh_secs: u32,
    /// UI language (de, en, es, fr, pt-BR); empty = the system's.
    pub lang: String,
    /// Repository groups (scope paths) and runners (folders) folded in the list.
    pub folded_groups: Vec<String>,
    pub folded_runners: Vec<String>,
    /// Shows the page "Appearance" with the Material Lab. Hidden from everyone else; seven clicks
    /// on the version in the sidebar or Ctrl+Shift+L change it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub show_lab: bool,
    /// The appearance; `None` = the defaults, also those of a later version.
    #[serde(deserialize_with = "look::lenient", skip_serializing_if = "Option::is_none")]
    pub look: Option<Look>,
}

impl Default for AppConfig {
    fn default() -> Self {
        AppConfig {
            root: default_root(),
            scopes: Vec::new(),
            refresh_secs: 5,
            lang: String::new(),
            folded_groups: Vec::new(),
            folded_runners: Vec::new(),
            show_lab: false,
            look: None,
        }
    }
}

#[cfg(windows)]
fn default_root() -> String {
    "C:\\actions-runner".into()
}

#[cfg(not(windows))]
fn default_root() -> String {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    format!("{}/actions-runner", home.trim_end_matches('/'))
}

#[cfg(windows)]
fn config_base() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from)
}

/// $XDG_CONFIG_HOME or ~/.config.
#[cfg(not(windows))]
pub fn config_base() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
}

fn path() -> PathBuf {
    config_base().unwrap_or_else(std::env::temp_dir).join("runner-manager").join("config.json")
}

pub fn load() -> AppConfig {
    std::fs::read_to_string(path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save(c: &AppConfig) -> Result<(), String> {
    let p = path();
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let s = serde_json::to_string_pretty(c).map_err(|e| e.to_string())?;
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, s).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &p).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broken_look_spares_the_rest() {
        let c: AppConfig = serde_json::from_str(r#"{"root": "D:\\r", "look": {"glass_tint": "x"}}"#).unwrap();
        assert_eq!((c.root.as_str(), c.look.is_none()), ("D:\\r", true));
        let text = serde_json::to_string(&c).unwrap();
        assert!(!text.contains("look") && !text.contains("show_lab"));

        let look = Look { glass_tint: 0.8, ..Look::default() };
        let c = AppConfig { look: Some(look.clone()), ..c };
        let c: AppConfig = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        assert_eq!(c.look, Some(look));
    }
}
