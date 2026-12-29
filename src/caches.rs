//! Server mode: one cache volume per target, mounted at /cache in all of its runners, so that packages,
//! toolchains and crates are not downloaded again by every short-lived container.
//!
//! The cleaner measures the volumes now and then, makes room in those over their limit and removes those
//! nobody used for a long time. A volume is never touched while a runner of its target runs.
//! `<data dir>/caches.json` remembers when a target last got a runner.

use crate::autoscale::{config, data_dir, docker, event, list_containers, mebibytes, now, parse_scope, Config};
use crate::history::{store, write_atomic, Entry};
use crate::sys;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const VOLUME_PREFIX: &str = "rm-cache-";
const VOLUME_FORMAT: &str = "{{.Name}}|{{.Label \"runner-manager.scope\"}}";
const MAX_GB: u64 = 10_000;
/// A volume over its limit but in use is looked at again this soon; also when docker did not answer.
const RETRY: Duration = Duration::from_secs(300);
/// The folders in a volume; jobs may run as any user, so everybody may write there. Nx 24 refuses a folder
/// others can replace, so the ones above its own are sticky.
const MAKE_DIRS: &str = "umask 0; cd /cache || exit 1
for d in npm pnpm-store yarn corepack cargo target pip toolcache go-mod go-build m2 nuget composer bundle pub ccache nx; do mkdir -p $d && chmod 0777 $d || exit 1; done
chmod 1777 nx .";
/// Counts the changes of `MAKE_DIRS`: a volume of an earlier version gets the new folders.
const LAYOUT: u32 = 3;
/// Removes whole folders, the ones not changed for longest first, until at most $1 KiB are left; prints the
/// rest. Whole folders, because a half emptied cargo registry breaks builds.
const TRIM: &str = "cd /cache || exit 1
t=$(du -sk . | cut -f1)
ls -Atr | while IFS= read -r d; do
[ \"$t\" -le \"$1\" ] && break
s=$(du -sk \"./$d\" | cut -f1)
rm -rf \"./$d\"
t=$((t-s))
done";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CacheConfig {
    pub enabled: bool,
    /// The most one target's volume may hold.
    pub max_gb: u64,
    pub auto_clean: bool,
    /// A volume whose target got no runner for so long is removed.
    pub unused_days: u64,
    /// Minutes between two looks at the volumes.
    pub check_minutes: u64,
}

impl Default for CacheConfig {
    fn default() -> Self {
        CacheConfig { enabled: true, max_gb: 10, auto_clean: true, unused_days: 14, check_minutes: 60 }
    }
}

pub fn check_max_gb(v: u64) -> Result<(), String> {
    if !(1..=MAX_GB).contains(&v) {
        return Err(format!("cache max_gb: 1-{MAX_GB}"));
    }
    Ok(())
}

impl CacheConfig {
    pub fn validate(&self) -> Result<(), String> {
        check_max_gb(self.max_gb)?;
        if !(1..=3650).contains(&self.unused_days) {
            return Err("cache unused_days: 1-3650".into());
        }
        if !(5..=10_080).contains(&self.check_minutes) {
            return Err("cache check_minutes: 5-10080".into());
        }
        Ok(())
    }
}

/// The variables that lead the tools to /cache. `cargo_target`: also the compiled crates.
pub fn env(cargo_target: bool) -> Vec<(&'static str, &'static str)> {
    let mut v = vec![
        ("npm_config_cache", "/cache/npm"),
        ("npm_config_store_dir", "/cache/pnpm-store"),
        // pnpm 11 no longer reads npm_config_*
        ("pnpm_config_store_dir", "/cache/pnpm-store"),
        ("YARN_CACHE_FOLDER", "/cache/yarn"),
        ("COREPACK_HOME", "/cache/corepack"),
        ("CARGO_HOME", "/cache/cargo"),
        ("PIP_CACHE_DIR", "/cache/pip"),
        ("RUNNER_TOOL_CACHE", "/cache/toolcache"),
        // the runner image sets it, and some installers of the setup-* actions prefer it: both must agree
        ("AGENT_TOOLSDIRECTORY", "/cache/toolcache"),
        ("GOMODCACHE", "/cache/go-mod"),
        ("GOCACHE", "/cache/go-build"),
        // read by mvn 3.9 and newer. No GRADLE_USER_HOME: its locks do not work between containers, two
        // runners of one target would wait for each other until one fails
        ("MAVEN_ARGS", "-Dmaven.repo.local=/cache/m2"),
        // only the downloads: the locks of the unpacked packages are in /tmp, so not shared either
        ("NUGET_HTTP_CACHE_PATH", "/cache/nuget"),
        ("COMPOSER_CACHE_DIR", "/cache/composer"),
        ("BUNDLE_USER_CACHE", "/cache/bundle"),
        ("PUB_CACHE", "/cache/pub"),
        ("CCACHE_DIR", "/cache/ccache"),
    ];
    if cargo_target {
        v.push(("CARGO_TARGET_DIR", "/cache/target"));
    }
    v
}

/// Where Nx keeps results. Since version 20 it finds them only through its index in the workspace data, and
/// two jobs must not share that at the same time (it also holds the project graph of the branch): each runner
/// of a target has a place number of its own, and the next one with this number goes on with it.
pub fn nx_env(slot: u32) -> [(&'static str, String); 2] {
    [("NX_CACHE_DIRECTORY", format!("/cache/nx/{slot}/cache")), ("NX_WORKSPACE_DATA_DIRECTORY", format!("/cache/nx/{slot}/data"))]
}

/// The volume of a target. GitHub's names have no case, and an owner's name has no dot: `.` for `/` keeps
/// a-b/c and a/b-c apart.
pub fn volume_name(scope: &str) -> String {
    format!("{VOLUME_PREFIX}{}", scope.to_lowercase().replace('/', "."))
}

fn scope_of(volume: &str) -> String {
    volume.strip_prefix(VOLUME_PREFIX).unwrap_or(volume).replacen('.', "/", 1)
}

// ---- what is known about the volumes -----------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Record {
    scope: String,
    /// Unix seconds: when the target last got a runner, and since when the volume is known.
    last_used: Option<u64>,
    seen: u64,
    /// The `LAYOUT` its folders were made for; 0 = none yet.
    layout: u32,
    size_mb: f64,
    /// The image of the last runner: it is on this machine, so helpers can use it.
    image: String,
}

/// By volume.
type Records = BTreeMap<String, Record>;

fn records() -> MutexGuard<'static, Records> {
    static S: OnceLock<Mutex<Records>> = OnceLock::new();
    let load = || std::fs::read_to_string(data_dir().join("caches.json")).ok().and_then(|s| serde_json::from_str(&s).ok());
    S.get_or_init(|| Mutex::new(load().unwrap_or_default())).lock().unwrap_or_else(|e| e.into_inner())
}

/// Changes the records and saves them.
fn update<T>(f: impl FnOnce(&mut Records) -> T) -> T {
    let (r, saved) = {
        let mut m = records();
        let r = f(&mut m);
        let text = serde_json::to_string(&*m).map_err(|e| e.to_string());
        (r, text.and_then(|t| write_atomic(&data_dir().join("caches.json"), &t)))
    };
    if let Err(e) = saved {
        event("warn", format!("caches.json: {e}"));
    }
    r
}

/// Held while a runner with a volume starts and while a volume is emptied: never both at once.
pub fn mounting() -> MutexGuard<'static, ()> {
    static M: Mutex<()> = Mutex::new(());
    M.lock().unwrap_or_else(|e| e.into_inner())
}

fn run(args: &[&str]) -> Result<String, String> {
    let mut c = docker();
    c.args(args);
    let o = sys::run(c, None)?;
    if o.ok {
        Ok(o.stdout)
    } else {
        Err(o.text())
    }
}

/// A shell script as root in a short-lived container with the volume.
fn in_volume(volume: &str, image: &str, script: &str, arg: &str) -> Result<String, String> {
    run(&["run", "--rm", "--user", "root", "--network", "none", "--entrypoint", "sh", "-v", &format!("{volume}:/cache"), image, "-c", script, "sh", arg])
}

/// Makes the target's volume ready for a runner with this image. Call with `mounting()` held.
pub fn prepare(scope: &str, image: &str) -> Result<String, String> {
    let volume = volume_name(scope);
    let ready = records().get(&volume).is_some_and(|r| r.layout == LAYOUT);
    if ready && run(&["volume", "inspect", &volume]).is_ok() {
        return Ok(volume);
    }
    run(&["volume", "create", "--label", "runner-manager=1", "--label", &format!("runner-manager.scope={scope}"), &volume])?;
    in_volume(&volume, image, MAKE_DIRS, "")?;
    update(|m| {
        let r = m.entry(volume.clone()).or_insert_with(|| Record { seen: now(), ..Default::default() });
        (r.scope, r.image, r.layout) = (scope.into(), image.into(), LAYOUT);
    });
    Ok(volume)
}

/// A runner with this volume has started.
pub fn used(volume: &str, image: &str) {
    update(|m| {
        if let Some(r) = m.get_mut(volume) {
            r.last_used = Some(now());
            r.image = image.into();
        }
    });
}

/// For the web UI. `running` are the targets with a running runner.
pub fn snapshot(cfg: &Config, running: &HashSet<String>) -> Vec<Value> {
    let busy: HashSet<String> = running.iter().map(|s| volume_name(s)).collect();
    records()
        .iter()
        .map(|(v, r)| {
            json!({
                "scope": r.scope,
                "volume": v,
                "size_mb": r.size_mb,
                "limit_mb": cfg.cache_limit_mb(&r.scope),
                "last_used": r.last_used,
                "in_use": busy.contains(v),
            })
        })
        .collect()
}

// ---- cleaning ----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Keep,
    /// Nobody used it for too long.
    Remove,
    /// Too big.
    Trim,
}

fn judge(c: &CacheConfig, r: &Record, limit_mb: u64, in_use: bool, now: u64) -> Verdict {
    if in_use {
        return Verdict::Keep;
    }
    let idle = now.saturating_sub(r.last_used.unwrap_or(r.seen));
    if idle > c.unused_days * 86_400 {
        Verdict::Remove
    } else if r.size_mb > limit_mb as f64 {
        Verdict::Trim
    } else {
        Verdict::Keep
    }
}

/// The volumes that runners use right now.
fn volumes_in_use() -> Result<HashSet<String>, String> {
    Ok(list_containers()?.iter().filter(|f| f.running).map(|f| volume_name(&f.scope)).collect())
}

/// `du -sk /c/*`: KiB per mount number.
fn parse_du(out: &str) -> BTreeMap<usize, f64> {
    let line = |l: &str| {
        let (kb, dir) = l.split_once('\t')?;
        Some((dir.strip_prefix("/c/")?.parse().ok()?, kb.trim().parse::<f64>().ok()? / 1024.0))
    };
    out.lines().filter_map(line).collect()
}

/// `docker system df -v --format '{{json .}}'`: MiB per volume.
fn parse_df(out: &str) -> BTreeMap<String, f64> {
    out.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .flat_map(|v| v["Volumes"].as_array().cloned().unwrap_or_default())
        .filter_map(|v| Some((v["Name"].as_str()?.to_string(), mebibytes(v["Size"].as_str()?)?)))
        .collect()
}

/// The sizes in MiB, from one call. `du` in a helper container reads only our volumes; docker's own
/// answer walks through every volume and image of the machine, so it is the second choice.
fn sizes(volumes: &[String], images: &[String]) -> Result<BTreeMap<String, f64>, String> {
    let mounts: Vec<String> = volumes.iter().enumerate().map(|(i, v)| format!("{v}:/c/{i}:ro")).collect();
    for image in images {
        let mut c = docker();
        c.args(["run", "--rm", "--pull", "never", "--user", "root", "--network", "none", "--entrypoint", "sh"]);
        mounts.iter().for_each(|m| {
            c.args(["-v", m]);
        });
        c.args([image, "-c", "du -sk /c/*"]);
        // a file that goes away meanwhile makes du complain; what it printed still counts
        let found = sys::run(c, None).map(|o| parse_du(&o.stdout)).unwrap_or_default();
        if found.len() == volumes.len() {
            return Ok(volumes.iter().cloned().zip(found.into_values()).collect());
        }
    }
    run(&["system", "df", "-v", "--format", "{{json .}}"]).map(|o| parse_df(&o))
}

/// Images that are probably here, best first.
fn helper_images(cfg: &Config, own: Option<&str>) -> Vec<String> {
    let mut v: Vec<String> = own.map(String::from).into_iter().collect();
    v.extend(records().values().map(|r| r.image.clone()));
    v.push(cfg.image.clone());
    let mut seen = HashSet::new();
    v.retain(|i| !i.is_empty() && seen.insert(i.clone()));
    v.truncate(3);
    v
}

/// Removes a volume. It comes back empty with the next runner.
fn remove(volume: &str) -> Result<(), String> {
    run(&["volume", "rm", volume])?;
    update(|m| m.remove(volume));
    Ok(())
}

/// Makes room until at most `limit_mb` are left.
fn trim(cfg: &Config, volume: &str, r: &Record, limit_mb: i64) -> Result<(), String> {
    let script = format!("{TRIM}\n{MAKE_DIRS}\ndu -sk . | cut -f1");
    for image in helper_images(cfg, Some(&r.image)) {
        if let Ok(o) = in_volume(volume, &image, &script, &(limit_mb * 1024).to_string()) {
            let kb: f64 = o.lines().last().and_then(|l| l.trim().parse().ok()).unwrap_or(0.0);
            update(|m| {
                if let Some(r) = m.get_mut(volume) {
                    r.size_mb = (kb / 1024.0).round();
                }
            });
            return Ok(());
        }
    }
    // no image for a helper here
    remove(volume)
}

fn gb(mb: f64) -> String {
    format!("{:.1} GB", mb / 1024.0)
}

/// Into the events and the history.
fn report(volume: &str, scope: &str, started: u64, detail: &str) {
    event("info", format!("Cache {scope}: geleert / cleaned ({detail})"));
    let r = store().record(Entry::cache(volume, scope, detail, started, now()));
    if let Err(e) = r {
        event("warn", format!("{volume}: history.json: {e}"));
    }
}

/// One look at the volumes. `forced` cleans even when the automatic cleaner is off. Ok(true) = something
/// is too big but in use: look again soon.
fn check(forced: bool) -> Result<bool, String> {
    let cfg = config();
    let listed = run(&["volume", "ls", "--filter", &format!("name={VOLUME_PREFIX}"), "--format", VOLUME_FORMAT])?;
    let found: BTreeMap<String, String> = listed
        .lines()
        .map(|l| l.split_once('|').unwrap_or((l, "")))
        // docker's filter also finds the name in the middle
        .filter(|(v, _)| v.starts_with(VOLUME_PREFIX))
        .map(|(v, s)| (v.to_string(), if s.is_empty() { scope_of(v) } else { s.to_string() }))
        .collect();
    let volumes: Vec<String> = found.keys().cloned().collect();
    let sizes = if volumes.is_empty() { BTreeMap::new() } else { sizes(&volumes, &helper_images(&cfg, None))? };
    let known = update(|m| {
        // one that was made meanwhile is not in the list, but young
        m.retain(|v, r| found.contains_key(v) || now().saturating_sub(r.last_used.unwrap_or(r.seen)) < 3600);
        for (v, scope) in &found {
            let r = m.entry(v.clone()).or_insert_with(|| Record { scope: scope.clone(), seen: now(), ..Default::default() });
            r.size_mb = sizes.get(v).map_or(r.size_mb, |s| s.round());
        }
        m.clone()
    });
    let mut again = false;
    if !cfg.cache.auto_clean && !forced {
        return Ok(false);
    }
    for (v, r) in known.iter().filter(|(v, _)| found.contains_key(*v)) {
        let limit = cfg.cache_limit_mb(&r.scope);
        if judge(&cfg.cache, r, limit, false, now()) == Verdict::Keep {
            continue;
        }
        let _lock = mounting();
        // a runner may have started, or somebody emptied it, since it was measured
        let Some(r) = records().get(v).cloned() else { continue };
        let started = now();
        let (done, detail) = match judge(&cfg.cache, &r, limit, volumes_in_use()?.contains(v), started) {
            Verdict::Keep => {
                again |= r.size_mb > limit as f64;
                continue;
            }
            Verdict::Remove => (remove(v), format!("{}, > {} Tage unbenutzt / days unused", gb(r.size_mb), cfg.cache.unused_days)),
            Verdict::Trim => (trim(&cfg, v, &r, limit as i64), format!("{} > {}, Limit / over the limit", gb(r.size_mb), gb(limit as f64))),
        };
        match done {
            Ok(()) => report(v, &r.scope, started, &detail),
            Err(e) => event("warn", format!("Cache {}: {e}", r.scope)),
        }
    }
    Ok(again)
}

/// Empties a target's cache by hand, or every cache with "*". Err: some are in use (the others are empty now).
pub fn clear(target: &str) -> Result<(), String> {
    let volumes: Vec<String> = if target == "*" {
        records().keys().cloned().collect()
    } else if parse_scope(target).valid() {
        vec![volume_name(target)]
    } else {
        return Err(format!("Ungültiges Ziel / invalid target: {target}"));
    };
    let cfg = config();
    let mut refused = Vec::new();
    for v in volumes {
        let _lock = mounting();
        let Some(r) = records().get(&v).cloned() else {
            if target != "*" {
                return Err(format!("{target}: kein Cache / no cache"));
            }
            continue;
        };
        if volumes_in_use()?.contains(&v) {
            refused.push(r.scope);
            continue;
        }
        let started = now();
        // docker keeps the volume of an ended runner that is still shown: then only the contents go
        remove(&v).or_else(|_| trim(&cfg, &v, &r, -1))?;
        report(&v, &r.scope, started, &format!("{}, von Hand / by hand", gb(r.size_mb)));
    }
    if refused.is_empty() {
        Ok(())
    } else {
        Err(format!("Cache in Benutzung, ein Runner läuft / cache in use, a runner is running: {}", refused.join(", ")))
    }
}

static CLEAN_NOW: AtomicBool = AtomicBool::new(false);

/// Runs the cleaner now, in the background.
pub fn clean_now() {
    CLEAN_NOW.store(true, Ordering::SeqCst);
}

/// Starts the background cleaner.
pub fn start() {
    std::thread::spawn(|| {
        let mut forced = false;
        loop {
            let r = check(forced);
            if let (Err(e), true) = (&r, forced) {
                event("warn", format!("Cache: {e}"));
            }
            let t = Instant::now();
            loop {
                forced = CLEAN_NOW.swap(false, Ordering::SeqCst);
                let wait = if r == Ok(false) { Duration::from_secs(config().cache.check_minutes * 60) } else { RETRY };
                if forced || t.elapsed() >= wait {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volumes_are_separate_per_target() {
        assert_eq!(volume_name("Acme/My_App.js"), "rm-cache-acme.my_app.js");
        assert_eq!(volume_name("acme"), "rm-cache-acme");
        assert_ne!(volume_name("a-b/c"), volume_name("a/b-c"));
        for s in ["acme/my_app.js", "acme"] {
            assert_eq!(scope_of(&volume_name(s)), s);
        }
    }

    #[test]
    fn the_cleaner_decides() {
        const DAY: u64 = 86_400;
        let c = CacheConfig { unused_days: 14, ..Default::default() };
        let now = 1000 * DAY;
        let r = |size_mb: f64, days: u64| Record { size_mb, last_used: Some(now - days * DAY), ..Default::default() };
        assert_eq!(judge(&c, &r(10240.0, 14), 10240, false, now), Verdict::Keep);
        assert_eq!(judge(&c, &r(10241.0, 14), 10240, false, now), Verdict::Trim);
        assert_eq!(judge(&c, &r(1.0, 15), 10240, false, now), Verdict::Remove);
        assert_eq!(judge(&c, &r(99999.0, 15), 10240, false, now), Verdict::Remove);
        // in use: whatever its size and age
        assert_eq!(judge(&c, &r(99999.0, 99), 10240, true, now), Verdict::Keep);
        // never used as far as we know: counts from when it was first seen
        let new = |seen| Record { seen, ..Default::default() };
        assert_eq!(judge(&c, &new(now - 13 * DAY), 1, false, now), Verdict::Keep);
        assert_eq!(judge(&c, &new(now - 15 * DAY), 1, false, now), Verdict::Remove);
        // the clock went back
        assert_eq!(judge(&c, &new(now + DAY), 1, false, now), Verdict::Keep);
    }

    #[test]
    fn tools_are_led_to_the_cache() {
        let e: BTreeMap<_, _> = env(false).into_iter().collect();
        for (k, v) in [
            ("npm_config_cache", "/cache/npm"),
            ("npm_config_store_dir", "/cache/pnpm-store"),
            ("YARN_CACHE_FOLDER", "/cache/yarn"),
            ("CARGO_HOME", "/cache/cargo"),
            ("PIP_CACHE_DIR", "/cache/pip"),
            ("RUNNER_TOOL_CACHE", "/cache/toolcache"),
            ("GOMODCACHE", "/cache/go-mod"),
            ("COMPOSER_CACHE_DIR", "/cache/composer"),
        ] {
            assert_eq!(e.get(k), Some(&v), "{k}");
        }
        assert!(!e.contains_key("CARGO_TARGET_DIR"));
        assert!(env(true).contains(&("CARGO_TARGET_DIR", "/cache/target")));
        // every folder is made beforehand
        for (_, v) in env(true) {
            let dir = v.split_once("/cache/").unwrap().1;
            assert!(MAKE_DIRS.split([' ', ';']).any(|w| w == dir), "{dir}");
        }
    }

    #[test]
    fn reads_sizes() {
        assert_eq!(parse_du("2048\t/c/0\n512\t/c/10\ndu: x\n"), [(0, 2.0), (10, 0.5)].into());
        let df = r#"{"Images":[],"Volumes":[{"Name":"rm-cache-a","Size":"1.5GB","Links":"0"},{"Name":"b","Size":"0B"},{"Name":"c","Size":"N/A"}]}"#;
        let v = parse_df(df);
        assert_eq!(v.len(), 2);
        assert_eq!((v["rm-cache-a"].round(), v["b"]), (1431.0, 0.0));
    }

    /// The script on a real folder in place of /cache.
    #[cfg(target_os = "linux")]
    #[test]
    fn trims_the_oldest_folders_first() {
        let d = std::env::temp_dir().join(format!("rm-trim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for (n, age) in [("npm", 300), ("cargo", 200), ("my dir", 100)] {
            let p = d.join(n);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("f"), vec![1u8; 400 * 1024]).unwrap();
            let t = std::time::SystemTime::now() - Duration::from_secs(age);
            std::fs::File::open(&p).unwrap().set_modified(t).unwrap();
        }
        let sh = |limit: &str| {
            let mut c = std::process::Command::new("sh");
            let script = format!("{TRIM}\n{MAKE_DIRS}\ndu -sk . | cut -f1").replace("/cache", d.to_str().unwrap());
            c.args(["-c", &script, "sh", limit]);
            let o = sys::run(c, None).unwrap();
            assert!(o.ok, "{}", o.text());
            o.stdout.lines().last().unwrap().trim().parse::<u64>().unwrap()
        };
        let left = |n: &str| d.join(n).join("f").exists();
        assert!(sh("1000") < 1000);
        assert_eq!((left("npm"), left("cargo"), left("my dir")), (false, true, true));
        assert!(d.join("npm").is_dir());
        assert!(sh("-1") < 100);
        assert!(!left("cargo") && !d.join("my dir").exists() && d.join("cargo").is_dir());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_settings_are_validated() {
        assert_eq!(CacheConfig::default().validate(), Ok(()));
        for c in [
            CacheConfig { max_gb: 0, ..Default::default() },
            CacheConfig { max_gb: MAX_GB + 1, ..Default::default() },
            CacheConfig { unused_days: 0, ..Default::default() },
            CacheConfig { check_minutes: 4, ..Default::default() },
        ] {
            assert!(c.validate().is_err(), "{c:?}");
        }
    }
}
