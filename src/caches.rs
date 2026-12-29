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
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};
use std::time::{Duration, Instant};

const VOLUME_PREFIX: &str = "rm-cache-";
const VOLUME_FORMAT: &str = "{{.Name}}|{{.Label \"runner-manager.scope\"}}";
const MAX_GB: u64 = 10_000;
/// A volume over its limit but in use is looked at again this soon; also when docker did not answer.
const RETRY: Duration = Duration::from_secs(300);
/// How long the start of a runner waits for the cleaner, and for each step that makes the volume ready.
const MOUNT_WAIT: Duration = Duration::from_secs(3);
const PREPARE_LIMIT: Duration = Duration::from_secs(60);
/// The folders in a volume; jobs may run as any user, so everybody may write there. Nx 24 refuses a folder
/// others can replace, so the ones above its own are sticky.
///
/// `rust/<place>` belongs to one runner at a time, like `nx/<place>`: its build output and its CARGO_HOME.
/// Cargo's locks keep two cargos apart, but not the actions that tidy up after a job: `Swatinem/rust-cache` deletes the
/// unpacked sources in CARGO_HOME, and a cargo in another runner then fails with "could not execute process
/// `rustc ...`: No such file or directory". What was downloaded is shared through links, with the locks of cargo
/// that belong to it.
const MAKE_DIRS: &str = "umask 0; cd /cache || exit 1
for d in npm yarn corepack cargo target pip pnpm tools go-mod go-build m2 nuget composer bundle pub ccache nx rust; do mkdir -p $d && chmod 0777 $d || exit 1; done
chmod 1777 nx rust pnpm tools .
mkdir -p cargo/registry/cache cargo/registry/index cargo/git/db || exit 1
: >> cargo/.package-cache; : >> cargo/.package-cache-mutate
for r in rust/*; do
[ -d \"$r\" ] || continue
mkdir -p \"$r/target\" \"$r/home/registry\" \"$r/home/git\" \"pnpm/${r#rust/}\" \"tools/${r#rust/}\" || exit 1
for f in registry/cache registry/index git/db .package-cache .package-cache-mutate; do
[ -e \"$r/home/$f\" ] || [ -L \"$r/home/$f\" ] || ln -s \"/cache/cargo/$f\" \"$r/home/$f\"
done
done";
/// Counts the changes of `MAKE_DIRS`: a volume of an earlier version gets the new folders.
pub const LAYOUT: u32 = 5;
/// What the runners of an earlier version left: the build output, pnpm's store and the tools they shared.
const DROP_OLD: &str = "cd /cache || exit 1
rm -rf target cargo/registry/src cargo/git/checkouts pnpm-store toolcache";
/// Every folder of a volume, the ones not changed for longest first. Those of the places one by one.
const ALL_FOLDERS: &str = "ls -tr -d -- * .[!.]* nx/* rust/* pnpm/* tools/* 2>/dev/null | grep -vx -e nx -e rust -e pnpm -e tools";

/// Removes whole folders in the order `from` prints them, until at most $1 KiB are left; prints which. Whole
/// folders, because a half emptied cargo registry breaks builds.
fn trim_script(from: &str) -> String {
    format!(
        "cd /cache || exit 1
t=$(du -sk . | cut -f1)
{from} | while IFS= read -r d; do
[ \"$t\" -le \"$1\" ] && break
[ -e \"./$d\" ] || [ -L \"./$d\" ] || continue
s=$(du -sk \"./$d\" | cut -f1)
rm -rf \"./$d\"
echo \"gone $d\"
t=$((t-s))
done"
    )
}

/// The folders of these places, in this order.
fn folders_of(slots: &[u32]) -> String {
    let all: Vec<String> = slots.iter().map(|n| format!("rust/{n} nx/{n} pnpm/{n} tools/{n}")).collect();
    format!("printf '%s\\n' {}", all.join(" "))
}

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

/// The variables that lead the tools to /cache. `cargo_target`: also the compiled crates. `slot`: the runner's place.
///
/// Some folders are not shared by the runners of a target; each has a place number of its own, and the next one with
/// this number goes on with its folders:
/// - `pnpm/<place>`: pnpm 11 keeps its index in one SQLite file. While one install writes there, all others wait
///   without a word and without an end (a lock held for 60 s made an install of 4 s take 63 s), and on a slow disk
///   writing takes long;
/// - `tools/<place>`: a setup-* action that does not find its tool deletes the folder before it unpacks it, also
///   when another runner has just put it there and works with it. And workflows put pnpm's store in here;
/// - `rust/<place>`, see `MAKE_DIRS`;
/// - `nx/<place>`: since version 20 Nx finds results only through its index in the workspace data, and two jobs must
///   not share that at the same time (it also holds the project graph of the branch).
pub fn env(cargo_target: bool, slot: u32) -> Vec<(&'static str, String)> {
    let mut v: Vec<(&'static str, String)> = [
        ("npm_config_cache", "/cache/npm"),
        ("YARN_CACHE_FOLDER", "/cache/yarn"),
        ("COREPACK_HOME", "/cache/corepack"),
        ("PIP_CACHE_DIR", "/cache/pip"),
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
    ]
    .map(|(k, v)| (k, v.to_string()))
    .into();
    // the first is for pnpm up to 10, the second for later ones. They win over `pnpm config set store-dir`
    for k in ["npm_config_store_dir", "pnpm_config_store_dir"] {
        v.push((k, format!("/cache/pnpm/{slot}")));
    }
    // the runner image sets the second, and some installers of the setup-* actions prefer it: both must agree
    for k in ["RUNNER_TOOL_CACHE", "AGENT_TOOLSDIRECTORY"] {
        v.push((k, format!("/cache/tools/{slot}")));
    }
    v.push(("CARGO_HOME", format!("/cache/rust/{slot}/home")));
    if cargo_target {
        v.push(("CARGO_TARGET_DIR", format!("/cache/rust/{slot}/target")));
    }
    v.push(("NX_CACHE_DIRECTORY", format!("/cache/nx/{slot}/cache")));
    v.push(("NX_WORKSPACE_DATA_DIRECTORY", format!("/cache/nx/{slot}/data")));
    v
}

/// The PATH of an image whose profile has the programs of `cargo install` in it (`/cache/cargo/bin`), with the place's
/// own folder instead. `None` = nothing to change, or the image is not here yet.
pub fn path_for(image: &str, slot: u32) -> Option<String> {
    let env = run(&["image", "inspect", "--format", "{{range .Config.Env}}{{println .}}{{end}}", image]).ok()?;
    let path = env.lines().find_map(|l| l.strip_prefix("PATH="))?;
    let (old, own) = ("/cache/cargo/bin", format!("/cache/rust/{slot}/home/bin"));
    path.split(':').any(|d| d == old).then(|| path.split(':').map(|d| if d == old { &own } else { d }).collect::<Vec<_>>().join(":"))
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
    /// The places a runner had, and when one last did.
    slots: BTreeMap<u32, u64>,
    /// There is still what runners of an earlier version shared (`DROP_OLD`).
    old: bool,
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
fn mounting() -> MutexGuard<'static, ()> {
    lock().lock().unwrap_or_else(|e| e.into_inner())
}

fn lock() -> &'static Mutex<()> {
    static M: Mutex<()> = Mutex::new(());
    &M
}

/// For the start of a runner: cleaning a big volume on a slow disk takes many minutes, and nobody shall wait for
/// that. `None` = it is not over yet.
pub fn try_mounting() -> Option<MutexGuard<'static, ()>> {
    let t = Instant::now();
    loop {
        match lock().try_lock() {
            Ok(g) => return Some(g),
            Err(TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(TryLockError::WouldBlock) if t.elapsed() < MOUNT_WAIT => std::thread::sleep(Duration::from_millis(100)),
            Err(TryLockError::WouldBlock) => return None,
        }
    }
}

fn run(args: &[&str]) -> Result<String, String> {
    run_within(args, None)
}

fn run_within(args: &[&str], limit: Option<Duration>) -> Result<String, String> {
    let mut c = docker();
    c.args(args);
    let o = match limit {
        Some(l) => sys::run_within(c, None, l)?,
        None => sys::run(c, None)?,
    };
    if o.ok {
        Ok(o.stdout)
    } else {
        Err(o.text())
    }
}

/// A shell script as root in a short-lived container with the volume.
fn in_volume(volume: &str, image: &str, script: &str, arg: &str, limit: Option<Duration>) -> Result<String, String> {
    run_within(&["run", "--rm", "--user", "root", "--network", "none", "--entrypoint", "sh", "-v", &format!("{volume}:/cache"), image, "-c", script, "sh", arg], limit)
}

/// Makes the target's volume ready for a runner with this image at this place. Call with `try_mounting()` held.
pub fn prepare(scope: &str, image: &str, slot: u32) -> Result<String, String> {
    let (volume, limit) = (volume_name(scope), Some(PREPARE_LIMIT));
    let ready = records().get(&volume).is_some_and(|r| r.layout == LAYOUT && r.slots.contains_key(&slot));
    if ready && run_within(&["volume", "inspect", &volume], limit).is_ok() {
        return Ok(volume);
    }
    run_within(&["volume", "create", "--label", "runner-manager=1", "--label", &format!("runner-manager.scope={scope}"), &volume], limit)?;
    in_volume(&volume, image, &format!("umask 0; mkdir -p \"/cache/rust/$1\" || exit 1\n{MAKE_DIRS}"), &slot.to_string(), limit)?;
    update(|m| {
        let r = m.entry(volume.clone()).or_insert_with(|| Record { seen: now(), ..Default::default() });
        r.old |= (1..LAYOUT).contains(&r.layout);
        (r.scope, r.image, r.layout) = (scope.into(), image.into(), LAYOUT);
        r.slots.insert(slot, now());
    });
    Ok(volume)
}

/// A runner with this volume has started at this place.
pub fn used(volume: &str, image: &str, slot: u32) {
    update(|m| {
        if let Some(r) = m.get_mut(volume) {
            r.last_used = Some(now());
            r.slots.insert(slot, now());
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

/// The volumes that runners use right now, with the places they have.
fn volumes_in_use() -> Result<BTreeMap<String, BTreeSet<u32>>, String> {
    let mut m: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    list_containers()?.iter().filter(|f| f.running).for_each(|f| _ = m.entry(volume_name(&f.scope)).or_default().insert(f.slot));
    Ok(m)
}

/// The places no runner has right now, the one unused for longest first. With `days`: only those unused for longer.
fn free_places(r: &Record, taken: &BTreeSet<u32>, days: Option<u64>, now: u64) -> Vec<u32> {
    let old = |t: u64| days.is_none_or(|d| now.saturating_sub(t) > d * 86_400);
    let mut v: Vec<(u64, u32)> = r.slots.iter().filter(|(n, t)| !taken.contains(n) && old(**t)).map(|(n, t)| (*t, *n)).collect();
    v.sort();
    v.into_iter().map(|(_, n)| n).collect()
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

/// Runs a script that removes something, makes the folders again and notes the new size. Ok(false) = no image for a
/// helper is here.
fn tidy(cfg: &Config, volume: &str, r: &Record, script: &str, arg: &str) -> bool {
    let script = format!("{script}\n{MAKE_DIRS}\ndu -sk . | cut -f1");
    for image in helper_images(cfg, Some(&r.image)) {
        if let Ok(o) = in_volume(volume, &image, &script, arg, None) {
            let kb: f64 = o.lines().last().and_then(|l| l.trim().parse().ok()).unwrap_or(0.0);
            let gone: Vec<u32> = o.lines().filter_map(|l| l.strip_prefix("gone rust/")?.parse().ok()).collect();
            update(|m| {
                if let Some(r) = m.get_mut(volume) {
                    r.size_mb = (kb / 1024.0).round();
                    // the next runner there makes it again
                    r.slots.retain(|n, _| !gone.contains(n));
                }
            });
            return true;
        }
    }
    false
}

/// Makes room until at most `limit_mb` are left. Only while no runner uses the volume.
fn trim(cfg: &Config, volume: &str, r: &Record, limit_mb: i64) -> Result<(), String> {
    // the date of a folder does not say when somebody last used what is deeper in it
    let dates: String = r.slots.iter().map(|(n, t)| format!("touch -c -d @{t} rust/{n} nx/{n} pnpm/{n} tools/{n}\n")).collect();
    let script = format!("cd /cache || exit 1\n{dates}{}", trim_script(ALL_FOLDERS));
    if tidy(cfg, volume, r, &script, &(limit_mb * 1024).to_string()) {
        return Ok(());
    }
    remove(volume)
}

/// Removes the folders of these places until at most `limit_mb` are left: nobody else uses them, so also while
/// runners at other places work. With `mounting()` held no new one comes in between.
fn trim_places(cfg: &Config, volume: &str, r: &Record, places: &[u32], limit_mb: i64) -> Result<(), String> {
    let done = tidy(cfg, volume, r, &trim_script(&folders_of(places)), &(limit_mb * 1024).to_string());
    done.then_some(()).ok_or_else(|| "kein Image für das Aufräumen da / no image here to clean with".to_string())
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
    let days = Some(cfg.cache.unused_days);
    for (v, r) in known.iter().filter(|(v, _)| found.contains_key(*v)) {
        let limit = cfg.cache_limit_mb(&r.scope);
        if judge(&cfg.cache, r, limit, false, now()) == Verdict::Keep && !r.old && free_places(r, &BTreeSet::new(), days, now()).is_empty() {
            continue;
        }
        let _lock = mounting();
        // a runner may have started, or somebody emptied it, since it was measured
        let Some(r) = records().get(v).cloned() else { continue };
        let started = now();
        let mut in_use = volumes_in_use()?;
        let taken = in_use.remove(v);
        let list = |p: &[u32]| p.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");
        let (done, detail) = match judge(&cfg.cache, &r, limit, taken.is_some(), started) {
            Verdict::Keep => {
                let (idle, taken) = (taken.is_none(), taken.unwrap_or_default());
                // a runner may work for longer than that
                update(|m| m.get_mut(v).map(|r| r.slots.iter_mut().filter(|(n, _)| taken.contains(n)).for_each(|(_, t)| *t = started)));
                let too_big = r.size_mb > limit as f64;
                let (stale, free) = (free_places(&r, &taken, days, started), free_places(&r, &taken, None, started));
                if idle && r.old {
                    let done = tidy(&cfg, v, &r, DROP_OLD, "");
                    update(|m| m.get_mut(v).map(|r| r.old = !done));
                    (Ok(()), "gemeinsame Ordner von früher (Rust-Build, pnpm, Werkzeuge) / folders shared by earlier versions (Rust build, pnpm, tools)".to_string())
                } else if !stale.is_empty() {
                    (trim_places(&cfg, v, &r, &stale, -1), format!("Runner-Plätze / runner places {}, > {} Tage unbenutzt / days unused", list(&stale), cfg.cache.unused_days))
                } else if too_big && !free.is_empty() {
                    again = true;
                    let detail = format!("{} > {}, freie Runner-Plätze / free runner places {}", gb(r.size_mb), gb(limit as f64), list(&free));
                    (trim_places(&cfg, v, &r, &free, limit as i64), detail)
                } else {
                    again |= too_big;
                    continue;
                }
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
        if volumes_in_use()?.contains_key(&v) {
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
        let e: BTreeMap<_, _> = env(false, 2).into_iter().collect();
        for (k, v) in [
            ("npm_config_cache", "/cache/npm"),
            ("npm_config_store_dir", "/cache/pnpm/2"),
            ("pnpm_config_store_dir", "/cache/pnpm/2"),
            ("YARN_CACHE_FOLDER", "/cache/yarn"),
            ("CARGO_HOME", "/cache/rust/2/home"),
            ("NX_CACHE_DIRECTORY", "/cache/nx/2/cache"),
            ("PIP_CACHE_DIR", "/cache/pip"),
            ("RUNNER_TOOL_CACHE", "/cache/tools/2"),
            ("AGENT_TOOLSDIRECTORY", "/cache/tools/2"),
            ("GOMODCACHE", "/cache/go-mod"),
            ("COMPOSER_CACHE_DIR", "/cache/composer"),
        ] {
            assert_eq!(e.get(k).map(String::as_str), Some(v), "{k}");
        }
        assert!(!e.contains_key("CARGO_TARGET_DIR"));
        assert!(env(true, 3).contains(&("CARGO_TARGET_DIR", "/cache/rust/3/target".into())));
        // every folder is made beforehand
        for (_, v) in env(true, 1) {
            let dir = v.split_once("/cache/").unwrap().1.split('/').next().unwrap();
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

    #[test]
    fn free_places_are_the_ones_without_a_runner() {
        const DAY: u64 = 86_400;
        let now = 1000 * DAY;
        let r = Record { slots: [(1, now), (2, now - 3 * DAY), (3, now - 20 * DAY), (4, now - 30 * DAY)].into(), ..Default::default() };
        let free = |taken: &[u32], days| free_places(&r, &taken.iter().copied().collect(), days, now);
        assert_eq!(free(&[], None), [4, 3, 2, 1]);
        assert_eq!(free(&[4, 2], None), [3, 1]);
        assert_eq!((free(&[], Some(14)), free(&[4], Some(14)), free(&[3, 4], Some(14))), (vec![4, 3], vec![3], vec![]));
    }

    /// A script on a real folder in place of /cache.
    #[cfg(target_os = "linux")]
    fn run_in(d: &std::path::Path, script: &str, arg: &str) -> String {
        let mut c = std::process::Command::new("sh");
        c.args(["-c", &script.replace("cd /cache ", &format!("cd {} ", d.display())).replace("/cache/", &format!("{}/", d.display())), "sh", arg]);
        let o = sys::run(c, None).unwrap();
        assert!(o.ok, "{}", o.text());
        o.stdout
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn every_place_has_its_own_cargo_home_and_shares_the_downloads() {
        let d = std::env::temp_dir().join(format!("rm-places-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let make = |slot: &str| run_in(&d, &format!("mkdir -p \"/cache/rust/$1\"\n{MAKE_DIRS}"), slot);
        make("1");
        make("2");
        let write = |f: &str| {
            std::fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            std::fs::write(d.join(f), vec![1u8; 100 * 1024]).unwrap();
        };
        let there = |f: &str| d.join(f).exists();
        for n in ["1", "2"] {
            write(&format!("rust/{n}/home/registry/src/i/a-1.0/lib.rs"));
            write(&format!("rust/{n}/home/bin/tool"));
            write(&format!("rust/{n}/target/debug/x"));
        }
        write("rust/1/home/registry/cache/i/a-1.0.crate");
        assert!(there("rust/2/home/registry/cache/i/a-1.0.crate") && there("cargo/registry/cache/i/a-1.0.crate"));
        for f in [".package-cache", ".package-cache-mutate"] {
            assert_eq!(std::fs::canonicalize(d.join("rust/1/home").join(f)).unwrap(), std::fs::canonicalize(d.join("rust/2/home").join(f)).unwrap());
        }
        // what rust-cache does after a job at place 2
        std::fs::remove_dir_all(d.join("rust/2/home/registry/src/i")).unwrap();
        std::fs::remove_file(d.join("rust/2/home/bin/tool")).unwrap();
        assert!(there("rust/1/home/registry/src/i/a-1.0/lib.rs") && there("rust/1/home/bin/tool"));

        // making room at place 2 while place 1 works
        write("nx/2/x");
        let out = run_in(&d, &format!("{}\n{MAKE_DIRS}", trim_script(&folders_of(&[2, 7]))), "0");
        assert_eq!(out.lines().collect::<Vec<_>>(), ["gone rust/2", "gone nx/2", "gone pnpm/2", "gone tools/2"]);
        assert!(there("rust/1/target/debug/x") && there("cargo/registry/cache/i/a-1.0.crate") && !there("rust/2"));
        // enough is left: nothing goes
        assert_eq!(run_in(&d, &trim_script(&folders_of(&[1])), "999999"), "");

        // the downloads went with a big clean: the links that are left lead somewhere again
        std::fs::remove_dir_all(d.join("cargo")).unwrap();
        run_in(&d, MAKE_DIRS, "");
        write("rust/1/home/registry/cache/i/b.crate");
        assert!(there("cargo/registry/cache/i/b.crate"));

        // what earlier versions shared
        write("target/debug/y");
        write("pnpm-store/v10/files/z");
        write("toolcache/node/z");
        write("cargo/registry/src/i/z");
        run_in(&d, &format!("{DROP_OLD}\n{MAKE_DIRS}"), "");
        assert!(!there("pnpm-store") && !there("toolcache") && there("pnpm/1") && there("tools/1"));
        assert!(!there("target/debug") && !there("cargo/registry/src") && there("target") && there("cargo/registry/cache/i/b.crate"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn trims_the_oldest_folders_first() {
        let d = std::env::temp_dir().join(format!("rm-trim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for (n, age) in [("npm", 300), ("rust/2", 250), ("cargo", 200), ("my dir", 100), ("rust/1", 50)] {
            let p = d.join(n);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("f"), vec![1u8; 400 * 1024]).unwrap();
            let t = std::time::SystemTime::now() - Duration::from_secs(age);
            std::fs::File::open(&p).unwrap().set_modified(t).unwrap();
        }
        let sh = |limit: &str| {
            let o = run_in(&d, &format!("{}\n{MAKE_DIRS}\ndu -sk . | cut -f1", trim_script(ALL_FOLDERS)), limit);
            o.lines().last().unwrap().trim().parse::<u64>().unwrap()
        };
        let left = |n: &str| d.join(n).join("f").exists();
        // one place goes, the other one stays
        assert!(sh("1400") < 1400);
        assert_eq!((left("npm"), left("rust/2"), left("cargo"), left("my dir"), left("rust/1")), (false, false, true, true, true));
        assert!(d.join("npm").is_dir());
        assert!(sh("-1") < 200);
        assert!(!left("cargo") && !d.join("rust/1").exists() && !d.join("my dir").exists() && d.join("cargo").is_dir());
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
