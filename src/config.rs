//! The app's own settings: %APPDATA%\runner-manager\config.json (Linux: ~/.config/runner-manager/config.json).

use crate::gh::Scope;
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
}

impl Default for AppConfig {
    fn default() -> Self {
        AppConfig { root: default_root(), scopes: Vec::new(), refresh_secs: 5, lang: String::new() }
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
fn config_base() -> PathBuf {
    std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

#[cfg(not(windows))]
fn config_base() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(std::env::temp_dir)
}

fn path() -> PathBuf {
    config_base().join("runner-manager").join("config.json")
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
