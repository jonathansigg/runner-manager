//! Server mode: runner profiles, i.e. what is installed in the runner containers before a job starts.
//!
//! A profile is a preset ("node", "rust", ...) or an entry of the settings. It becomes a Dockerfile in
//! memory and a local image `rm-profile-<id>:<hash of the recipe>`, so an unchanged recipe is never
//! built twice. Builds run one at a time in the background; the last lines stay here for the web UI.
//! The Dockerfile uses nothing that needs BuildKit: our own container has only the plain docker CLI.

use crate::autoscale::{check_image, docker, docker_time, event, kick, now, Config};
use crate::{redact, sys};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// The plain base image; nothing is built for it.
pub const BASE: &str = "base";
const REPO_PREFIX: &str = "rm-profile-";
const MAX_PROFILES: usize = 30;
const MAX_SETUP: usize = 8 * 1024;
const LOG_LINES: usize = 200;
const MAX_LINE: usize = 1000;
/// After a failed build the loop waits this long before it tries the same recipe again.
const RETRY: Duration = Duration::from_secs(600);
/// A build that takes longer hangs.
const BUILD_LIMIT: Duration = Duration::from_secs(3600);

/// A profile from the settings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub label: String,
    /// The image it builds on; `None` = the global runner image.
    pub base: Option<String>,
    /// Debian/Ubuntu packages.
    pub apt: Vec<String>,
    /// Shell commands, run as root while the image is built.
    pub setup: String,
    pub env: BTreeMap<String, String>,
}

pub struct Preset {
    pub id: &'static str,
    label: &'static str,
    description: &'static str,
    apt: &'static [&'static str],
    setup: &'static [&'static str],
    env: &'static [(&'static str, &'static str)],
    /// Run last: a broken image must fail the build, not the job.
    verify: &'static [&'static str],
    /// Whether the jobs share a cargo target folder in the cache.
    pub cargo_target: bool,
}

/// NodeSource's repository (its `setup_lts.x` picks the current LTS and the right source for the distro).
/// Newer Node versions come without corepack. pnpm is installed for real, not as a corepack shim: it needs
/// no download in the job and still switches to the version of the project's `packageManager` field.
const NODE_SETUP: &str = "\
curl -fsSL https://deb.nodesource.com/setup_lts.x | bash -
DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends nodejs
command -v corepack || npm install -g corepack
rm -f /usr/bin/pnpm /usr/bin/pnpx /usr/local/bin/pnpm /usr/local/bin/pnpx
corepack enable yarn || true
npm install -g --force pnpm
rm -rf /var/lib/apt/lists/* /root/.npm";
const NODE_VERIFY: &str = "node -v && npm -v && pnpm -v";

/// Writable for everyone: a job may add targets and toolchains, whatever user it runs as.
const RUST_SETUP: &str = "\
export RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo
curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs | sh -s -- -y --no-modify-path --profile minimal --default-toolchain stable --component clippy --component rustfmt
chmod -R a+rwX /opt/rustup /opt/cargo";
const RUST_VERIFY: &str = "cargo --version && rustc --version && cargo clippy --version && cargo fmt --version";
/// `cargo install` in a job puts programs into the cached CARGO_HOME.
const RUST_ENV: &[(&str, &str)] =
    &[("RUSTUP_HOME", "/opt/rustup"), ("CARGO_HOME", "/opt/cargo"), ("PATH", "/opt/cargo/bin:$PATH:/cache/cargo/bin")];

pub const PRESETS: &[Preset] = &[
    Preset {
        id: BASE,
        label: "Standard / Base",
        description: "Nur das Runner-Image, nichts zusätzlich / the plain runner image, nothing added",
        apt: &[],
        setup: &[],
        env: &[],
        verify: &[],
        cargo_target: false,
    },
    Preset {
        id: "node",
        label: "Node.js",
        description: "Node.js LTS, npm, pnpm, corepack (yarn), git, build-essential",
        apt: &["ca-certificates", "curl", "gnupg", "git", "build-essential"],
        setup: &[NODE_SETUP],
        env: &[],
        verify: &[NODE_VERIFY],
        cargo_target: false,
    },
    Preset {
        id: "rust",
        label: "Rust",
        description: "Rust stable (rustup, cargo, clippy, rustfmt), pkg-config, libssl-dev, build-essential",
        apt: &["ca-certificates", "curl", "git", "build-essential", "pkg-config", "libssl-dev"],
        setup: &[RUST_SETUP],
        env: RUST_ENV,
        verify: &[RUST_VERIFY],
        cargo_target: true,
    },
    Preset {
        id: "python",
        label: "Python",
        description: "Python 3, pip, venv, build-essential",
        apt: &["ca-certificates", "curl", "git", "build-essential", "python3", "python3-dev", "python3-pip", "python3-venv"],
        setup: &[],
        // the container lives for one job: pip may write into the system
        env: &[("PIP_BREAK_SYSTEM_PACKAGES", "1")],
        verify: &["python3 --version && python3 -m pip --version && python3 -m venv --help > /dev/null"],
        cargo_target: false,
    },
    Preset {
        id: "node-rust",
        label: "Node.js + Rust",
        description: "Node.js LTS, npm, pnpm und / and Rust stable (z. B. / e.g. Tauri, napi, wasm)",
        apt: &["ca-certificates", "curl", "gnupg", "git", "build-essential", "pkg-config", "libssl-dev"],
        setup: &[NODE_SETUP, RUST_SETUP],
        env: RUST_ENV,
        verify: &[NODE_VERIFY, RUST_VERIFY],
        cargo_target: true,
    },
];

pub fn preset(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id == id)
}

// ---- validation --------------------------------------------------------------------------

/// Part of an image name, so lower case and no dash at the ends.
fn valid_id(id: &str) -> bool {
    (1..=40).contains(&id.len())
        && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !id.starts_with('-')
        && !id.ends_with('-')
}

/// No option ("-o...") and no removal ("name-").
fn valid_package(p: &str) -> bool {
    (1..=100).contains(&p.len())
        && p.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && !p.ends_with('-')
        && p.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || ".+-:".contains(c))
}

fn valid_env_name(n: &str) -> bool {
    n.len() <= 100
        && n.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl Profile {
    fn validate(&self) -> Result<(), String> {
        if self.label.chars().count() > 80 || self.label.contains(char::is_control) {
            return Err("Ungültiger Name / invalid label".into());
        }
        self.base.as_deref().map_or(Ok(()), check_image)?;
        if self.apt.len() > 200 {
            return Err("apt: max. 200".into());
        }
        if let Some(p) = self.apt.iter().find(|p| !valid_package(p)) {
            return Err(format!("Ungültiges Paket / invalid package: {p:?}"));
        }
        if self.setup.len() > MAX_SETUP || self.setup.contains('\0') {
            return Err("setup: max. 8 KB".into());
        }
        if self.env.len() > 100 {
            return Err("env: max. 100".into());
        }
        for (k, v) in &self.env {
            if !valid_env_name(k) {
                return Err(format!("Ungültiger Variablenname / invalid variable name: {k:?}"));
            }
            if v.len() > 4096 || v.contains(char::is_control) {
                return Err(format!("Ungültiger Wert / invalid value: {k}"));
            }
            if k == "PATH" && !v.contains("$PATH") && !v.contains("${PATH}") {
                return Err("PATH: muss $PATH enthalten / must contain $PATH".into());
            }
        }
        Ok(())
    }
}

pub fn validate(profiles: &BTreeMap<String, Profile>) -> Result<(), String> {
    if profiles.len() > MAX_PROFILES {
        return Err(format!("profiles: max. {MAX_PROFILES}"));
    }
    for (id, p) in profiles {
        if !valid_id(id) || preset(id).is_some() {
            return Err(format!("Ungültige oder vergebene Profil-ID / invalid or taken profile id: {id:?}"));
        }
        p.validate().map_err(|e| format!("{id}: {e}"))?;
    }
    Ok(())
}

// ---- the Dockerfile ----------------------------------------------------------------------

/// Everything that decides what an image contains.
#[derive(Debug, Clone, PartialEq)]
pub struct Recipe {
    pub id: String,
    base: String,
    apt: Vec<String>,
    setup: Vec<String>,
    env: Vec<(String, String)>,
    verify: Vec<String>,
}

/// One RUN step. The JSON form keeps a script of several lines on one line, and nothing in it can end
/// the step or start another one.
fn run_step(script: &str) -> String {
    format!("RUN {}\n", json!(["/bin/bash", "-exo", "pipefail", "-c", script]))
}

/// One ENV line; `$` is a plain character, except for `$PATH` in PATH.
fn env_line(name: &str, value: &str) -> String {
    let mut v = value.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$");
    if name == "PATH" {
        v = v.replace("\\${PATH}", "\\$PATH").replace("\\$PATH", "${PATH}");
    }
    format!("ENV {name}=\"{v}\"\n")
}

impl Recipe {
    /// The recipe of a profile; `None` for "base" and unknown ids. `image` is a target's own image and
    /// wins over the profile's base, `global` is the default.
    pub fn new(profiles: &BTreeMap<String, Profile>, id: &str, image: Option<&str>, global: &str) -> Option<Recipe> {
        let owned = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        if let Some(p) = preset(id) {
            return (id != BASE).then(|| Recipe {
                id: id.into(),
                base: image.unwrap_or(global).into(),
                apt: owned(p.apt),
                setup: owned(p.setup),
                env: p.env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
                verify: owned(p.verify),
            });
        }
        let p = profiles.get(id)?;
        let setup = p.setup.replace("\r\n", "\n");
        Some(Recipe {
            id: id.into(),
            base: image.or(p.base.as_deref()).unwrap_or(global).into(),
            apt: p.apt.clone(),
            setup: if setup.trim().is_empty() { Vec::new() } else { vec![setup] },
            env: p.env.clone().into_iter().collect(),
            verify: Vec::new(),
        })
    }

    /// `user` is the one the base image runs as; the build itself needs root.
    fn dockerfile(&self, user: &str) -> String {
        let mut d = format!("FROM {}\nUSER root\n", self.base);
        if !self.apt.is_empty() {
            d += &run_step(&format!(
                "export DEBIAN_FRONTEND=noninteractive\napt-get update\napt-get install -y --no-install-recommends {}\nrm -rf /var/lib/apt/lists/*",
                self.apt.join(" ")
            ));
        }
        self.setup.iter().for_each(|s| d += &run_step(s));
        self.env.iter().for_each(|(k, v)| d += &env_line(k, v));
        self.verify.iter().for_each(|s| d += &run_step(s));
        if !user.is_empty() {
            d += &format!("USER {user}\n");
        }
        d
    }

    /// The local image; its tag changes with the recipe.
    pub fn image(&self) -> String {
        let hash = Sha256::digest(self.dockerfile("?"));
        let hex: String = hash.iter().take(6).map(|b| format!("{b:02x}")).collect();
        format!("{REPO_PREFIX}{}:{hex}", self.id)
    }
}

// ---- builds ------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum BuildState {
    Done,
    Failed,
    /// Running or in the queue.
    Building,
}

struct Build {
    state: BuildState,
    log: VecDeque<String>,
    error: String,
    ended: Instant,
}

#[derive(Default)]
struct Builds {
    /// The images docker has, and when they were created. `None` = not read yet, or docker failed.
    local: Option<BTreeMap<String, Option<u64>>>,
    /// By image.
    builds: BTreeMap<String, Build>,
    queue: VecDeque<(Recipe, bool)>,
    working: bool,
}

impl Builds {
    fn usable(&self, image: &str) -> bool {
        self.local.as_ref().is_some_and(|l| l.contains_key(image))
    }

    /// Whether to put this image into the queue now.
    fn wanted(&self, image: &str, force: bool, now: Instant) -> bool {
        match self.builds.get(image) {
            Some(b) if b.state == BuildState::Building => false,
            _ if force => true,
            Some(b) if b.state == BuildState::Failed && now.duration_since(b.ended) < RETRY => false,
            // without a list from docker nobody knows whether it is needed
            _ => self.local.is_some() && !self.usable(image),
        }
    }
}

fn state() -> MutexGuard<'static, Builds> {
    static S: OnceLock<Mutex<Builds>> = OnceLock::new();
    S.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Our images as docker lists them: `repository:tag|created`.
fn parse_images(out: &str) -> BTreeMap<String, Option<u64>> {
    out.lines()
        .filter_map(|l| l.split_once('|'))
        .filter(|(n, _)| n.starts_with(REPO_PREFIX) && !n.ends_with(":<none>"))
        .map(|(n, t)| (n.to_string(), docker_time(t)))
        .collect()
}

fn list_images() -> Result<BTreeMap<String, Option<u64>>, String> {
    let mut c = docker();
    c.args(["image", "ls", "--filter", &format!("reference={REPO_PREFIX}*"), "--format", "{{.Repository}}:{{.Tag}}|{{.CreatedAt}}"]);
    let o = sys::run(c, None)?;
    if o.ok {
        Ok(parse_images(&o.stdout))
    } else {
        Err(o.text())
    }
}

/// Reads which images are there; once per look of the loop.
pub fn refresh() -> Result<(), String> {
    let (local, r) = match list_images() {
        Ok(l) => (Some(l), Ok(())),
        Err(e) => (None, Err(e)),
    };
    state().local = local;
    r
}

/// Whether runners can start with this image.
pub fn usable(image: &str) -> bool {
    state().usable(image)
}

/// Why this image cannot be used: its last build failed.
pub fn failure(image: &str) -> Option<String> {
    let s = state();
    let failed = s.builds.get(image).filter(|b| b.state == BuildState::Failed && !s.usable(image));
    failed.map(|b| b.error.clone())
}

/// Starts a build in the background unless the image is there, on its way, or failed a moment ago.
/// `force` builds in any case, from the newest base image.
pub fn request(r: &Recipe, force: bool) {
    let image = r.image();
    let mut s = state();
    if !s.wanted(&image, force, Instant::now()) {
        return;
    }
    s.builds.insert(image, Build { state: BuildState::Building, log: VecDeque::new(), error: String::new(), ended: Instant::now() });
    s.queue.push_back((r.clone(), force));
    if !std::mem::replace(&mut s.working, true) {
        std::thread::spawn(work);
    }
}

/// The web UI's button. Err = there is nothing to build.
pub fn rebuild(cfg: &Config, id: &str) -> Result<(), String> {
    if id == BASE {
        return Err("Das Profil base wird nicht gebaut / the profile base needs no build".into());
    }
    let recipes = cfg.recipes_of(id);
    if recipes.is_empty() {
        return Err(format!("Unbekanntes Profil / unknown profile: {id}"));
    }
    recipes.iter().for_each(|r| request(r, true));
    Ok(())
}

/// Builds one after the other until the queue is empty.
fn work() {
    loop {
        let (r, force) = {
            let mut s = state();
            match s.queue.pop_front() {
                Some(j) => j,
                None => {
                    s.working = false;
                    return;
                }
            }
        };
        let (id, image, t) = (&r.id, r.image(), Instant::now());
        event("info", format!("Profil {id} wird gebaut / building profile {id}"));
        let result = build(&r, &image, force);
        {
            let mut s = state();
            if result.is_ok() {
                s.local.get_or_insert_default().insert(image.clone(), Some(now()));
            }
            if let Some(b) = s.builds.get_mut(&image) {
                b.state = if result.is_ok() { BuildState::Done } else { BuildState::Failed };
                b.error = result.clone().err().unwrap_or_default();
                b.ended = Instant::now();
            }
        }
        match result {
            Ok(()) => {
                event("info", format!("Profil {id} ist fertig ({} s) / profile {id} is ready", t.elapsed().as_secs()));
                remove_old(id);
            }
            Err(e) => event("error", format!("Profil {id}: Build fehlgeschlagen / build failed: {e}")),
        }
        kick();
    }
}

/// The user the base image runs as, "" = not set (root).
fn image_user(image: &str) -> Result<String, String> {
    let mut c = docker();
    c.args(["image", "inspect", "--format", "{{.Config.User}}", image]);
    let o = sys::run(c, None)?;
    if !o.ok {
        return Err(o.text());
    }
    let user = o.stdout.trim().replace("<no value>", "");
    if !user.chars().all(|c| c.is_ascii_alphanumeric() || "_.:-".contains(c)) {
        return Err(format!("{image}: user {user:?}"));
    }
    Ok(user)
}

fn image_id(image: &str) -> Option<String> {
    let mut c = docker();
    c.args(["image", "inspect", "--format", "{{.Id}}", image]);
    sys::run(c, None).ok().filter(|o| o.ok).map(|o| o.stdout.trim().to_string()).filter(|i| !i.is_empty())
}

fn build(r: &Recipe, image: &str, force: bool) -> Result<(), String> {
    let pull = || {
        let mut c = docker();
        c.args(["pull", &r.base]);
        run_logged(c, "", image)
    };
    // a base image that exists only here cannot be pulled, that is fine
    let pulled = if force { pull() } else { Ok(()) };
    let user = image_user(&r.base).or_else(|_| {
        pulled.and_then(|_| if force { Ok(()) } else { pull() })?;
        image_user(&r.base)
    })?;
    let old = if force { image_id(image) } else { None };
    let mut c = docker();
    c.args(["build", "-t", image]);
    if force {
        c.arg("--no-cache");
    }
    c.arg("-");
    run_logged(c, &r.dockerfile(&user), image)?;
    if let Some(old) = old.filter(|o| image_id(image).as_ref() != Some(o)) {
        remove_image(&old);
    }
    Ok(())
}

/// Without force: an image a container still uses stays.
fn remove_image(image: &str) {
    let mut c = docker();
    c.args(["image", "rm", image]);
    let _ = sys::run(c, None);
}

/// Removes the images of a profile's earlier recipes. Targets with their own base image have their own
/// variant of the profile: those stay.
fn remove_old(id: &str) {
    let keep: Vec<String> = crate::autoscale::config().recipes_of(id).iter().map(Recipe::image).collect();
    let prefix = format!("{REPO_PREFIX}{id}:");
    // the profile was deleted or changed while it was built: nothing is certain
    if let (false, Ok(all)) = (keep.is_empty(), list_images()) {
        all.keys().filter(|i| i.starts_with(&prefix) && !keep.contains(i)).for_each(|i| remove_image(i));
    }
}

fn log_line(image: &str, line: &str) {
    let clean = redact::clean(line, &[]);
    let mut s = state();
    let Some(b) = s.builds.get_mut(image) else { return };
    for l in clean.lines() {
        b.log.push_back(l.chars().take(MAX_LINE).collect());
        if b.log.len() > LOG_LINES {
            b.log.pop_front();
        }
    }
}

/// Copies output lines into the build log; `last` keeps the last non-empty line of this stream.
fn copy_lines(from: impl Read, image: &str, last: Option<std::sync::Arc<Mutex<String>>>) {
    let mut r = BufReader::new(from);
    let mut line = Vec::new();
    while r.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
        let text = sys::decode(&line);
        if let (Some(l), false) = (&last, text.trim().is_empty()) {
            *l.lock().unwrap_or_else(|e| e.into_inner()) = text.trim().to_string();
        }
        log_line(image, &text);
        line.clear();
    }
}

/// Runs a docker command and keeps its output in the build's log. Err = the last line of it.
fn run_logged(mut c: Command, stdin: &str, image: &str) -> Result<(), String> {
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().map_err(|e| format!("docker: {e}"))?;
    let (input, out, err) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    // the error is the last line of stderr: the two streams are read by separate threads, so the
    // last line of the merged log is not reliable
    let last_err = std::sync::Arc::new(Mutex::new(String::new()));
    let readers = [
        out.map(|o| (image.to_string(), Box::new(o) as Box<dyn Read + Send>, None)),
        err.map(|e| (image.to_string(), Box::new(e) as Box<dyn Read + Send>, Some(last_err.clone()))),
    ]
    .map(|r| r.map(|(i, r, l)| std::thread::spawn(move || copy_lines(r, &i, l))));
    if let Some(mut i) = input {
        let _ = i.write_all(stdin.as_bytes());
    }
    let start = Instant::now();
    let status = loop {
        match child.try_wait().map_err(|e| format!("docker: {e}"))? {
            Some(s) => break s,
            None if start.elapsed() > BUILD_LIMIT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("nach {} min abgebrochen / timed out", BUILD_LIMIT.as_secs() / 60));
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    readers.into_iter().flatten().for_each(|t| drop(t.join()));
    if status.success() {
        return Ok(());
    }
    let err_line = last_err.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let s = state();
    let last = if err_line.is_empty() { s.builds.get(image).and_then(|b| b.log.iter().rev().find(|l| !l.trim().is_empty()).cloned()) } else { Some(err_line) };
    Err(last.map_or_else(|| format!("docker: exit code {}", status.code().unwrap_or(-1)), |l| shorten(l.trim())))
}

/// The two ends of a long line: docker puts the exit code after the whole command.
fn shorten(l: &str) -> String {
    let c: Vec<char> = l.chars().collect();
    if c.len() <= 300 {
        return l.into();
    }
    format!("{} … {}", c[..140].iter().collect::<String>(), c[c.len() - 140..].iter().collect::<String>())
}

/// For the web UI: the presets, and the state of every profile.
pub fn snapshot(cfg: &Config) -> Value {
    let presets: Vec<Value> = PRESETS.iter().map(|p| json!({ "id": p.id, "label": p.label, "description": p.description })).collect();
    let mut status = serde_json::Map::new();
    status.insert(BASE.into(), json!({ "state": "ready", "image": cfg.image, "built_at": null, "log": "", "error": "" }));
    let s = state();
    for id in PRESETS.iter().map(|p| p.id).filter(|id| *id != BASE).chain(cfg.profiles.keys().map(String::as_str)) {
        // several images when targets have their own base: the one that needs attention counts
        let rank = |image: &String| match s.builds.get(image).map(|b| b.state) {
            Some(b) if b != BuildState::Done => (2, b),
            _ => (if s.usable(image) { 0 } else { 1 }, BuildState::Done),
        };
        let Some(image) = cfg.recipes_of(id).iter().map(Recipe::image).max_by_key(rank) else { continue };
        let b = s.builds.get(&image);
        let state = match rank(&image) {
            (_, BuildState::Building) => "building",
            (_, BuildState::Failed) => "error",
            (0, _) => "ready",
            _ => "none",
        };
        status.insert(
            id.into(),
            json!({
                "state": state,
                "image": image,
                "built_at": s.local.as_ref().and_then(|l| l.get(&image).copied().flatten()),
                "log": b.map(|b| b.log.iter().map(String::as_str).collect::<Vec<_>>().join("\n")).unwrap_or_default(),
                "error": b.map(|b| b.error.as_str()).unwrap_or(""),
            }),
        );
    }
    json!({ "presets": presets, "status": status })
}

#[cfg(test)]
mod tests {
    use super::*;

    const GLOBAL: &str = "me/runner:1";

    fn custom(p: Profile) -> Recipe {
        Recipe::new(&[("mine".to_string(), p)].into(), "mine", None, GLOBAL).unwrap()
    }

    fn of_preset(id: &str) -> Recipe {
        Recipe::new(&BTreeMap::new(), id, None, GLOBAL).unwrap()
    }

    #[test]
    fn a_custom_profile_becomes_a_dockerfile() {
        let p = Profile {
            apt: vec!["libfoo-dev".into(), "g++".into()],
            setup: "echo \"hi\"\r\nUSER nobody\nFROM x \\\n".into(),
            env: [("A".to_string(), "b c".to_string()), ("PATH".to_string(), "/opt/x:$PATH".to_string())].into(),
            ..Default::default()
        };
        assert_eq!(
            custom(p.clone()).dockerfile("runner:123"),
            "FROM me/runner:1\nUSER root\n\
             RUN [\"/bin/bash\",\"-exo\",\"pipefail\",\"-c\",\"export DEBIAN_FRONTEND=noninteractive\\napt-get update\\napt-get install -y --no-install-recommends libfoo-dev g++\\nrm -rf /var/lib/apt/lists/*\"]\n\
             RUN [\"/bin/bash\",\"-exo\",\"pipefail\",\"-c\",\"echo \\\"hi\\\"\\nUSER nobody\\nFROM x \\\\\\n\"]\n\
             ENV A=\"b c\"\nENV PATH=\"/opt/x:${PATH}\"\nUSER runner:123\n"
        );
        // no user in the base image: root stays; empty parts leave no step
        assert_eq!(custom(Profile { setup: " \n".into(), ..Default::default() }).dockerfile(""), "FROM me/runner:1\nUSER root\n");
        // whose image it builds on: the target's, the profile's, the global one
        let base = |own, image| {
            let p = Profile { base: own, ..p.clone() };
            Recipe::new(&[("mine".to_string(), p)].into(), "mine", image, GLOBAL).unwrap().base
        };
        assert_eq!((base(None, None), base(Some("p:1".into()), None), base(Some("p:1".into()), Some("t:1"))), (GLOBAL.into(), "p:1".into(), "t:1".into()));
        assert_eq!(Recipe::new(&BTreeMap::new(), "node", Some("t:1"), GLOBAL).unwrap().base, "t:1");
        assert_eq!(Recipe::new(&BTreeMap::new(), BASE, None, GLOBAL), None);
        assert_eq!(Recipe::new(&BTreeMap::new(), "gone", None, GLOBAL), None);
    }

    #[test]
    fn values_cannot_break_out_of_their_line() {
        assert_eq!(env_line("A", r#"x" B="$(id) ${HOME} \"#), "ENV A=\"x\\\" B=\\\"\\$(id) \\${HOME} \\\\\"\n");
        assert_eq!(env_line("PATH", "/a:${PATH}:$PATH:$HOME"), "ENV PATH=\"/a:${PATH}:${PATH}:\\$HOME\"\n");
        let evil = custom(Profile { setup: "\"]\nRUN evil\n\u{2028}ENV X=1".into(), ..Default::default() }).dockerfile("");
        assert_eq!(evil.lines().count(), 3);
        let args: Vec<String> = serde_json::from_str(evil.lines().last().unwrap().strip_prefix("RUN ").unwrap()).unwrap();
        assert_eq!(args[4], "\"]\nRUN evil\n\u{2028}ENV X=1");
    }

    #[test]
    fn presets_are_complete() {
        let d = of_preset("node").dockerfile("");
        for part in ["deb.nodesource.com", "corepack enable", "npm install -g --force pnpm", "node -v && npm -v && pnpm -v", "build-essential"] {
            assert!(d.contains(part), "{part}");
        }
        assert!(d.lines().last().unwrap().contains("pnpm -v"));
        let d = of_preset("rust").dockerfile("runner");
        assert!(d.contains("ENV RUSTUP_HOME=\"/opt/rustup\"\nENV CARGO_HOME=\"/opt/cargo\"\nENV PATH=\"/opt/cargo/bin:${PATH}:/cache/cargo/bin\"\n"));
        assert!(d.contains("clippy") && d.contains("rustfmt") && d.ends_with("USER runner\n"));
        assert!(of_preset("python").dockerfile("").contains("python3-venv"));
        let both = of_preset("node-rust").dockerfile("");
        assert!(both.contains("pnpm -v") && both.contains("cargo --version"));
        for p in PRESETS {
            assert!(valid_id(p.id) && p.apt.iter().all(|a| valid_package(a)) && p.env.iter().all(|(k, _)| valid_env_name(k)), "{}", p.id);
        }
    }

    /// Only the syntax: the sources cannot be reached from a test.
    #[cfg(unix)]
    #[test]
    fn preset_scripts_are_valid_bash() {
        for s in PRESETS.iter().flat_map(|p| p.setup.iter().chain(p.verify)) {
            let mut c = Command::new("bash");
            c.args(["-n", "-c", s]);
            let o = sys::run(c, None).unwrap();
            assert!(o.ok, "{s}: {}", o.text());
        }
    }

    #[test]
    fn the_tag_follows_the_recipe() {
        let p = Profile { apt: vec!["jq".into()], ..Default::default() };
        let tag = custom(p.clone()).image();
        assert_eq!(tag, custom(p.clone()).image());
        // a name for people changes nothing
        assert_eq!(tag, custom(Profile { label: "X".into(), ..p.clone() }).image());
        assert!(tag.starts_with("rm-profile-mine:") && tag.len() == "rm-profile-mine:".len() + 12, "{tag}");
        let others = [
            Profile { apt: vec!["curl".into()], ..p.clone() },
            Profile { setup: "true".into(), ..p.clone() },
            Profile { env: [("A".to_string(), "1".to_string())].into(), ..p.clone() },
            Profile { base: Some("x:1".into()), ..p.clone() },
        ];
        let mut all: Vec<String> = others.into_iter().map(|p| custom(p).image()).chain([tag]).collect();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 5);
        assert_ne!(of_preset("node").image(), of_preset("rust").image());
    }

    #[test]
    fn profiles_are_validated() {
        let check = |id: &str, p: Profile| validate(&[(id.to_string(), p)].into());
        for id in ["mine", "a", "node-20", "x1"] {
            assert_eq!(check(id, Profile::default()), Ok(()), "{id}");
        }
        for id in ["", "Mine", "a b", "-a", "a-", "a/b", "a:b", "ä", "node", "base", &"x".repeat(41)] {
            assert!(check(id, Profile::default()).is_err(), "{id}");
        }
        let apt = |a: &str| check("x", Profile { apt: vec![a.into()], ..Default::default() }).is_ok();
        for a in ["g++", "libssl-dev", "libc6:i386", "python3.12", "7zip"] {
            assert!(apt(a), "{a}");
        }
        for a in ["", "a b", "a;b", "$(id)", "a\nb", "-oX", "curl-", "A", "a=1", "a/b", "../x.deb"] {
            assert!(!apt(a), "{a}");
        }
        let env = |k: &str, v: &str| check("x", Profile { env: [(k.to_string(), v.to_string())].into(), ..Default::default() }).is_ok();
        assert!(env("A_1", "any \"thing\" $x \\") && env("_a", "") && env("PATH", "/x:$PATH"));
        assert!(!env("1A", "") && !env("", "") && !env("A-B", "") && !env("A B", "") && !env("A=B", ""));
        assert!(!env("A", "x\nRUN y") && !env("A", "\0") && !env("A", "x\ry") && !env("PATH", "/x"));
        let setup = |s: String| check("x", Profile { setup: s, ..Default::default() }).is_ok();
        assert!(setup("x".repeat(8192)) && !setup("x".repeat(8193)) && !setup("a\0b".into()) && setup("a\n\tb".into()));
        assert!(check("x", Profile { base: Some("a b".into()), ..Default::default() }).is_err());
        assert!(check("x", Profile { base: Some("--x".into()), ..Default::default() }).is_err());
        assert!(check("x", Profile { label: "a\nb".into(), ..Default::default() }).is_err());
        assert!(validate(&(0..=MAX_PROFILES).map(|n| (format!("p{n}"), Profile::default())).collect()).is_err());
    }

    #[test]
    fn builds_once_and_waits_after_a_failure() {
        let t = Instant::now();
        let b = |state, ended| Build { state, log: VecDeque::new(), error: String::new(), ended };
        let mut s = Builds::default();
        // docker has not answered yet
        assert!(!s.wanted("i", false, t));
        s.local = Some(parse_images("rm-profile-a:1|2026-12-29 10:00:00 +0000 UTC\nrm-profile-a:<none>|x\nother:1|x\nrm-profile-b:2|\n"));
        assert_eq!(s.local, Some([("rm-profile-a:1".to_string(), Some(1798538400)), ("rm-profile-b:2".to_string(), None)].into()));
        assert!(s.wanted("i", false, t));
        assert!(!s.wanted("rm-profile-a:1", false, t));
        assert!(s.wanted("rm-profile-a:1", true, t));
        s.builds.insert("i".into(), b(BuildState::Building, t));
        assert!(!s.wanted("i", false, t) && !s.wanted("i", true, t));
        s.builds.insert("i".into(), b(BuildState::Failed, t));
        assert!(!s.wanted("i", false, t + RETRY - Duration::from_secs(1)));
        assert!(s.wanted("i", false, t + RETRY));
        assert!(s.wanted("i", true, t));
        // built, then removed by someone else
        s.builds.insert("i".into(), b(BuildState::Done, t));
        assert!(s.wanted("i", false, t));
    }

    #[test]
    fn long_errors_keep_both_ends() {
        assert_eq!(shorten("abc"), "abc");
        let s = shorten(&format!("The command {} returned a non-zero code: 100", "ä".repeat(900)));
        assert!(s.starts_with("The command ä") && s.ends_with("non-zero code: 100") && s.chars().count() < 300);
    }
}
