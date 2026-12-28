//! A runner's logs: _diag\Runner_*.log (listener), Worker_*.log (one per job), console.log
//! (console output, kept when the app starts the runner) and pages\*.log (live job step output).

use serde::Serialize;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

#[derive(Clone, Serialize)]
pub struct LogFile {
    pub file: String,
    pub kind: String,
    pub size: u64,
    pub modified: u64,
}

fn kind_of(name: &str, in_pages: bool) -> &'static str {
    if in_pages {
        "job"
    } else if name.starts_with("console") {
        "console"
    } else if name.starts_with("Runner_") {
        "runner"
    } else if name.starts_with("Worker_") {
        "worker"
    } else {
        "other"
    }
}

fn mtime(m: &std::fs::Metadata) -> u64 {
    m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn list(dir: &Path) -> Vec<LogFile> {
    let diag = dir.join("_diag");
    let mut out = Vec::new();
    for (sub, in_pages) in [("", false), ("pages", true)] {
        let d = if sub.is_empty() { diag.clone() } else { diag.join(sub) };
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.filter_map(|e| e.ok()) {
            let n = e.file_name().to_string_lossy().to_string();
            let Ok(m) = e.metadata() else { continue };
            if !m.is_file() || !n.ends_with(".log") {
                continue;
            }
            out.push(LogFile {
                file: if sub.is_empty() { n.clone() } else { format!("{sub}/{n}") },
                kind: kind_of(&n, in_pages).into(),
                size: m.len(),
                modified: mtime(&m),
            });
        }
    }
    out.sort_by(|a, b| b.modified.cmp(&a.modified).then(b.file.cmp(&a.file)));
    out
}

pub fn valid_file(f: &str) -> bool {
    let name = f.strip_prefix("pages/").unwrap_or(f);
    !name.is_empty() && name.ends_with(".log") && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) && !name.contains("..")
}

#[derive(Clone, Serialize)]
pub struct Tail {
    pub text: String,
    pub size: u64,
    pub truncated: bool,
}

/// The last `max` bytes of a log (files the runner still writes are opened shared).
pub fn tail(dir: &Path, file: &str, max: u64) -> Result<Tail, String> {
    if !valid_file(file) {
        return Err(crate::i18n::tr("common.bad_file"));
    }
    #[cfg(windows)]
    let file = file.replace('/', "\\");
    let p = dir.join("_diag").join(file);
    let mut f = std::fs::File::open(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    let size = f.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    let start = size.saturating_sub(max);
    f.seek(SeekFrom::Start(start)).map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).map_err(|e| e.to_string())?;
    let mut text = crate::sys::decode(&buf);
    if start > 0 {
        // start at a whole line
        if let Some(i) = text.find('\n') {
            text = text[i + 1..].to_string();
        }
    }
    Ok(Tail { text: text.trim_start_matches('\u{feff}').to_string(), size, truncated: start > 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_stay_in_diag() {
        assert!(valid_file("Runner_20261209-104554-utc.log"));
        assert!(valid_file("pages/abc_def_1.log"));
        assert!(!valid_file("../.credentials"));
        assert!(!valid_file("pages/../../x.log"));
        assert!(!valid_file("a\\b.log"));
        assert!(!valid_file(".runner"));
    }

    #[test]
    fn tails_whole_lines() {
        let d = std::env::temp_dir().join(format!("rm-logs-{}", std::process::id()));
        std::fs::create_dir_all(d.join("_diag")).unwrap();
        std::fs::write(d.join("_diag").join("console.log"), "first line\nsecond line\nthird\n").unwrap();
        let t = tail(&d, "console.log", 15).unwrap();
        assert!(t.truncated);
        assert_eq!(t.text, "third\n");
        let all = tail(&d, "console.log", 1000).unwrap();
        assert!(!all.truncated);
        assert_eq!(list(&d).len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}
