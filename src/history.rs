//! Server mode: what became of past runners, and their last output.
//!
//! `<data dir>/history.json` holds the newest entries, `<data dir>/logs/<name>.log` the last lines
//! of the newest containers. The text comes in redacted (redact.rs).

use crate::autoscale::{data_dir, write_private};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

pub const MAX_ENTRIES: usize = 500;
pub const MAX_LOGS: usize = 60;

/// How a runner ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Finished,
    Idle,
    NeverRegistered,
    /// Removed in the web UI, or by someone else with `docker rm`.
    Manual,
    /// The container ended with an error code.
    Error,
    /// A cache volume was emptied or removed (`Kind::Cache`).
    CacheCleaned,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Finished => "finished",
            Outcome::Idle => "idle",
            Outcome::NeverRegistered => "never_registered",
            Outcome::Manual => "manual",
            Outcome::Error => "error",
            Outcome::CacheCleaned => "cache_cleaned",
        }
    }
}

/// What an entry is about.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Runner,
    Cache,
}

/// The job a runner took.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub name: String,
    pub repo: String,
    pub url: String,
    /// The name of its workflow, "" = unknown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub workflow: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    #[serde(default)]
    pub kind: Kind,
    /// The container, or the volume.
    pub name: String,
    pub scope: String,
    pub started: u64,
    pub ended: u64,
    pub duration_secs: u64,
    pub result: Outcome,
    pub job: Option<Job>,
    pub has_log: bool,
    /// Why a cache was cleaned, and how big it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// How the job itself ended: "success", "failure", "cancelled", "skipped"; none = nobody has told us.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<String>,
}

impl Entry {
    pub fn new(name: &str, scope: &str, started: u64, ended: u64, result: Outcome, job: Option<Job>) -> Entry {
        let ended = ended.max(started);
        Entry {
            id: format!("{name}-{started}"),
            kind: Kind::Runner,
            name: name.into(),
            scope: scope.into(),
            started,
            ended,
            duration_secs: ended - started,
            result,
            job,
            has_log: false,
            detail: None,
            conclusion: None,
        }
    }

    /// A cleaned cache volume.
    pub fn cache(volume: &str, scope: &str, detail: &str, started: u64, ended: u64) -> Entry {
        let e = Entry::new(volume, scope, started, ended, Outcome::CacheCleaned, None);
        Entry { kind: Kind::Cache, detail: Some(detail.into()), ..e }
    }

    fn matches(&self, q: &str, result: &str) -> bool {
        let has = |s: &str| s.to_lowercase().contains(q);
        (result.is_empty() || self.result.as_str() == result)
            && (q.is_empty() || has(&self.name) || has(&self.scope) || self.job.as_ref().is_some_and(|j| has(&j.name)))
    }
}

/// Names docker allows; so they are also safe as file names.
pub fn valid_name(name: &str) -> bool {
    name.len() <= 200
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
}

/// What the runner itself says at the end: "...Z: Job build completed with result: Succeeded".
fn printed_result(log: &str) -> Option<&'static str> {
    let word = log.lines().rev().find_map(|l| l.split_once("Z: Job ")?.1.rsplit_once(" completed with result: "))?.1;
    Some(match word.trim() {
        "Succeeded" | "SucceededWithIssues" => "success",
        "Failed" | "Abandoned" => "failure",
        "Canceled" | "Cancelled" => "cancelled",
        "Skipped" => "skipped",
        _ => return None,
    })
}

/// The last `n` lines.
pub fn tail(text: &str, n: usize) -> &str {
    let text = text.trim_end_matches('\n');
    match text.rmatch_indices('\n').nth(n.saturating_sub(1)) {
        Some((i, _)) => &text[i + 1..],
        None => text,
    }
}

pub struct Store {
    dir: PathBuf,
    /// Oldest first.
    items: Vec<Entry>,
}

/// The one store, in the data directory.
pub fn store() -> MutexGuard<'static, Store> {
    static S: OnceLock<Mutex<Store>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Store::open(data_dir()))).lock().unwrap_or_else(|e| e.into_inner())
}

impl Store {
    pub fn open(dir: PathBuf) -> Store {
        let p = dir.join("history.json");
        let items = match std::fs::read_to_string(&p) {
            Err(_) => Vec::new(),
            Ok(s) => serde_json::from_str(&s).unwrap_or_else(|e| {
                eprintln!("{}: {e}; kept as history.json.bad", p.display());
                let _ = std::fs::rename(&p, dir.join("history.json.bad"));
                Vec::new()
            }),
        };
        let mut s = Store { dir, items };
        s.refresh_logs();
        // entries from before this was kept, as long as their logs are there
        for i in 0..s.items.len() {
            s.learn(i);
        }
        s
    }

    /// Finds out from the kept logs how the job of an entry ended, and what its workflow is called.
    fn learn(&mut self, i: usize) {
        #[derive(Deserialize)]
        struct Kept {
            job: Option<Told>,
        }
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Told {
            conclusion: String,
            workflow: String,
        }
        let e = &self.items[i];
        if e.kind != Kind::Runner || e.job.is_none() || e.conclusion.is_some() || !e.has_log {
            return;
        }
        let told = self.read_job(&e.name).and_then(|t| serde_json::from_str::<Kept>(&t).ok()?.job).unwrap_or_default();
        let ended = Some(told.conclusion).filter(|c| !c.is_empty());
        let ended = ended.or_else(|| printed_result(&self.read_log(&e.name)?).map(String::from));
        let e = &mut self.items[i];
        e.conclusion = ended;
        if let Some(j) = e.job.as_mut().filter(|_| !told.workflow.is_empty()) {
            j.workflow = told.workflow;
        }
    }

    fn log_path(&self, name: &str) -> PathBuf {
        self.dir.join("logs").join(format!("{name}.log"))
    }

    fn has_log(&self, name: &str) -> bool {
        valid_name(name) && (self.log_path(name).is_file() || self.job_path(name).is_file())
    }

    /// Sets `has_log` to what is really there; true when something changed.
    fn refresh_logs(&mut self) -> bool {
        let there: Vec<bool> = self.items.iter().map(|e| self.has_log(&e.name)).collect();
        let mut changed = false;
        for (e, h) in self.items.iter_mut().zip(there) {
            changed |= e.has_log != h;
            e.has_log = h;
        }
        changed
    }

    fn save(&self) -> Result<(), String> {
        let text = serde_json::to_string(&self.items).map_err(|e| e.to_string())?;
        write_atomic(&self.dir.join("history.json"), &text)
    }

    /// Adds an entry; Ok(false) when it is a container that is in the history already (their names are never reused,
    /// so a container removed by hand and missed by the loop at the same time counts once).
    pub fn record(&mut self, mut e: Entry) -> Result<bool, String> {
        if e.kind == Kind::Runner && self.knows(&e.name) {
            return Ok(false);
        }
        e.has_log = self.has_log(&e.name);
        self.items.push(e);
        self.learn(self.items.len() - 1);
        let extra = self.items.len().saturating_sub(MAX_ENTRIES);
        self.items.drain(..extra);
        self.save()?;
        Ok(true)
    }

    /// Keeps a container's output (already redacted) and drops the oldest files.
    pub fn save_log(&mut self, name: &str, text: &str) -> Result<(), String> {
        if !valid_name(name) {
            return Err(format!("invalid name: {name}"));
        }
        let new = self.log_path(name);
        write_atomic(&new, text)?;
        let mut files: Vec<_> = std::fs::read_dir(self.dir.join("logs"))
            .map_err(|e| e.to_string())?
            .flatten()
            .filter(|f| f.path().extension().is_some_and(|x| x == "log"))
            .map(|f| (f.metadata().and_then(|m| m.modified()).ok(), f.path()))
            .collect();
        // newest first; the one just written always stays
        files.sort_by(|a, b| (b.1 == new).cmp(&(a.1 == new)).then_with(|| b.cmp(a)));
        for (_, p) in files.iter().skip(MAX_LOGS) {
            let _ = std::fs::remove_file(p);
        }
        if self.refresh_logs() {
            self.save()?;
        }
        Ok(())
    }

    pub fn read_log(&self, name: &str) -> Option<String> {
        if !valid_name(name) {
            return None;
        }
        std::fs::read_to_string(self.log_path(name)).ok()
    }

    fn job_path(&self, name: &str) -> PathBuf {
        self.dir.join("logs").join(format!("{name}.job.json"))
    }

    /// Keeps the log of the runner's job (joblog.rs), of as many runners as there are other logs.
    pub fn save_job(&mut self, name: &str, text: &str) -> Result<(), String> {
        if !valid_name(name) {
            return Err(format!("invalid name: {name}"));
        }
        let new = self.job_path(name);
        write_atomic(&new, text)?;
        let mut files: Vec<_> = std::fs::read_dir(self.dir.join("logs"))
            .map_err(|e| e.to_string())?
            .flatten()
            .filter(|f| f.file_name().to_string_lossy().ends_with(".job.json"))
            .map(|f| (f.metadata().and_then(|m| m.modified()).ok(), f.path()))
            .collect();
        files.sort_by(|a, b| (b.1 == new).cmp(&(a.1 == new)).then_with(|| b.cmp(a)));
        for (_, p) in files.iter().skip(MAX_LOGS) {
            let _ = std::fs::remove_file(p);
        }
        let mut changed = self.refresh_logs();
        if let Some(i) = self.items.iter().rposition(|e| e.kind == Kind::Runner && e.name == name) {
            // GitHub knows better than the runner's own output
            let before = (self.items[i].conclusion.take(), self.items[i].job.clone());
            self.learn(i);
            if self.items[i].conclusion.is_none() {
                self.items[i].conclusion = before.0.clone();
            }
            changed |= before != (self.items[i].conclusion.clone(), self.items[i].job.clone());
        }
        if changed {
            self.save()?;
        }
        Ok(())
    }

    pub fn read_job(&self, name: &str) -> Option<String> {
        if !valid_name(name) {
            return None;
        }
        std::fs::read_to_string(self.job_path(name)).ok()
    }

    /// Whether this runner is in the history.
    pub fn knows(&self, name: &str) -> bool {
        self.items.iter().any(|e| e.kind == Kind::Runner && e.name == name)
    }

    /// The newest `limit` entries that match, and how many match at all.
    pub fn query(&self, q: &str, result: &str, limit: usize) -> Value {
        let q = q.trim().to_lowercase();
        let hits: Vec<&Entry> = self.items.iter().rev().filter(|e| e.matches(&q, result.trim())).collect();
        json!({ "items": hits.iter().take(limit).collect::<Vec<_>>(), "total": hits.len() })
    }
}

pub(crate) fn write_atomic(p: &Path, text: &str) -> Result<(), String> {
    let err = |e: std::io::Error| format!("{}: {e}", p.display());
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(err)?;
    }
    let tmp = p.with_extension("tmp");
    write_private(&tmp, text)?;
    std::fs::rename(&tmp, p).map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);
    impl Dir {
        fn new(n: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("rm-history-{n}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            Dir(d)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn entry(n: u64, result: Outcome) -> Entry {
        Entry::new(&format!("rm-o-a-{n}"), "o/a", 1000 + n, 1060 + n, result, None)
    }

    #[test]
    fn keeps_the_newest_entries_across_restarts() {
        let d = Dir::new("cap");
        let mut s = Store::open(d.0.clone());
        // set directly, so the test does not write the file 500 times
        s.items = (0..MAX_ENTRIES as u64).map(|n| entry(n, Outcome::Finished)).collect();
        assert_eq!(s.record(entry(500, Outcome::Idle)), Ok(true));
        assert_eq!(s.record(entry(501, Outcome::Manual)), Ok(true));
        // the same container again, seen by someone else
        assert_eq!(s.record(Entry { started: 1502, ..entry(501, Outcome::Finished) }), Ok(false));
        let s = Store::open(d.0.clone());
        assert_eq!((s.items.len(), s.items[0].name.as_str()), (MAX_ENTRIES, "rm-o-a-2"));
        let v = s.query("", "", 2);
        assert_eq!((v["total"].as_u64(), v["items"].as_array().unwrap().len()), (Some(500), 2));
        assert_eq!(
            v["items"][0],
            json!({ "id": "rm-o-a-501-1501", "kind": "runner", "name": "rm-o-a-501", "scope": "o/a", "started": 1501, "ended": 1561, "duration_secs": 60, "result": "manual", "job": null, "has_log": false })
        );
    }

    #[test]
    fn filters_by_text_and_result() {
        let d = Dir::new("filter");
        let mut s = Store::open(d.0.clone());
        let job = Job { name: "Build Linux".into(), repo: "acme/app".into(), url: "https://github.com/x".into(), ..Default::default() };
        s.record(Entry::new("rm-acme-1", "Acme", 10, 20, Outcome::Finished, Some(job))).unwrap();
        s.record(Entry::new("rm-o-a-2", "o/a", 30, 20, Outcome::NeverRegistered, None)).unwrap();
        let names = |q: &str, r: &str| {
            let v = s.query(q, r, 200);
            let n: Vec<String> = v["items"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap().to_string()).collect();
            assert_eq!(v["total"], n.len());
            n
        };
        assert_eq!(names("", ""), ["rm-o-a-2", "rm-acme-1"]);
        assert_eq!(names(" LINUX ", ""), ["rm-acme-1"]);
        assert_eq!(names("acme", ""), ["rm-acme-1"]);
        assert_eq!(names("o/a", ""), ["rm-o-a-2"]);
        assert_eq!(names("", "never_registered"), ["rm-o-a-2"]);
        assert!(names("acme", "never_registered").is_empty());
        assert!(names("", "nonsense").is_empty());
        // the clock went back: no negative duration
        assert_eq!(s.items[1].duration_secs, 0);
    }

    #[test]
    fn knows_how_the_job_ended() {
        let d = Dir::new("ended");
        let mut s = Store::open(d.0.clone());
        let with = |n: u64| Entry { job: Some(Job { name: "build".into(), repo: "o/a".into(), ..Default::default() }), ..entry(n, Outcome::Finished) };
        let line = |r: &str| format!("x 2026-12-29 10:00:01Z: Running job: build\nx 2026-12-29 10:00:09Z: Job build completed with result: {r}\nbye");
        for (n, r) in [(1, "Succeeded"), (2, "Failed"), (3, "Canceled"), (4, "Strange")] {
            s.save_log(&with(n).name, &line(r)).unwrap();
            s.record(with(n)).unwrap();
        }
        s.record(entry(5, Outcome::Idle)).unwrap();
        let ended = |s: &Store| s.items.iter().map(|e| e.conclusion.clone().unwrap_or_default()).collect::<Vec<_>>();
        assert_eq!(ended(&s), ["success", "failure", "cancelled", "", ""]);
        // GitHub's own answer comes later, counts more, and stays
        s.save_job("rm-o-a-1", r#"{"job":{"conclusion":"failure","workflow":"CI","name":"build"},"lines":[]}"#).unwrap();
        s.save_job("rm-o-a-2", r#"{"job":null,"lines":[]}"#).unwrap();
        s.save_job("rm-o-a-9", "{}").unwrap();
        assert_eq!(ended(&s), ["failure", "failure", "cancelled", "", ""]);
        let s = Store::open(d.0.clone());
        assert_eq!((ended(&s)[0].as_str(), s.items[0].job.as_ref().unwrap().workflow.as_str()), ("failure", "CI"));
        // entries of older versions learn it from their logs
        let text = std::fs::read_to_string(d.0.join("history.json")).unwrap().replace("\"conclusion\":\"cancelled\"", "\"x\":1");
        std::fs::write(d.0.join("history.json"), text).unwrap();
        assert_eq!(ended(&Store::open(d.0.clone()))[2], "cancelled");
    }

    #[test]
    fn keeps_the_newest_logs() {
        let d = Dir::new("logs");
        let mut s = Store::open(d.0.clone());
        for n in 0..MAX_LOGS as u64 + 3 {
            let e = entry(n, Outcome::Finished);
            s.save_log(&e.name, &format!("log {n}")).unwrap();
            // file times are too coarse for this loop
            let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000 + n);
            std::fs::File::options().write(true).open(s.log_path(&e.name)).unwrap().set_modified(t).unwrap();
            s.record(e).unwrap();
        }
        assert_eq!(std::fs::read_dir(d.0.join("logs")).unwrap().count(), MAX_LOGS);
        let flags: Vec<bool> = s.items.iter().map(|e| e.has_log).collect();
        assert_eq!(flags.iter().filter(|h| **h).count(), MAX_LOGS);
        assert_eq!(&flags[..4], [false, false, false, true]);
        assert_eq!(s.read_log("rm-o-a-62").as_deref(), Some("log 62"));
        assert_eq!(s.read_log("rm-o-a-0"), None);
        assert!(s.save_log("../x", "").is_err());
        assert_eq!(s.read_log("../history"), None);
    }

    #[test]
    fn cleaned_caches_are_entries_too() {
        let d = Dir::new("cache");
        std::fs::create_dir_all(&d.0).unwrap();
        // a file from before `kind`
        let old = r#"[{"id":"rm-1-5","name":"rm-1","scope":"o/a","started":5,"ended":6,"duration_secs":1,"result":"idle","job":null,"has_log":false}]"#;
        std::fs::write(d.0.join("history.json"), old).unwrap();
        let mut s = Store::open(d.0.clone());
        assert_eq!(s.items[0].kind, Kind::Runner);
        // the same volume again and again, and it is no runner
        assert_eq!(s.record(Entry::cache("rm-cache-o.a", "o/a", "1.0 GB", 10, 12)), Ok(true));
        assert_eq!(s.record(Entry::cache("rm-cache-o.a", "o/a", "2.0 GB", 20, 21)), Ok(true));
        assert!(!s.knows("rm-cache-o.a"));
        let v = Store::open(d.0.clone()).query("", "cache_cleaned", 9);
        assert_eq!(v["total"], 2);
        assert_eq!(
            v["items"][0],
            json!({ "id": "rm-cache-o.a-20", "kind": "cache", "name": "rm-cache-o.a", "scope": "o/a", "started": 20, "ended": 21, "duration_secs": 1, "result": "cache_cleaned", "job": null, "has_log": false, "detail": "2.0 GB" })
        );
    }

    #[test]
    fn a_broken_file_is_kept_aside() {
        let d = Dir::new("broken");
        std::fs::create_dir_all(&d.0).unwrap();
        std::fs::write(d.0.join("history.json"), "{oops").unwrap();
        assert!(Store::open(d.0.clone()).items.is_empty());
        assert_eq!(std::fs::read_to_string(d.0.join("history.json.bad")).unwrap(), "{oops");
    }

    #[test]
    fn names_and_tails() {
        assert!(valid_name("rm-o-a-12ab"));
        for n in ["", "../x", ".hidden", "a/b", "a b", "-f"] {
            assert!(!valid_name(n), "{n}");
        }
        assert_eq!(tail("a\nb\nc\n", 2), "b\nc");
        assert_eq!(tail("a\nb", 5), "a\nb");
        assert_eq!(tail("", 3), "");
    }
}
