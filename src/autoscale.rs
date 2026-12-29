//! Server mode: runners as Docker containers, started when jobs wait and removed when idle.
//!
//! Every poll the loop reads the queued jobs of the watched repositories/organizations (through
//! `gh`), the managed containers (`docker`, found by their label) and the runners GitHub knows,
//! and `plan` turns that into "start N runners" / "remove this one". Runners are ephemeral: a
//! container takes one job and exits; it stays visible for a moment, then it is removed and goes
//! into the history (history.rs). The registration token reaches the container through its
//! environment, never through a command line, a log or this module's state.

use crate::gh::{self, Scope};
use crate::gh_login;
use crate::history::{self, store, Entry, Job, Outcome};
use crate::profiles::{self, Profile, Recipe};
use crate::caches::{self, CacheConfig};
use crate::{redact, sys};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Label on every container this module starts; the loop touches nothing else.
const LABEL: &str = "runner-manager=1";
const LABEL_SCOPE: &str = "runner-manager.scope";
const LABEL_PROFILE: &str = "runner-manager.profile";
/// A container that has not registered with GitHub after this long is broken.
const REGISTER_GRACE: Duration = Duration::from_secs(180);
const MAX_RUNNERS_CEILING: u32 = 64;
/// How long an ended container stays visible: without an error, and with one.
const DONE_LINGER: Duration = Duration::from_secs(20);
const ERROR_LINGER: Duration = Duration::from_secs(180);
/// The most GitHub calls per look for runs in progress (open jobs there, and who runs what).
const PROGRESS_CALLS: u32 = 20;
/// A repository without a sign of work is looked at this often for runs in progress.
const PROGRESS_REST: Duration = Duration::from_secs(300);
/// Finding a busy runner's job in an organization: tries per runner and the time between them.
const JOB_TRIES: u32 = 5;
const JOB_RETRY: Duration = Duration::from_secs(60);
/// Log lines kept of a removed container, and the most text one log answer holds.
const SAVED_LINES: usize = 400;
const MAX_LOG_BYTES: usize = 1_000_000;

/// What one scope does differently; `None` = the global value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScopeSettings {
    /// Off = no new runners here, the queue is not read; idle runners still go after the timeout.
    pub enabled: bool,
    /// The most runners for this scope; the global maximum still counts over all scopes.
    pub max_runners: Option<u32>,
    pub idle_timeout_secs: Option<u64>,
    pub labels: Option<String>,
    /// The image its runners are made from; wins over the one of the profile.
    pub image: Option<String>,
    /// What is installed in its runners: a preset or an entry of `Config::profiles`. `None` = "base".
    pub profile: Option<String>,
    pub cache_max_gb: Option<u64>,
    pub cache_enabled: Option<bool>,
}

impl Default for ScopeSettings {
    fn default() -> Self {
        ScopeSettings {
            enabled: true,
            max_runners: None,
            idle_timeout_secs: None,
            labels: None,
            image: None,
            profile: None,
            cache_max_gb: None,
            cache_enabled: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Repositories (owner/repo) and organizations that get runners.
    pub scopes: Vec<Scope>,
    /// For organizations: the repositories whose queue is watched (owner/repo). Empty = the
    /// ten most recently pushed ones.
    pub watch_repos: Vec<String>,
    /// The runner image: `myoung34/github-runner` and compatible ones (RUNNER_TOKEN, REPO_URL,
    /// ORG_NAME, RUNNER_SCOPE, LABELS, EPHEMERAL).
    pub image: String,
    /// Extra runner labels, comma separated. A job is served when its labels are all ours.
    pub labels: String,
    /// The most runner containers at the same time, over all scopes.
    pub max_runners: u32,
    /// An idle runner is removed after this many seconds without a job.
    pub idle_timeout_secs: u64,
    /// Seconds between two looks at GitHub and Docker.
    pub poll_secs: u64,
    /// No new runners while paused (idle ones are still removed).
    pub paused: bool,
    /// Gives the runners the host's Docker socket so jobs can build images. That is root on the
    /// host for everyone who can push a workflow: only for repositories you trust.
    pub mount_docker_sock: bool,
    /// Differences per scope, by scope path. The fields above are the defaults.
    pub scope_settings: BTreeMap<String, ScopeSettings>,
    /// Own runner profiles by id, next to the built-in ones (profiles.rs).
    pub profiles: BTreeMap<String, Profile>,
    /// The cache volumes of the targets (caches.rs).
    pub cache: CacheConfig,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            scopes: Vec::new(),
            watch_repos: Vec::new(),
            image: "myoung34/github-runner:latest".into(),
            labels: "docker".into(),
            max_runners: 3,
            idle_timeout_secs: 300,
            poll_secs: 30,
            paused: false,
            mount_docker_sock: false,
            scope_settings: BTreeMap::new(),
            profiles: BTreeMap::new(),
            cache: CacheConfig::default(),
        }
    }
}

fn safe_chars(s: &str, extra: &str) -> bool {
    s.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
}

pub(crate) fn check_image(v: &str) -> Result<(), String> {
    // no dash in front: docker would take it for an option
    if !v.starts_with(|c: char| c.is_ascii_alphanumeric()) || !safe_chars(v, "._:/@-") {
        return Err("Ungültiges Image / invalid image".into());
    }
    Ok(())
}

fn check_labels(v: &str) -> Result<(), String> {
    if !safe_chars(v, "._,- ") {
        return Err("Ungültige Labels / invalid labels".into());
    }
    Ok(())
}

fn check_max_runners(v: u32) -> Result<(), String> {
    if !(1..=MAX_RUNNERS_CEILING).contains(&v) {
        return Err(format!("max_runners: 1-{MAX_RUNNERS_CEILING}"));
    }
    Ok(())
}

fn check_idle_timeout(v: u64) -> Result<(), String> {
    if !(30..=86_400).contains(&v) {
        return Err("idle_timeout_secs: 30-86400".into());
    }
    Ok(())
}

impl ScopeSettings {
    /// The same rules as for the global values.
    fn validate(&self) -> Result<(), String> {
        self.max_runners.map_or(Ok(()), check_max_runners)?;
        self.idle_timeout_secs.map_or(Ok(()), check_idle_timeout)?;
        self.labels.as_deref().map_or(Ok(()), check_labels)?;
        self.image.as_deref().map_or(Ok(()), check_image)?;
        self.cache_max_gb.map_or(Ok(()), caches::check_max_gb)
    }
}

impl Config {
    /// Clamps nothing silently: a value outside its range is an error the UI shows.
    pub fn validate(&self) -> Result<(), String> {
        for s in &self.scopes {
            if !s.valid() {
                return Err(format!("Ungültiges Ziel / invalid target: {}", s.path));
            }
        }
        for r in &self.watch_repos {
            if !Scope::repo(r).valid() {
                return Err(format!("Ungültiges Repository / invalid repository: {r}"));
            }
        }
        check_image(&self.image)?;
        check_labels(&self.labels)?;
        check_max_runners(self.max_runners)?;
        check_idle_timeout(self.idle_timeout_secs)?;
        for (path, s) in &self.scope_settings {
            s.validate().map_err(|e| format!("{path}: {e}"))?;
            if let Some(p) = s.profile.as_ref().filter(|p| profiles::preset(p).is_none() && !self.profiles.contains_key(*p)) {
                return Err(format!("{path}: unbekanntes Profil / unknown profile: {p:?}"));
            }
        }
        profiles::validate(&self.profiles)?;
        self.cache.validate()?;
        if !(15..=600).contains(&self.poll_secs) {
            return Err("poll_secs: 15-600".into());
        }
        Ok(())
    }

    /// Settings of scopes that are not (or no longer) chosen go away.
    fn drop_unknown_scopes(&mut self) {
        let Config { scopes, scope_settings, .. } = self;
        scope_settings.retain(|k, _| scopes.iter().any(|s| &s.path == k));
    }

    fn enabled_for(&self, scope: &str) -> bool {
        self.scope_settings.get(scope).is_none_or(|s| s.enabled)
    }

    fn max_runners_for(&self, scope: &str) -> u32 {
        self.scope_settings.get(scope).and_then(|s| s.max_runners).unwrap_or(self.max_runners)
    }

    fn idle_timeout_for(&self, scope: &str) -> Duration {
        Duration::from_secs(self.scope_settings.get(scope).and_then(|s| s.idle_timeout_secs).unwrap_or(self.idle_timeout_secs))
    }

    fn image_for(&self, scope: &str) -> &str {
        self.scope_settings.get(scope).and_then(|s| s.image.as_deref()).unwrap_or(&self.image)
    }

    fn profile_for(&self, scope: &str) -> &str {
        self.scope_settings.get(scope).and_then(|s| s.profile.as_deref()).unwrap_or(profiles::BASE)
    }

    /// How the image of this scope's runners is built; `None` = `image_for` as it is.
    fn recipe_for(&self, scope: &str) -> Option<Recipe> {
        let own = self.scope_settings.get(scope).and_then(|s| s.image.as_deref());
        Recipe::new(&self.profiles, self.profile_for(scope), own, &self.image)
    }

    /// The images a profile needs: one per base image of the scopes that use it, or the usual one.
    pub fn recipes_of(&self, id: &str) -> Vec<Recipe> {
        let mut v: Vec<Recipe> = Vec::new();
        for r in self.scopes.iter().filter(|s| self.profile_for(&s.path) == id).filter_map(|s| self.recipe_for(&s.path)) {
            if !v.contains(&r) {
                v.push(r);
            }
        }
        if v.is_empty() {
            v.extend(Recipe::new(&self.profiles, id, None, &self.image));
        }
        v
    }

    fn cache_enabled_for(&self, scope: &str) -> bool {
        self.scope_settings.get(scope).and_then(|s| s.cache_enabled).unwrap_or(self.cache.enabled)
    }

    pub fn cache_limit_mb(&self, scope: &str) -> u64 {
        self.scope_settings.get(scope).and_then(|s| s.cache_max_gb).unwrap_or(self.cache.max_gb) * 1024
    }

    /// The variables that lead the tools of this scope's jobs to the cache; a variable set by the profile wins.
    fn cache_env(&self, scope: &str) -> Vec<(&'static str, &'static str)> {
        let id = self.profile_for(scope);
        let own = self.profiles.get(id);
        let env = caches::env(profiles::preset(id).map_or(own.is_some_and(|p| p.cargo_target), |p| p.cargo_target));
        env.into_iter().filter(|(k, _)| own.is_none_or(|p| !p.env.contains_key(*k))).collect()
    }

    /// An update can bring a preset with the id of somebody's own profile: that one gets a new id, with
    /// its targets. Otherwise the settings would be invalid and lost.
    fn rename_taken_profiles(&mut self) {
        let taken: Vec<String> = self.profiles.keys().filter(|id| profiles::preset(id).is_some()).cloned().collect();
        for id in taken {
            let Some(mut p) = self.profiles.remove(&id) else { continue };
            if p.label.is_empty() {
                p.label = id.clone();
            }
            let new = profiles::free_id(&self.profiles, &format!("{id}-custom"));
            self.scope_settings.values_mut().filter(|s| s.profile.as_deref() == Some(&id)).for_each(|s| s.profile = Some(new.clone()));
            self.profiles.insert(new, p);
        }
    }

    /// Whether the profile of this scope was imported and nobody pressed "Build" yet.
    fn awaits_approval(&self, scope: &str) -> bool {
        self.profiles.get(self.profile_for(scope)).is_some_and(Profile::awaits_approval)
    }

    /// The runner labels as the runner is configured (without the ones it always has).
    fn label_list(&self, scope: &str) -> Vec<String> {
        let labels = self.scope_settings.get(scope).and_then(|s| s.labels.as_deref()).unwrap_or(&self.labels);
        labels.split(',').map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
    }

    /// The labels a job may ask for to be served by our runners of this scope.
    fn served_labels(&self, scope: &str) -> HashSet<String> {
        let arch = if std::env::consts::ARCH == "aarch64" { "arm64" } else { "x64" };
        let mut set: HashSet<String> = ["self-hosted", "linux", arch].iter().map(|s| s.to_string()).collect();
        set.extend(self.label_list(scope).into_iter().map(|l| l.to_lowercase()));
        set
    }

    /// First start without a config file: values from the environment (docker-compose).
    /// RM_SCOPES is a comma list; `owner/repo` is a repository, a name without `/` an organization.
    pub fn from_env() -> Config {
        let mut c = Config::default();
        let env = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        if let Some(v) = env("RM_SCOPES") {
            c.scopes = v.split(',').map(parse_scope).filter(|s| s.valid()).collect();
        }
        if let Some(v) = env("RM_WATCH_REPOS") {
            c.watch_repos = v.split(',').map(|r| r.trim().to_string()).filter(|r| !r.is_empty()).collect();
        }
        if let Some(v) = env("RM_IMAGE") {
            c.image = v;
        }
        if let Some(v) = env("RM_LABELS") {
            c.labels = v;
        }
        if let Some(n) = env("RM_MAX_RUNNERS").and_then(|v| v.parse().ok()) {
            c.max_runners = n;
        }
        if let Some(n) = env("RM_IDLE_TIMEOUT").and_then(|v| v.parse().ok()) {
            c.idle_timeout_secs = n;
        }
        if let Some(n) = env("RM_POLL").and_then(|v| v.parse().ok()) {
            c.poll_secs = n;
        }
        if env("RM_MOUNT_DOCKER_SOCK").as_deref() == Some("1") {
            c.mount_docker_sock = true;
        }
        if c.validate().is_err() {
            return Config { scopes: c.scopes, ..Config::default() };
        }
        c
    }
}

/// "owner/repo" is a repository, "org" an organization; also "org:name" and "repo:owner/name".
pub fn parse_scope(s: &str) -> Scope {
    let s = s.trim();
    if let Some(p) = s.strip_prefix("org:") {
        Scope::org(p)
    } else if let Some(p) = s.strip_prefix("repo:") {
        Scope::repo(p)
    } else if s.contains('/') {
        Scope::repo(s)
    } else {
        Scope::org(s)
    }
}

/// Where the settings live: $RM_DATA, else the config directory.
pub fn data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("RM_DATA").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))
        .unwrap_or_else(std::env::temp_dir);
    base.join("runner-manager")
}

fn config_path() -> PathBuf {
    data_dir().join("autoscale.json")
}

fn token_path() -> PathBuf {
    data_dir().join("token")
}

/// The token of an earlier sign-in in the web UI, unless GH_TOKEN is set in the environment.
pub fn load_token() {
    if std::env::var("GH_TOKEN").is_ok_and(|t| !t.is_empty()) {
        return;
    }
    if let Ok(t) = std::fs::read_to_string(token_path()) {
        let t = t.trim();
        if !t.is_empty() {
            gh::set_token(Some(t.to_string()));
        }
    }
}

/// Signs in with a GitHub token: checked with `gh`, kept in the data directory (mode 600).
pub fn login(token: &str) -> Result<String, String> {
    let token = token.trim();
    if token.is_empty() || !token.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err("Ungültiges Token / invalid token".into());
    }
    gh::set_token(Some(token.to_string()));
    let st = gh::status();
    if !st.signed_in {
        gh::set_token(None);
        load_token();
        return Err("Token abgelehnt / token rejected".into());
    }
    let p = token_path();
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    write_private(&p, token)?;
    gh_login::cancel();
    kick();
    Ok(st.login)
}

fn forget_token() {
    gh::set_token(None);
    let _ = std::fs::remove_file(token_path());
}

pub fn logout() {
    gh_login::cancel();
    forget_token();
    gh::hosts_logout();
    kick();
}

/// The device flow is confirmed: from now on gh's own login counts, not an older token.
pub fn device_login_done() {
    forget_token();
    event("info", "Bei GitHub angemeldet / signed in to GitHub");
    if std::env::var("GH_TOKEN").is_ok_and(|t| !t.is_empty()) {
        event("warn", "GH_TOKEN ist gesetzt und hat Vorrang, aus .env entfernen / GH_TOKEN is set and wins, remove it from .env");
    }
    kick();
}

#[cfg(unix)]
pub(crate) fn write_private(p: &std::path::Path, text: &str) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(p).map_err(|e| e.to_string())?;
    f.write_all(text.as_bytes()).map_err(|e| e.to_string())
}

#[cfg(not(unix))]
pub(crate) fn write_private(p: &std::path::Path, text: &str) -> Result<(), String> {
    std::fs::write(p, text).map_err(|e| e.to_string())
}

fn load_config() -> Config {
    match std::fs::read_to_string(config_path()) {
        Ok(s) => parse_config(&s).unwrap_or_default(),
        Err(_) => Config::from_env(),
    }
}

fn parse_config(s: &str) -> Option<Config> {
    let mut c: Config = serde_json::from_str(s).ok()?;
    c.rename_taken_profiles();
    c.validate().is_ok().then_some(c)
}

fn save_config(c: &Config) -> Result<(), String> {
    let p = config_path();
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(c).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &p).map_err(|e| e.to_string())
}

// ---- the decision ------------------------------------------------------------------------

/// A managed container as seen in one poll.
#[derive(Debug, Clone)]
pub struct Cont {
    pub name: String,
    pub scope: String,
    pub running: bool,
    /// The exit code of an ended container, where docker tells one.
    pub exit: Option<i32>,
    /// How long it has been ended.
    pub exited_for: Option<Duration>,
    /// Since when the container is known.
    pub age: Duration,
    /// What GitHub says about the runner of this name: (online, busy). `None` = not registered.
    pub gh: Option<(bool, bool)>,
    /// Whether GitHub ever knew it, and how long it has not (since the start if never).
    pub registered: bool,
    pub unregistered_for: Duration,
    /// How long it has been idle (registered, online, no job).
    pub idle_for: Option<Duration>,
}

impl Cont {
    fn state(&self) -> &'static str {
        match self.gh {
            _ if !self.running && failed_exit(self.exit) => "error",
            _ if !self.running => "done",
            Some((_, true)) => "busy",
            Some((true, false)) => "idle",
            _ => "starting",
        }
    }
}

fn failed_exit(code: Option<i32>) -> bool {
    code.is_some_and(|c| c != 0)
}

fn linger(exit: Option<i32>) -> Duration {
    if failed_exit(exit) {
        ERROR_LINGER
    } else {
        DONE_LINGER
    }
}

const FINISHED: &str = "fertig / finished";
const NEVER_REGISTERED: &str = "nicht bei GitHub angemeldet / never registered";
const REGISTRATION_LOST: &str = "Anmeldung verloren / registration lost";
const IDLE: &str = "Leerlauf / idle";
const BY_HAND: &str = "von Hand / by hand";

/// What the history says about a removal.
fn outcome(reason: &str, exit: Option<i32>) -> Outcome {
    match reason {
        IDLE => Outcome::Idle,
        NEVER_REGISTERED => Outcome::NeverRegistered,
        BY_HAND => Outcome::Manual,
        REGISTRATION_LOST => Outcome::Error,
        _ if failed_exit(exit) => Outcome::Error,
        _ => Outcome::Finished,
    }
}

/// A queued job one of our runners could take.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WaitJob {
    pub scope: String,
    pub repo: String,
    pub job: String,
    pub url: String,
    pub since: u64,
}

/// The queued jobs per scope path.
pub type Queue = BTreeMap<String, Vec<WaitJob>>;

/// The jobs without a runner over all scopes, oldest first. `supply` is the number of runners of a scope
/// that will take a job (starting or idle); the oldest of the rest wait. Equal times: in config order.
fn waiting_list(cfg: &Config, queued: &Queue, supply: impl Fn(&str) -> usize) -> Vec<WaitJob> {
    let mut all = Vec::new();
    for s in &cfg.scopes {
        let mut jobs = queued.get(&s.path).cloned().unwrap_or_default();
        jobs.sort_by_key(|j| j.since);
        // starting and idle runners will take the oldest jobs: the newest ones are still waiting
        jobs.drain(..supply(&s.path).min(jobs.len()));
        all.extend(jobs);
    }
    all.sort_by_key(|j| j.since);
    all
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Remove { name: String, reason: &'static str },
    Spawn { scope: String },
    /// A job waits, but the image of the scope's profile has to be built first.
    Build { scope: String },
}

/// What to do now. `queued` are the waiting jobs per scope path; scopes in `failed` could not be
/// read this time: their runners stay as they are and they get no new ones. The image of the
/// scopes in `unbuilt` is not ready yet: their jobs wait without taking a place. Free places go to the
/// jobs that wait longest, whatever their scope.
pub fn plan(cfg: &Config, conts: &[Cont], queued: &Queue, failed: &HashSet<String>, unbuilt: &HashSet<String>) -> Vec<Action> {
    let mut actions = Vec::new();
    let mut alive: Vec<&Cont> = Vec::new();
    for c in conts {
        let is_failed = failed.contains(&c.scope);
        let q = queued.get(&c.scope).map_or(0, Vec::len);
        if !c.running {
            // stays visible for a moment, but takes no place
            if c.exited_for.is_none_or(|d| d >= linger(c.exit)) {
                actions.push(Action::Remove { name: c.name.clone(), reason: FINISHED });
            }
        } else if is_failed {
            alive.push(c);
        } else if c.gh.is_none() && c.unregistered_for > REGISTER_GRACE {
            let reason = if c.registered { REGISTRATION_LOST } else { NEVER_REGISTERED };
            actions.push(Action::Remove { name: c.name.clone(), reason });
        } else if (q == 0 || !cfg.enabled_for(&c.scope)) && c.idle_for.is_some_and(|d| d >= cfg.idle_timeout_for(&c.scope)) {
            actions.push(Action::Remove { name: c.name.clone(), reason: IDLE });
        } else {
            alive.push(c);
        }
    }
    if cfg.paused {
        return actions;
    }
    let mut room = (cfg.max_runners as usize).saturating_sub(alive.len());
    let mut here: HashMap<&str, usize> = HashMap::new();
    for c in &alive {
        *here.entry(&c.scope).or_default() += 1;
    }
    // starting and idle runners will take a waiting job; busy ones will not
    let supply = |scope: &str| alive.iter().filter(|c| c.scope == scope && c.state() != "busy").count();
    let waiting = waiting_list(cfg, queued, supply);
    for j in &waiting {
        if room == 0 {
            break;
        }
        let n = here.entry(&j.scope).or_default();
        if failed.contains(&j.scope) || !cfg.enabled_for(&j.scope) || *n >= cfg.max_runners_for(&j.scope) as usize {
            continue;
        }
        if unbuilt.contains(&j.scope) {
            let build = Action::Build { scope: j.scope.clone() };
            if !actions.contains(&build) {
                actions.push(build);
            }
            continue;
        }
        actions.push(Action::Spawn { scope: j.scope.clone() });
        *n += 1;
        room -= 1;
    }
    actions
}

/// Whether a job with these labels is one of ours.
pub fn job_matches(job_labels: &[String], served: &HashSet<String>) -> bool {
    let l: Vec<String> = job_labels.iter().map(|l| l.to_lowercase()).collect();
    l.iter().any(|x| x == "self-hosted") && l.iter().all(|x| served.contains(x))
}

// ---- shared state ------------------------------------------------------------------------

#[derive(Clone, Serialize)]
pub struct RunnerView {
    pub name: String,
    pub scope: String,
    /// The profile it was started with.
    pub profile: String,
    /// "starting" | "idle" | "busy" | "done" | "error"
    pub state: String,
    pub idle_secs: Option<u64>,
    pub age_secs: u64,
    /// Container start, unix seconds.
    pub started: u64,
    pub cpu_percent: Option<f64>,
    pub mem_mb: Option<f64>,
    pub job: Option<Job>,
}

#[derive(Clone, Serialize)]
pub struct Event {
    pub ts: u64,
    pub level: &'static str,
    pub msg: String,
}

#[derive(Default)]
struct Shared {
    cfg: Config,
    runners: Vec<RunnerView>,
    /// Removed because they never worked; shown as an error for a while, since when.
    broken: Vec<(Instant, RunnerView)>,
    /// Being removed by hand right now: the loop keeps its hands off.
    by_hand: HashSet<String>,
    queued: BTreeMap<String, u32>,
    waiting: Vec<WaitJob>,
    events: VecDeque<Event>,
    docker_ok: bool,
    docker_detail: String,
    errors: BTreeMap<String, String>,
    last_tick: Option<u64>,
}

fn shared() -> MutexGuard<'static, Shared> {
    static S: OnceLock<Mutex<Shared>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Shared { cfg: load_config(), ..Default::default() }))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

static KICK: AtomicBool = AtomicBool::new(false);

pub(crate) fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub(crate) fn event(level: &'static str, msg: impl Into<String>) {
    let msg = msg.into();
    eprintln!("[{level}] {msg}");
    let mut s = shared();
    s.events.push_front(Event { ts: now(), level, msg });
    s.events.truncate(200);
}

/// Next look right now (after a settings change).
pub fn kick() {
    KICK.store(true, Ordering::SeqCst);
}

pub fn config() -> Config {
    shared().cfg.clone()
}

pub fn set_config(mut c: Config) -> Result<(), String> {
    c.drop_unknown_scopes();
    c.validate()?;
    save_config(&c)?;
    shared().cfg = c;
    kick();
    Ok(())
}

/// Somebody pressed "Build" on an imported profile: from now on it is built like any other.
pub fn approve_profile(id: &str) -> Result<(), String> {
    let mut c = config();
    match c.profiles.get_mut(id).and_then(|p| p.source.as_mut()).filter(|s| !s.approved) {
        Some(s) => s.approved = true,
        None => return Ok(()),
    }
    set_config(c)
}

pub fn snapshot() -> Value {
    let (cfg, running) = {
        let s = shared();
        let running = s.runners.iter().filter(|r| !matches!(r.state.as_str(), "done" | "error")).map(|r| r.scope.clone()).collect();
        (s.cfg.clone(), running)
    };
    let (profiles, caches) = (profiles::snapshot(&cfg), caches::snapshot(&cfg, &running));
    let s = shared();
    let broken = s.broken.iter().filter(|(t, _)| t.elapsed() < ERROR_LINGER).map(|(_, v)| v);
    json!({
        "config": s.cfg,
        "runners": s.runners.iter().chain(broken).collect::<Vec<_>>(),
        "queued": s.queued,
        "waiting": s.waiting,
        "events": s.events,
        "docker": { "ok": s.docker_ok, "detail": s.docker_detail },
        "errors": s.errors,
        "profiles": profiles,
        "caches": caches,
        "last_tick": s.last_tick,
        "now": now(),
    })
}

// ---- docker ------------------------------------------------------------------------------

pub(crate) fn docker() -> std::process::Command {
    sys::hidden("docker")
}

/// A managed container as docker lists it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Found {
    name: String,
    pub running: bool,
    pub scope: String,
    profile: String,
    created: Option<u64>,
    exit: Option<i32>,
}

/// The managed containers, by their label.
pub(crate) fn list_containers() -> Result<Vec<Found>, String> {
    let mut c = docker();
    c.args(["ps", "-a", "--filter", &format!("label={LABEL}"), "--format"]);
    c.arg(format!("{{{{.Names}}}}|{{{{.State}}}}|{{{{.Label \"{LABEL_SCOPE}\"}}}}|{{{{.CreatedAt}}}}|{{{{.Status}}}}|{{{{.Label \"{LABEL_PROFILE}\"}}}}"));
    let o = sys::run(c, None)?;
    if !o.ok {
        return Err(o.text());
    }
    Ok(parse_ps(&o.stdout))
}

/// docker's "2026-12-29 10:00:00 +0100 CET" in unix seconds; the zone's name adds nothing.
pub(crate) fn docker_time(s: &str) -> Option<u64> {
    let s = s.split_whitespace().take(3).collect::<Vec<_>>().join(" ");
    chrono::DateTime::parse_from_str(&s, "%Y-%m-%d %H:%M:%S %z").ok()?.timestamp().try_into().ok()
}

fn parse_ps(out: &str) -> Vec<Found> {
    out.lines()
        .filter_map(|l| {
            let mut p = l.splitn(6, '|');
            let (name, state, scope) = (p.next()?, p.next()?, p.next()?);
            let (created, status, profile) = (p.next().unwrap_or(""), p.next().unwrap_or(""), p.next().unwrap_or(""));
            // on its way out already
            if state == "removing" {
                return None;
            }
            // "Exited (1) 3 minutes ago"
            let code = status.strip_prefix("Exited (").and_then(|r| r.split_once(')')).and_then(|(n, _)| n.parse().ok());
            Some(Found {
                name: name.to_string(),
                running: matches!(state, "running" | "created" | "restarting" | "paused"),
                scope: scope.to_string(),
                // started by an earlier version: without this label
                profile: if profile.is_empty() { profiles::BASE } else { profile }.to_string(),
                created: docker_time(created),
                exit: if state == "dead" { Some(-1) } else { code },
            })
        })
        .collect()
}

/// CPU percent and memory (MiB) of running containers, from one `docker stats` call.
fn container_stats(names: &[&str]) -> HashMap<String, (Option<f64>, Option<f64>)> {
    if names.is_empty() {
        return HashMap::new();
    }
    let mut c = docker();
    c.args(["stats", "--no-stream", "--format", "{{json .}}"]).args(names);
    // one that ended meanwhile makes docker complain; what it printed still counts
    sys::run(c, None).map(|o| parse_stats(&o.stdout)).unwrap_or_default()
}

fn parse_stats(out: &str) -> HashMap<String, (Option<f64>, Option<f64>)> {
    let round = |v: f64| (v * 10.0).round() / 10.0;
    out.lines()
        .filter_map(|l| {
            let v: Value = serde_json::from_str(l).ok()?;
            let cpu = v["CPUPerc"].as_str().and_then(|p| p.trim().strip_suffix('%')?.parse::<f64>().ok());
            let mem = v["MemUsage"].as_str().and_then(|m| mebibytes(m.split('/').next()?));
            Some((v["Name"].as_str()?.to_string(), (cpu.map(round), mem.map(round))))
        })
        .collect()
}

/// docker's "12.5MiB".
pub(crate) fn mebibytes(s: &str) -> Option<f64> {
    let s = s.trim();
    let (n, unit) = s.split_at(s.find(|c: char| c.is_ascii_alphabetic())?);
    let bytes = match unit {
        "B" => 1.0,
        "KiB" => 1024.0,
        "MiB" => 1024.0 * 1024.0,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        "TiB" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        "kB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        _ => return None,
    };
    Some(n.trim().parse::<f64>().ok()? * bytes / (1024.0 * 1024.0))
}

/// What `docker inspect` adds: the values that must stay out of the log, and when the container ended.
fn inspect(name: &str) -> (Vec<String>, Option<u64>) {
    let mut c = docker();
    c.args(["inspect", "--type", "container", "--format", "{{json .}}", name]);
    let v: Value = sys::run(c, None).ok().filter(|o| o.ok).and_then(|o| serde_json::from_str(o.stdout.trim()).ok()).unwrap_or_default();
    let secrets = v["Config"]["Env"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e.as_str()?.split_once('='))
        .filter(|(k, _)| k.ends_with("TOKEN"))
        .map(|(_, v)| v.to_string())
        .collect();
    let ended = match v["State"]["Running"].as_bool() {
        // the year 1 while it has not ended
        Some(false) => unix_time(&v["State"]["FinishedAt"]).filter(|t| *t > 0),
        _ => None,
    };
    (secrets, ended)
}

/// The last lines of a container's output, without secrets.
fn container_log(name: &str, lines: usize, secrets: &[String]) -> Result<String, String> {
    let mut c = docker();
    c.args(["logs", "--tail", &lines.to_string(), "--timestamps", name]);
    let o = sys::run(c, None)?;
    if !o.ok {
        return Err(o.text());
    }
    let text = redact::clean(&merge_output(&o.stdout, &o.stderr), secrets);
    Ok(cap(&text, MAX_LOG_BYTES).to_string())
}

/// Both streams in the order of docker's time stamps (all of the same width, in UTC).
fn merge_output(stdout: &str, stderr: &str) -> String {
    let mut lines: Vec<(&str, &str)> = Vec::new();
    for stream in [stdout, stderr] {
        let mut stamp = "";
        for l in stream.lines() {
            let first = l.split(' ').next().unwrap_or("");
            if first.len() >= 20 && first.as_bytes()[4] == b'-' && first.as_bytes()[10] == b'T' {
                stamp = first;
            }
            lines.push((stamp, l));
        }
    }
    lines.sort_by_key(|(t, _)| *t);
    lines.iter().map(|(_, l)| *l).collect::<Vec<_>>().join("\n")
}

/// The end of a text, whole lines, at most `max` bytes.
fn cap(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut from = text.len() - max;
    while !text.is_char_boundary(from) {
        from += 1;
    }
    let end = &text[from..];
    end.find('\n').map_or(end, |i| &end[i + 1..])
}

/// A runner's output: from its container, or what was kept of it. Err = (HTTP status, message).
pub fn logs(name: &str, lines: usize) -> Result<Value, (u16, String)> {
    if !history::valid_name(name) {
        return Err((400, "invalid name".into()));
    }
    let found = list_containers();
    // only containers with our label: the name alone opens no other container's output
    if let Some(f) = found.iter().flatten().find(|f| f.name == name) {
        if let Ok(text) = container_log(name, lines, &inspect(name).0) {
            return Ok(json!({ "text": text, "running": f.running, "source": "live" }));
        }
    }
    let s = store();
    if let Some(text) = s.read_log(name) {
        return Ok(json!({ "text": history::tail(&text, lines), "running": false, "source": "saved" }));
    }
    if let Err(e) = found {
        return Err((503, e));
    }
    if s.knows(name) || name.starts_with(NAME_PREFIX) {
        return Ok(json!({ "text": "", "running": false, "source": "none" }));
    }
    Err((404, "unknown runner".into()))
}

fn remove_container(name: &str) -> Result<(), String> {
    let mut c = docker();
    c.args(["rm", "-f", name]);
    let o = sys::run(c, None)?;
    if o.ok {
        Ok(())
    } else {
        Err(o.text())
    }
}

/// Keeps a container's last output, removes it and puts it into the history. Err = still there.
fn finish(f: &Found, started: u64, job: Option<Job>, reason: &str) -> Result<(), String> {
    let (secrets, ended) = inspect(&f.name);
    let log = container_log(&f.name, SAVED_LINES, &secrets).unwrap_or_default();
    if !log.is_empty() {
        if let Err(e) = store().save_log(&f.name, &log) {
            event("warn", format!("{}: Log: {e}", f.name));
        }
    }
    remove_container(&f.name)?;
    let job = job.or_else(|| job_from_log(&f.scope, &log));
    remember(Entry::new(&f.name, &f.scope, started, ended.unwrap_or_else(now), outcome(reason, f.exit), job));
    Ok(())
}

/// Into the history; false when it is there already.
fn remember(e: Entry) -> bool {
    let name = e.name.clone();
    let r = store().record(e);
    r.unwrap_or_else(|e| {
        event("warn", format!("{name}: history.json: {e}"));
        true
    })
}

/// A job too short to be seen at GitHub: the runner prints its name. Only where the repository is
/// certain; the link then leads to the repository's runs.
fn job_from_log(scope: &str, log: &str) -> Option<Job> {
    let name = log.lines().rev().find_map(|l| l.split_once("Z: Running job: "))?.1.trim();
    let s = parse_scope(scope);
    (s.kind == "repo" && !name.is_empty()).then(|| Job { name: name.into(), repo: s.path.clone(), url: format!("{}/actions", s.url()) })
}

/// Every runner's name begins with this.
const NAME_PREFIX: &str = "rm-";
static COUNTER: AtomicU32 = AtomicU32::new(0);

fn short_id() -> String {
    let n = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    let k = COUNTER.fetch_add(1, Ordering::SeqCst).wrapping_mul(2_654_435_761);
    format!("{:06x}", (n ^ k ^ std::process::id()) & 0xff_ffff)
}

fn container_name(scope: &Scope) -> String {
    let part: String = scope
        .service_part()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    format!("{NAME_PREFIX}{part}-{}", short_id())
}

/// Starts one ephemeral runner container for a scope. The image of its profile must be there already.
fn spawn(cfg: &Config, scope: &Scope) -> Result<String, String> {
    let image = cfg.recipe_for(&scope.path).map_or_else(|| cfg.image_for(&scope.path).to_string(), |r| r.image());
    // held until the container is there: nobody may empty the volume in between
    let _lock = cfg.cache_enabled_for(&scope.path).then(caches::mounting);
    let cache = _lock.as_ref().and_then(|_| {
        // better a slow job than none
        caches::prepare(&scope.path, &image).map_err(|e| event("warn", format!("{}: ohne Cache / without cache: {e}", scope.path))).ok()
    });
    let token = gh::runner_token(scope, "registration-token")?;
    let name = container_name(scope);
    let mut c = docker();
    c.args(["run", "-d", "--name", &name, "--restart", "no", "--label", LABEL, "--label"]);
    c.arg(format!("{LABEL_SCOPE}={}", scope.path));
    c.arg("--label").arg(format!("{LABEL_PROFILE}={}", cfg.profile_for(&scope.path)));
    if let Some(v) = &cache {
        c.arg("-v").arg(format!("{v}:/cache"));
        for (k, v) in cfg.cache_env(&scope.path) {
            c.arg("-e").arg(format!("{k}={v}"));
        }
    }
    if cfg.mount_docker_sock {
        c.args(["-v", "/var/run/docker.sock:/var/run/docker.sock"]);
    }
    // `-e NAME` without a value copies it from our environment: the token is on no command line
    c.env("RUNNER_TOKEN", &token);
    c.args(["-e", "RUNNER_TOKEN", "-e", "EPHEMERAL=true", "-e"]);
    c.arg(format!("RUNNER_NAME={name}"));
    c.arg("-e").arg(format!("LABELS={}", cfg.label_list(&scope.path).join(",")));
    if scope.kind == "org" {
        c.arg("-e").arg(format!("ORG_NAME={}", scope.path)).args(["-e", "RUNNER_SCOPE=org"]);
    } else {
        c.arg("-e").arg(format!("REPO_URL={}", scope.url()));
    }
    c.arg(&image);
    let o = sys::run(c, None)?;
    if o.ok {
        if let Some(v) = &cache {
            caches::used(v, &image);
        }
        Ok(name)
    } else {
        Err(o.text().replace(&token, "***"))
    }
}

// ---- GitHub ------------------------------------------------------------------------------

struct GhRunner {
    id: u64,
    online: bool,
    busy: bool,
}

fn gh_runners(scope: &Scope) -> Result<HashMap<String, GhRunner>, String> {
    let v = gh::get(&format!("{}/actions/runners?per_page=100", scope.api()))?;
    let mut m = HashMap::new();
    for r in v["runners"].as_array().into_iter().flatten() {
        if let (Some(n), Some(id)) = (r["name"].as_str(), r["id"].as_u64()) {
            m.insert(
                n.to_string(),
                GhRunner { id, online: r["status"].as_str() == Some("online"), busy: r["busy"].as_bool().unwrap_or(false) },
            );
        }
    }
    Ok(m)
}

/// GitHub's and docker's times ("2026-12-29T10:00:00Z") in unix seconds.
fn unix_time(v: &Value) -> Option<u64> {
    chrono::DateTime::parse_from_rfc3339(v.as_str()?).ok()?.timestamp().try_into().ok()
}

/// The queued jobs of a run (`jobs` is GitHub's answer) that our runners could take.
fn queued_jobs(scope: &str, repo: &str, run: &Value, jobs: &Value, served: &HashSet<String>) -> Vec<WaitJob> {
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    jobs["jobs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|j| j["status"].as_str() == Some("queued"))
        .filter(|j| {
            let labels: Vec<String> = j["labels"].as_array().into_iter().flatten().filter_map(|l| l.as_str().map(String::from)).collect();
            job_matches(&labels, served)
        })
        .map(|j| WaitJob {
            scope: scope.into(),
            repo: repo.into(),
            job: text(&j["name"]),
            url: text(&j["html_url"]),
            since: unix_time(&j["created_at"]).or_else(|| unix_time(&run["created_at"])).unwrap_or_else(now),
        })
        .collect()
}

/// The jobs these runners work on: (runner name, job).
fn jobs_of(repo: &str, jobs: &Value, runners: &HashSet<String>) -> Vec<(String, Job)> {
    jobs["jobs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|j| {
            let runner = j["runner_name"].as_str().filter(|n| runners.contains(*n))?;
            let text = |k: &str| j[k].as_str().unwrap_or("").to_string();
            Some((runner.to_string(), Job { name: text("name"), repo: repo.into(), url: text("html_url") }))
        })
        .collect()
}

fn run_jobs(repo: &str, run: &Value) -> Result<Value, String> {
    let id = run["id"].as_u64().ok_or("run without id")?;
    gh::get(&format!("repos/{repo}/actions/runs/{id}/jobs?per_page=100"))
}

/// Waiting jobs in one repository that our runners could take, from the runs that have not begun.
fn queued_in_repo(scope: &str, repo: &str, served: &HashSet<String>) -> Result<Vec<WaitJob>, String> {
    let runs = gh::get(&format!("repos/{repo}/actions/runs?status=queued&per_page=30"))?;
    let mut out = Vec::new();
    for run in runs["workflow_runs"].as_array().into_iter().flatten() {
        out.extend(queued_jobs(scope, repo, run, &run_jobs(repo, run)?, served));
    }
    Ok(out)
}

/// What the runs in progress of one repository showed.
struct Progress {
    at: Instant,
    /// Jobs still queued there, e.g. the rest of a matrix.
    waiting: Vec<WaitJob>,
}

/// Looks at the runs in progress of one repository. `calls` is what may still be asked.
fn look_at_progress(scope: &str, repo: &str, served: &HashSet<String>, runners: &HashSet<String>, calls: &mut u32) -> (Vec<WaitJob>, Vec<(String, Job)>) {
    let (mut waiting, mut found) = (Vec::new(), Vec::new());
    *calls -= 1;
    let runs = gh::get(&format!("repos/{repo}/actions/runs?status=in_progress&per_page=10")).unwrap_or_default();
    for run in runs["workflow_runs"].as_array().into_iter().flatten() {
        if *calls == 0 {
            break;
        }
        *calls -= 1;
        let Ok(jobs) = run_jobs(repo, run) else { continue };
        waiting.extend(queued_jobs(scope, repo, run, &jobs, served));
        found.extend(jobs_of(repo, &jobs, runners));
    }
    (waiting, found)
}

/// The repositories to watch for a scope; for an organization without a list the newest ten.
fn watched_repos(cfg: &Config, scope: &Scope, cache: &mut HashMap<String, (Instant, Vec<String>)>) -> Result<Vec<String>, String> {
    if scope.kind == "repo" {
        return Ok(vec![scope.path.clone()]);
    }
    let prefix = format!("{}/", scope.path.to_lowercase());
    let listed: Vec<String> = cfg.watch_repos.iter().filter(|r| r.to_lowercase().starts_with(&prefix)).cloned().collect();
    if !listed.is_empty() {
        return Ok(listed);
    }
    if let Some((t, v)) = cache.get(&scope.path) {
        if t.elapsed() < Duration::from_secs(600) {
            return Ok(v.clone());
        }
    }
    let v = gh::get(&format!("orgs/{}/repos?per_page=10&sort=pushed", scope.path))?;
    let repos: Vec<String> = v.as_array().into_iter().flatten().filter_map(|r| r["full_name"].as_str().map(String::from)).collect();
    cache.insert(scope.path.clone(), (Instant::now(), repos.clone()));
    Ok(repos)
}

fn deregister(scope: &Scope, id: u64) -> Result<(), String> {
    gh::api("DELETE", &format!("{}/actions/runners/{id}", scope.api()), None).map(|_| ())
}

// ---- the loop ----------------------------------------------------------------------------

/// What the loop remembers about a container.
struct Track {
    scope: String,
    profile: String,
    first_seen: Instant,
    /// Unix seconds.
    started: u64,
    idle_since: Option<Instant>,
    /// Since when it is ended, and its exit code.
    exited: Option<(Instant, Option<i32>)>,
    /// GitHub's last word: (online, busy), and when.
    gh: Option<(bool, bool)>,
    gh_seen: Option<Instant>,
    job: Option<Job>,
    job_tries: u32,
    job_next: Instant,
}

impl Track {
    fn new(scope: &str, profile: &str, started: u64) -> Track {
        let t = Instant::now();
        Track { scope: scope.into(), profile: profile.into(), first_seen: t, started, idle_since: None, exited: None, gh: None, gh_seen: None, job: None, job_tries: 0, job_next: t }
    }

    fn busy(&self) -> bool {
        self.exited.is_none() && self.gh.is_some_and(|(_, busy)| busy)
    }

    fn view(&self, name: &str, state: &str) -> RunnerView {
        RunnerView {
            name: name.into(),
            scope: self.scope.clone(),
            profile: self.profile.clone(),
            state: state.into(),
            idle_secs: self.idle_since.map(|i| i.elapsed().as_secs()),
            age_secs: self.first_seen.elapsed().as_secs(),
            started: self.started,
            cpu_percent: None,
            mem_mb: None,
            job: self.job.clone(),
        }
    }
}

/// What the loop keeps between two looks.
#[derive(Default)]
struct Memory {
    tracks: HashMap<String, Track>,
    /// The repositories of an organization, and when they were read.
    repos: HashMap<String, (Instant, Vec<String>)>,
    /// Per repository.
    progress: HashMap<String, Progress>,
}

/// Reads the runs in progress where it is worth it: they hold the queued rest of a matrix, and tell
/// which job a busy runner has. `repos` are (scope, repository, served labels). Bounded: at most
/// PROGRESS_CALLS questions per look, the repositories not looked at for longest first.
fn read_progress(mem: &mut Memory, mut repos: Vec<(Scope, String, HashSet<String>)>) {
    let t = Instant::now();
    let due = |tr: &Track| tr.busy() && tr.job.is_none() && tr.job_tries < JOB_TRIES && tr.job_next <= t;
    repos.retain(|(s, r, _)| {
        let old = mem.progress.get(r);
        old.is_none_or(|p| !p.waiting.is_empty() || t.duration_since(p.at) >= PROGRESS_REST)
            || mem.tracks.values().any(|tr| {
                tr.scope == s.path && tr.busy() && (s.kind == "repo" || due(tr) || tr.job.as_ref().is_some_and(|j| &j.repo == r))
            })
    });
    repos.sort_by_key(|(_, r, _)| mem.progress.get(r).map(|p| p.at));
    for tr in mem.tracks.values_mut() {
        if due(tr) && repos.iter().any(|(s, ..)| s.path == tr.scope) {
            tr.job_tries += 1;
            tr.job_next = t + JOB_RETRY;
        }
    }
    let unknown: HashSet<String> = mem.tracks.iter().filter(|(_, tr)| tr.busy() && tr.job.is_none()).map(|(n, _)| n.clone()).collect();
    let mut calls = PROGRESS_CALLS;
    for (s, r, served) in &repos {
        if calls == 0 {
            break;
        }
        let (waiting, found) = look_at_progress(&s.path, r, served, &unknown, &mut calls);
        mem.progress.insert(r.clone(), Progress { at: Instant::now(), waiting });
        for (runner, job) in found {
            if let Some(tr) = mem.tracks.get_mut(&runner) {
                tr.job = Some(job);
            }
        }
    }
}

/// One look and its consequences.
fn tick(mem: &mut Memory) {
    let cfg = config();
    let found = match list_containers() {
        Ok(f) => f,
        Err(e) => {
            let mut s = shared();
            s.docker_ok = false;
            s.docker_detail = e;
            s.last_tick = Some(now());
            return;
        }
    };
    let by_hand = {
        let mut s = shared();
        s.docker_ok = true;
        s.docker_detail.clear();
        s.by_hand.clone()
    };
    // containers that went away without us
    let names: HashSet<&String> = found.iter().map(|f| &f.name).collect();
    let gone: Vec<String> = mem.tracks.keys().filter(|n| !names.contains(n)).cloned().collect();
    for name in gone {
        let Some(tr) = mem.tracks.remove(&name) else { continue };
        if by_hand.contains(&name) {
            continue;
        }
        let (reason, exit) = tr.exited.map_or((BY_HAND, None), |(_, exit)| (FINISHED, exit));
        if remember(Entry::new(&name, &tr.scope, tr.started, now(), outcome(reason, exit), tr.job)) {
            event("info", format!("{name}: von außen entfernt / removed from outside"));
        }
    }

    let mut failed: HashSet<String> = HashSet::new();
    let mut errors: BTreeMap<String, String> = BTreeMap::new();
    let mut known: HashMap<String, HashMap<String, GhRunner>> = HashMap::new();
    let mut queued: Queue = BTreeMap::new();
    let mut watched: Vec<(Scope, String, HashSet<String>)> = Vec::new();

    // the scopes to read: the configured ones and those of containers still around
    let mut scopes: Vec<Scope> = cfg.scopes.clone();
    for f in &found {
        if !scopes.iter().any(|s| s.path == f.scope) {
            let s = parse_scope(&f.scope);
            if s.valid() {
                scopes.push(s);
            }
        }
    }
    for s in &scopes {
        match gh_runners(s) {
            Ok(m) => {
                known.insert(s.path.clone(), m);
            }
            Err(e) => {
                failed.insert(s.path.clone());
                errors.insert(s.path.clone(), e);
                continue;
            }
        }
        if !cfg.scopes.contains(s) || !cfg.enabled_for(&s.path) {
            continue;
        }
        let served = cfg.served_labels(&s.path);
        let mut jobs = Vec::new();
        match watched_repos(&cfg, s, &mut mem.repos) {
            Err(e) => {
                failed.insert(s.path.clone());
                errors.insert(s.path.clone(), e);
            }
            Ok(repos) => {
                for r in repos {
                    match queued_in_repo(&s.path, &r, &served) {
                        Ok(j) => {
                            jobs.extend(j);
                            watched.push((s.clone(), r, served.clone()));
                        }
                        // an organization's repository may have no Actions or no access
                        Err(e) if s.kind == "org" => errors.insert(r, e).map(|_| ()).unwrap_or(()),
                        Err(e) => {
                            failed.insert(s.path.clone());
                            errors.insert(s.path.clone(), e);
                        }
                    }
                }
            }
        }
        queued.insert(s.path.clone(), jobs);
    }

    let t = Instant::now();
    for f in &found {
        let tr = mem.tracks.entry(f.name.clone()).or_insert_with(|| Track::new(&f.scope, &f.profile, now()));
        tr.started = f.created.unwrap_or(tr.started);
        if !f.running {
            tr.exited.get_or_insert((t, f.exit));
            tr.idle_since = None;
            continue;
        }
        tr.exited = None;
        let Some(m) = known.get(&f.scope) else {
            // not read this time: the last word stays
            tr.idle_since = None;
            continue;
        };
        tr.gh = m.get(&f.name).map(|g| (g.online, g.busy));
        if tr.gh.is_some() {
            tr.gh_seen = Some(t);
        }
        match tr.gh {
            Some((true, false)) => {
                tr.idle_since.get_or_insert(t);
            }
            _ => tr.idle_since = None,
        }
    }
    let repos: HashSet<&String> = watched.iter().map(|(_, r, _)| r).collect();
    mem.progress.retain(|r, _| repos.contains(r));
    read_progress(mem, watched.clone());
    for (s, r, _) in &watched {
        let jobs = queued.entry(s.path.clone()).or_default();
        for j in mem.progress.get(r).into_iter().flat_map(|p| &p.waiting) {
            // the run may have begun between the two questions
            if j.url.is_empty() || !jobs.iter().any(|o| o.url == j.url) {
                jobs.push(j.clone());
            }
        }
    }

    let conts: Vec<Cont> = found
        .iter()
        .filter_map(|f| {
            let tr = mem.tracks.get(&f.name)?;
            Some(Cont {
                name: f.name.clone(),
                scope: f.scope.clone(),
                running: f.running,
                exit: f.exit,
                exited_for: tr.exited.map(|(since, _)| since.elapsed()),
                age: tr.first_seen.elapsed(),
                gh: tr.gh,
                registered: tr.gh_seen.is_some(),
                unregistered_for: tr.gh_seen.unwrap_or(tr.first_seen).elapsed(),
                idle_for: tr.idle_since.map(|i| i.elapsed()),
            })
        })
        .collect();

    // the targets whose image is not there; a failed build is shown at the target
    let images = profiles::refresh();
    let mut unbuilt: HashSet<String> = HashSet::new();
    for s in &cfg.scopes {
        let Some(image) = cfg.recipe_for(&s.path).map(|r| r.image()).filter(|i| !profiles::usable(i)) else { continue };
        unbuilt.insert(s.path.clone());
        let unapproved = || {
            let t = "importiert, wird erst nach „Jetzt bauen“ gebaut / imported, is built once you press “Build now”";
            cfg.awaits_approval(&s.path).then(|| t.to_string())
        };
        let failure = images.clone().err().or_else(unapproved).or_else(|| profiles::failure(&image));
        if let Some(e) = failure.filter(|_| cfg.enabled_for(&s.path)) {
            errors.entry(s.path.clone()).or_insert_with(|| format!("Profil {} nicht bereit / profile not ready: {e}", cfg.profile_for(&s.path)));
        }
    }

    let actions = plan(&cfg, &conts, &queued, &failed, &unbuilt);
    let mut removed: HashSet<&String> = HashSet::new();
    let mut started: Vec<RunnerView> = Vec::new();
    for a in &actions {
        match a {
            Action::Remove { name, reason } => {
                let (Some(f), Some(tr)) = (found.iter().find(|f| &f.name == name), mem.tracks.get(name)) else { continue };
                if shared().by_hand.contains(name) {
                    continue;
                }
                let mut blocked = None;
                if f.running {
                    // deregister first: GitHub refuses while a job runs, so a job is never killed
                    if let Some(g) = known.get(&f.scope).and_then(|m| m.get(name)) {
                        if let Err(e) = deregister(&parse_scope(&f.scope), g.id) {
                            blocked = Some(e);
                        }
                    }
                }
                match blocked {
                    Some(e) => event("warn", format!("{name}: bleibt / kept ({e})")),
                    None => match finish(f, tr.started, tr.job.clone(), reason) {
                        Ok(()) => {
                            event("info", format!("{name}: entfernt / removed ({reason})"));
                            removed.insert(name);
                            if matches!(*reason, NEVER_REGISTERED | REGISTRATION_LOST) {
                                let mut s = shared();
                                s.broken.retain(|(t, _)| t.elapsed() < ERROR_LINGER);
                                s.broken.push((Instant::now(), tr.view(name, "error")));
                            }
                        }
                        Err(e) => event("warn", format!("{name}: {e}")),
                    },
                }
            }
            Action::Build { scope } => {
                if let Some(r) = cfg.recipe_for(scope).filter(|_| !cfg.awaits_approval(scope)) {
                    profiles::request(&r, false);
                }
            }
            Action::Spawn { scope } => {
                let sc = parse_scope(scope);
                match spawn(&cfg, &sc) {
                    Ok(name) => {
                        event("info", format!("{name}: gestartet / started ({scope})"));
                        let tr = Track::new(scope, cfg.profile_for(scope), now());
                        started.push(tr.view(&name, "starting"));
                        mem.tracks.insert(name, tr);
                    }
                    Err(e) => event("warn", format!("{scope}: {e}")),
                }
            }
        }
    }
    for n in &removed {
        mem.tracks.remove(*n);
    }
    let count: u32 = queued.values().map(|j| j.len() as u32).sum();
    let running = |scope: Option<&str>| conts.iter().filter(|c| c.running && scope.is_none_or(|s| c.scope == s)).count();
    let full = if cfg.paused || count == 0 {
        None
    } else if running(None) >= cfg.max_runners as usize {
        Some(format!("Maximum {} erreicht, {count} Jobs warten / limit reached, jobs waiting", cfg.max_runners))
    } else {
        // room left overall, but a scope is at its own maximum
        queued.iter().find(|(p, j)| !j.is_empty() && running(Some(p)) >= cfg.max_runners_for(p) as usize).map(|(p, j)| {
            format!("{p}: Maximum {} erreicht, {} Jobs warten / limit reached, jobs waiting", cfg.max_runners_for(p), j.len())
        })
    };
    if let Some(msg) = full {
        let mut s = shared();
        if s.events.front().map(|e| e.msg.as_str()) != Some(msg.as_str()) {
            s.events.push_front(Event { ts: now(), level: "info", msg });
        }
    }

    // the view: containers as they are after the actions
    let left: Vec<&Cont> = conts.iter().filter(|c| !removed.contains(&c.name)).collect();
    let stats = container_stats(&left.iter().filter(|c| c.running).map(|c| c.name.as_str()).collect::<Vec<_>>());
    let mut view: Vec<RunnerView> = left
        .iter()
        .filter_map(|c| {
            let mut v = mem.tracks.get(&c.name)?.view(&c.name, c.state());
            (v.cpu_percent, v.mem_mb) = stats.get(&c.name).copied().unwrap_or_default();
            Some(v)
        })
        .chain(started)
        .collect();
    let supply = |scope: &str| view.iter().filter(|v| v.scope == scope && matches!(v.state.as_str(), "starting" | "idle")).count();
    let waiting = waiting_list(&cfg, &queued, supply);
    {
        // removed by hand while we were looking
        let h = store();
        view.retain(|v| !h.knows(&v.name));
    }
    view.sort_by(|a, b| a.name.cmp(&b.name));
    let mut s = shared();
    s.runners = view;
    s.queued = queued.into_iter().map(|(p, j)| (p, j.len() as u32)).collect();
    s.waiting = waiting;
    s.errors = errors;
    s.last_tick = Some(now());
}

/// Between two looks: removes ended containers whose time to be seen is over. Asks docker only then.
fn sweep(mem: &mut Memory) {
    let over: Vec<String> = mem
        .tracks
        .iter()
        .filter(|(_, tr)| tr.exited.is_some_and(|(since, exit)| since.elapsed() >= linger(exit)))
        .map(|(n, _)| n.clone())
        .collect();
    for name in over {
        let Some(tr) = mem.tracks.get_mut(&name) else { continue };
        if shared().by_hand.contains(&name) {
            continue;
        }
        let exit = tr.exited.and_then(|(_, e)| e);
        let f = Found { name: name.clone(), running: false, scope: tr.scope.clone(), profile: tr.profile.clone(), created: None, exit };
        match finish(&f, tr.started, tr.job.clone(), FINISHED) {
            Ok(()) => {
                event("info", format!("{name}: entfernt / removed ({FINISHED})"));
                mem.tracks.remove(&name);
                shared().runners.retain(|r| r.name != name);
            }
            Err(e) => {
                // again after the same time
                tr.exited = Some((Instant::now(), exit));
                event("warn", format!("{name}: {e}"));
            }
        }
    }
}

/// Starts the background loop.
pub fn start() {
    std::thread::spawn(|| {
        let mut mem = Memory::default();
        loop {
            tick(&mut mem);
            let wait = Duration::from_secs(config().poll_secs);
            let t = Instant::now();
            while t.elapsed() < wait && !KICK.swap(false, Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(500));
                sweep(&mut mem);
            }
        }
    });
}

/// Removes a runner by hand (the web UI's button); a running job is killed.
pub fn stop_runner(name: &str) -> Result<(), String> {
    if !shared().by_hand.insert(name.to_string()) {
        return Ok(()); // a second click
    }
    let r = stop_now(name);
    let mut s = shared();
    s.by_hand.remove(name);
    if r.is_ok() {
        s.runners.retain(|v| v.name != name);
        s.broken.retain(|(_, v)| v.name != name);
    }
    drop(s);
    r?;
    kick();
    Ok(())
}

fn stop_now(name: &str) -> Result<(), String> {
    let found = list_containers()?;
    let (view, broken) = {
        let s = shared();
        (s.runners.iter().find(|v| v.name == name).cloned(), s.broken.iter().any(|(_, v)| v.name == name))
    };
    let Some(f) = found.iter().find(|f| f.name == name) else {
        // only its error is still shown
        return if broken { Ok(()) } else { Err("unknown runner".into()) };
    };
    let started = f.created.or(view.as_ref().map(|v| v.started)).unwrap_or_else(now);
    let sc = parse_scope(&f.scope);
    if f.running {
        if let Ok(m) = gh_runners(&sc) {
            if let Some(g) = m.get(name) {
                let _ = deregister(&sc, g.id);
            }
        }
    }
    // an ended one is only cleared away: how it ended counts
    finish(f, started, view.and_then(|v| v.job), if f.running { BY_HAND } else { FINISHED })?;
    event("info", format!("{name}: von Hand entfernt / removed by hand"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// All images are there.
    fn plan(cfg: &Config, conts: &[Cont], queued: &Queue, failed: &HashSet<String>) -> Vec<Action> {
        super::plan(cfg, conts, queued, failed, &HashSet::new())
    }

    fn cfg(max: u32) -> Config {
        Config { scopes: vec![Scope::repo("o/a"), Scope::org("org")], max_runners: max, idle_timeout_secs: 60, ..Config::default() }
    }

    fn cont(name: &str, scope: &str, running: bool, gh: Option<(bool, bool)>, idle: Option<u64>, age: u64) -> Cont {
        Cont {
            name: name.into(),
            scope: scope.into(),
            running,
            exit: (!running).then_some(0),
            exited_for: (!running).then_some(Duration::from_secs(999)),
            age: Duration::from_secs(age),
            gh,
            registered: gh.is_some(),
            unregistered_for: Duration::from_secs(age),
            idle_for: idle.map(Duration::from_secs),
        }
    }

    /// So many jobs per scope, all of the same age.
    fn q(v: &[(&str, u32)]) -> Queue {
        v.iter().map(|(k, n)| (k.to_string(), vec![WaitJob { scope: k.to_string(), ..Default::default() }; *n as usize])).collect()
    }

    /// Jobs per scope with their times; the job's name is its time.
    fn aged(v: &[(&str, &[u64])]) -> Queue {
        let job = |s: &str, t: &u64| WaitJob { scope: s.into(), job: t.to_string(), since: *t, ..Default::default() };
        v.iter().map(|(s, t)| (s.to_string(), t.iter().map(|t| job(s, t)).collect())).collect()
    }

    fn started(a: &[Action]) -> Vec<&str> {
        a.iter().filter_map(|a| if let Action::Spawn { scope } = a { Some(scope.as_str()) } else { None }).collect()
    }

    fn spawns(a: &[Action]) -> usize {
        a.iter().filter(|a| matches!(a, Action::Spawn { .. })).count()
    }

    #[test]
    fn starts_runners_for_waiting_jobs_up_to_the_maximum() {
        let a = plan(&cfg(3), &[], &q(&[("o/a", 5)]), &HashSet::new());
        assert_eq!(spawns(&a), 3);
        let busy = [cont("r1", "o/a", true, Some((true, true)), None, 100)];
        assert_eq!(spawns(&plan(&cfg(3), &busy, &q(&[("o/a", 5)]), &HashSet::new())), 2);
    }

    #[test]
    fn the_maximum_is_shared_by_all_scopes() {
        let a = plan(&cfg(2), &[], &q(&[("o/a", 1), ("org", 5)]), &HashSet::new());
        assert_eq!(a, vec![Action::Spawn { scope: "o/a".into() }, Action::Spawn { scope: "org".into() }]);
    }

    #[test]
    fn the_global_maximum_is_a_hard_cap_over_all_scopes() {
        let scopes: Vec<Scope> = ["o/a", "o/b", "o/c", "org"].iter().map(|s| parse_scope(s)).collect();
        let own = ScopeSettings { max_runners: Some(10), ..Default::default() };
        let c = Config { scopes: scopes.clone(), scope_settings: [("o/a".to_string(), own)].into(), ..cfg(4) };
        let many = q(&[("o/a", 9), ("o/b", 9), ("o/c", 9), ("org", 9)]);
        assert_eq!(spawns(&plan(&c, &[], &many, &HashSet::new())), 4);
        // whatever the running ones do and wherever they belong, also to a scope that is not chosen any more
        let all = [
            cont("1", "o/b", true, Some((true, true)), None, 100),
            cont("2", "org", true, None, None, 10),
            cont("3", "gone/x", true, Some((true, true)), None, 100),
        ];
        for n in 0..=3 {
            assert_eq!(spawns(&plan(&c, &all[..n], &many, &HashSet::new())), 4 - n);
        }
        // more than allowed (the maximum was lowered): nothing new, nobody is killed
        assert!(plan(&Config { max_runners: 2, ..c }, &all, &many, &HashSet::new()).is_empty());
    }

    #[test]
    fn the_longest_waiting_job_gets_the_next_place() {
        let queue = aged(&[("o/a", &[300, 100, 500]), ("org", &[200, 400])]);
        assert_eq!(started(&plan(&cfg(1), &[], &queue, &HashSet::new())), ["o/a"]);
        assert_eq!(started(&plan(&cfg(4), &[], &queue, &HashSet::new())), ["o/a", "org", "o/a", "org"]);
        // not in config order
        let queue = aged(&[("o/a", &[300]), ("org", &[200])]);
        assert_eq!(started(&plan(&cfg(1), &[], &queue, &HashSet::new())), ["org"]);
        // a scope at its own maximum lets the others pass
        let c = with(2, "org", ScopeSettings { max_runners: Some(1), ..Default::default() });
        let queue = aged(&[("o/a", &[300]), ("org", &[100, 200])]);
        assert_eq!(started(&plan(&c, &[], &queue, &HashSet::new())), ["org", "o/a"]);
    }

    #[test]
    fn the_waiting_list_is_first_in_first_out_over_all_scopes() {
        let queue = aged(&[("o/a", &[300, 100, 500]), ("org", &[200, 400]), ("other", &[1])]);
        let list = |supply: &dyn Fn(&str) -> usize| waiting_list(&cfg(1), &queue, supply).iter().map(|j| j.since).collect::<Vec<_>>();
        assert_eq!(list(&|_| 0), [100, 200, 300, 400, 500]);
        assert_eq!(list(&|s| if s == "o/a" { 1 } else { 0 }), [200, 300, 400, 500]);
        assert_eq!(list(&|s| if s == "o/a" { 9 } else { 1 }), [400]);
        assert_eq!(
            serde_json::to_value(WaitJob { scope: "o/a".into(), repo: "o/a".into(), job: "build".into(), url: "u".into(), since: 7 }).unwrap(),
            json!({ "scope": "o/a", "repo": "o/a", "job": "build", "url": "u", "since": 7 })
        );
    }

    #[test]
    fn ended_containers_stay_visible_without_taking_a_place() {
        let ended = |exit, secs| Cont { exit, exited_for: Some(Duration::from_secs(secs)), ..cont("x", "o/a", false, None, None, 5) };
        let gone = |exit, secs| !plan(&cfg(3), &[ended(exit, secs)], &q(&[]), &HashSet::new()).is_empty();
        assert_eq!((ended(Some(0), 0).state(), ended(None, 0).state(), ended(Some(1), 0).state()), ("done", "done", "error"));
        assert_eq!((gone(Some(0), 19), gone(Some(0), 20)), (false, true));
        assert_eq!((gone(Some(1), 179), gone(Some(1), 180)), (false, true));
        assert_eq!(started(&plan(&cfg(1), &[ended(Some(1), 5)], &q(&[("o/a", 2)]), &HashSet::new())), ["o/a"]);
    }

    #[test]
    fn removals_are_classified() {
        assert_eq!(outcome(FINISHED, Some(0)), Outcome::Finished);
        assert_eq!(outcome(FINISHED, None), Outcome::Finished);
        assert_eq!(outcome(FINISHED, Some(137)), Outcome::Error);
        assert_eq!(outcome(IDLE, None), Outcome::Idle);
        assert_eq!(outcome(NEVER_REGISTERED, None), Outcome::NeverRegistered);
        assert_eq!(outcome(REGISTRATION_LOST, None), Outcome::Error);
        assert_eq!(outcome(BY_HAND, None), Outcome::Manual);
        // known to GitHub once: it may just be shutting down after its job
        let c = |secs| Cont { registered: true, unregistered_for: Duration::from_secs(secs), ..cont("l", "o/a", true, None, None, 9999) };
        assert!(plan(&cfg(3), &[c(10)], &q(&[]), &HashSet::new()).is_empty());
        assert_eq!(plan(&cfg(3), &[c(181)], &q(&[]), &HashSet::new()), vec![Action::Remove { name: "l".into(), reason: REGISTRATION_LOST }]);
    }

    #[test]
    fn reads_docker_lists_and_stats() {
        let v = parse_ps(
            "rm-a|running|o/a|2026-12-29 11:00:00 +0100 CET|Up 3 minutes\nrm-b|exited|o/a|2026-12-29 10:00:00 +0000 UTC|Exited (137) 2 seconds ago\nrm-c|exited|org\nrm-d|removing|org||\nrm-e|dead|org||Dead\n",
        );
        let f = |name: &str, running, scope: &str, created, exit| Found { name: name.into(), running, scope: scope.into(), profile: "base".into(), created, exit };
        assert_eq!(
            v,
            [f("rm-a", true, "o/a", Some(1798538400), None), f("rm-b", false, "o/a", Some(1798538400), Some(137)), f("rm-c", false, "org", None, None), f("rm-e", false, "org", None, Some(-1))]
        );
        let v = parse_ps("rm-a|exited|o/a|2026-12-29 10:00:00 +0000 UTC|Exited (0) 2 seconds ago|node\n");
        assert_eq!((v[0].profile.as_str(), v[0].exit), ("node", Some(0)));
        let s = parse_stats(
            "{\"Name\":\"a\",\"CPUPerc\":\"12.34%\",\"MemUsage\":\"1.5GiB / 7.6GiB\"}\nnoise\n{\"Name\":\"b\",\"CPUPerc\":\"--\",\"MemUsage\":\"-- / --\"}\n",
        );
        assert_eq!(s["a"], (Some(12.3), Some(1536.0)));
        assert_eq!(s["b"], (None, None));
        assert_eq!(mebibytes("512KiB"), Some(0.5));
        assert_eq!(mebibytes("0B"), Some(0.0));
    }

    #[test]
    fn output_is_merged_by_time_and_capped() {
        let out = "2026-12-29T10:00:00.000000001Z a\n2026-12-29T10:00:03.000000000Z d\n  more of d";
        let err = "2026-12-29T10:00:00.500000000Z b\n2026-12-29T10:00:02.000000000Z c\n";
        let m: Vec<String> = merge_output(out, err).lines().map(|l| l.rsplit("Z ").next().unwrap().to_string()).collect();
        assert_eq!(m, ["a", "b", "c", "d", "  more of d"]);
        assert_eq!(cap("ab\ncd\nef", 4), "ef");
        assert_eq!(cap("ab\ncd", 6), "ab\ncd");
        assert_eq!(cap("ää", 3), "ä");
    }

    #[test]
    fn jobs_from_github_and_from_the_log() {
        let jobs = json!({ "jobs": [
            { "name": "build (1)", "status": "in_progress", "runner_name": "rm-1", "html_url": "https://github.com/o/a/1", "labels": ["self-hosted"] },
            { "name": "other", "status": "in_progress", "runner_name": "GitHub Actions 2", "labels": ["ubuntu-latest"] },
            { "name": "build (2)", "status": "queued", "runner_name": null, "html_url": "https://github.com/o/a/2", "created_at": "2026-12-29T10:00:00Z", "labels": ["self-hosted", "linux"] },
            { "name": "build (3)", "status": "queued", "html_url": "https://github.com/o/a/3", "labels": ["self-hosted"] },
            { "name": "gpu", "status": "queued", "labels": ["self-hosted", "gpu"] },
        ] });
        let names: HashSet<String> = ["rm-1".to_string(), "rm-2".to_string()].into();
        assert_eq!(jobs_of("o/a", &jobs, &names), [("rm-1".to_string(), Job { name: "build (1)".into(), repo: "o/a".into(), url: "https://github.com/o/a/1".into() })]);
        let w = queued_jobs("o", "o/a", &json!({ "created_at": "2026-12-29T09:00:00Z" }), &jobs, &cfg(1).served_labels("o/a"));
        assert_eq!(w.iter().map(|j| (j.job.as_str(), j.since)).collect::<Vec<_>>(), [("build (2)", 1798538400), ("build (3)", 1798534800)]);
        let log = "x Z 2026-12-29 10:00:00Z: Listening for Jobs\nx 2026-12-29 10:00:01Z: Running job: build it\nend";
        let j = job_from_log("o/a", log).unwrap();
        assert_eq!((j.name.as_str(), j.repo.as_str(), j.url.as_str()), ("build it", "o/a", "https://github.com/o/a/actions"));
        assert_eq!(job_from_log("org", log), None);
        assert_eq!(job_from_log("o/a", "nothing"), None);
    }

    #[test]
    fn starting_and_idle_runners_count_as_supply() {
        let c = [cont("s", "o/a", true, None, None, 10), cont("i", "o/a", true, Some((true, false)), Some(5), 50)];
        assert_eq!(spawns(&plan(&cfg(5), &c, &q(&[("o/a", 2)]), &HashSet::new())), 0);
        assert_eq!(spawns(&plan(&cfg(5), &c, &q(&[("o/a", 3)]), &HashSet::new())), 1);
    }

    #[test]
    fn idle_runners_go_after_the_timeout_and_only_without_a_queue() {
        let c = [cont("i", "o/a", true, Some((true, false)), Some(61), 200)];
        assert_eq!(plan(&cfg(3), &c, &q(&[("o/a", 0)]), &HashSet::new()), vec![Action::Remove { name: "i".into(), reason: "Leerlauf / idle" }]);
        assert!(plan(&cfg(3), &c, &q(&[("o/a", 1)]), &HashSet::new()).is_empty());
        let young = [cont("i", "o/a", true, Some((true, false)), Some(59), 200)];
        assert!(plan(&cfg(3), &young, &q(&[]), &HashSet::new()).is_empty());
    }

    #[test]
    fn busy_runners_are_never_removed() {
        let c = [cont("b", "o/a", true, Some((true, true)), None, 9999)];
        assert!(plan(&cfg(3), &c, &q(&[]), &HashSet::new()).is_empty());
    }

    #[test]
    fn exited_and_never_registered_containers_are_removed() {
        let c = [cont("x", "o/a", false, None, None, 5), cont("n", "o/a", true, None, None, 181), cont("w", "o/a", true, None, None, 30)];
        let a = plan(&cfg(3), &c, &q(&[]), &HashSet::new());
        assert_eq!(a.len(), 2);
    }

    #[test]
    fn paused_starts_nothing_and_unreadable_scopes_are_left_alone() {
        let mut p = cfg(3);
        p.paused = true;
        assert!(plan(&p, &[], &q(&[("o/a", 4)]), &HashSet::new()).is_empty());
        let failed: HashSet<String> = ["o/a".to_string()].into();
        let c = [cont("i", "o/a", true, Some((true, false)), Some(999), 999)];
        assert!(plan(&cfg(3), &c, &q(&[("o/a", 4)]), &failed).is_empty());
    }

    #[test]
    fn job_labels() {
        let served = cfg(1).served_labels("o/a");
        let l = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(job_matches(&l(&["self-hosted"]), &served));
        assert!(job_matches(&l(&["self-hosted", "Linux", "docker"]), &served));
        assert!(!job_matches(&l(&["self-hosted", "gpu"]), &served));
        assert!(!job_matches(&l(&["ubuntu-latest"]), &served));
    }

    fn with(max: u32, scope: &str, s: ScopeSettings) -> Config {
        Config { scope_settings: [(scope.to_string(), s)].into(), ..cfg(max) }
    }

    #[test]
    fn a_scope_has_its_own_maximum_below_the_global_one() {
        let c = with(4, "o/a", ScopeSettings { max_runners: Some(2), ..Default::default() });
        let count = |a: &[Action], s: &str| a.iter().filter(|a| matches!(a, Action::Spawn { scope } if scope == s)).count();
        // o/a stops at 2, org gets the rest of the global 4
        let a = plan(&c, &[], &q(&[("o/a", 5), ("org", 5)]), &HashSet::new());
        assert_eq!((count(&a, "o/a"), count(&a, "org")), (2, 2));
        // busy runners of the scope count, those of others do not
        let busy = [cont("b", "o/a", true, Some((true, true)), None, 100), cont("o", "org", true, Some((true, true)), None, 100)];
        assert_eq!(count(&plan(&c, &busy, &q(&[("o/a", 5)]), &HashSet::new()), "o/a"), 1);
        // the global maximum wins over a larger one
        let c = with(3, "o/a", ScopeSettings { max_runners: Some(10), ..Default::default() });
        assert_eq!(spawns(&plan(&c, &[], &q(&[("o/a", 9)]), &HashSet::new())), 3);
    }

    #[test]
    fn a_scope_has_its_own_idle_timeout() {
        let c = with(3, "o/a", ScopeSettings { idle_timeout_secs: Some(600), ..Default::default() });
        let idle = |n: &str, s: &str, secs| cont(n, s, true, Some((true, false)), Some(secs), 999);
        let a = plan(&c, &[idle("a", "o/a", 599), idle("b", "org", 61)], &q(&[]), &HashSet::new());
        assert_eq!(a, vec![Action::Remove { name: "b".into(), reason: "Leerlauf / idle" }]);
        assert_eq!(plan(&c, &[idle("a", "o/a", 600)], &q(&[]), &HashSet::new()).len(), 1);
    }

    #[test]
    fn a_disabled_scope_starts_nothing_and_drains() {
        let c = with(3, "o/a", ScopeSettings { enabled: false, ..Default::default() });
        assert_eq!(plan(&c, &[], &q(&[("o/a", 2), ("org", 1)]), &HashSet::new()), vec![Action::Spawn { scope: "org".into() }]);
        let run = |state, idle| plan(&c, &[cont("r", "o/a", true, Some(state), idle, 999)], &q(&[("o/a", 2)]), &HashSet::new());
        assert_eq!(run((true, false), Some(61)).len(), 1);
        assert!(run((true, false), Some(59)).is_empty());
        assert!(run((true, true), None).is_empty());
    }

    #[test]
    fn a_scope_has_its_own_labels_and_image() {
        let c = with(3, "o/a", ScopeSettings { labels: Some("GPU, big".into()), image: Some("me/r:1".into()), ..Default::default() });
        let job = |l: &str| ["self-hosted".to_string(), l.to_string()];
        assert!(job_matches(&job("gpu"), &c.served_labels("o/a")));
        assert!(!job_matches(&job("docker"), &c.served_labels("o/a")));
        assert!(job_matches(&job("docker"), &c.served_labels("org")));
        assert!(!job_matches(&job("gpu"), &c.served_labels("org")));
        assert_eq!(c.label_list("o/a"), ["GPU", "big"]);
        assert_eq!((c.image_for("o/a"), c.image_for("org")), ("me/r:1", Config::default().image.as_str()));
    }

    #[test]
    fn scope_settings_are_validated_and_optional() {
        let bad = |s: ScopeSettings| with(3, "o/a", s).validate().is_err();
        assert!(!bad(ScopeSettings { max_runners: Some(64), idle_timeout_secs: Some(30), labels: Some("".into()), ..Default::default() }));
        assert!(bad(ScopeSettings { max_runners: Some(0), ..Default::default() }));
        assert!(bad(ScopeSettings { idle_timeout_secs: Some(29), ..Default::default() }));
        assert!(bad(ScopeSettings { labels: Some("x;rm".into()), ..Default::default() }));
        assert!(bad(ScopeSettings { image: Some("".into()), ..Default::default() }));
        // a file from before, and a partial entry
        let old: Config = serde_json::from_str(r#"{"scopes":[{"kind":"repo","path":"o/a"}],"max_runners":5}"#).unwrap();
        assert_eq!((old.max_runners, old.scope_settings.len()), (5, 0));
        let mut c: Config = serde_json::from_str(r#"{"scopes":[{"kind":"repo","path":"o/a"}],"scope_settings":{"o/a":{"max_runners":1},"gone/x":{}}}"#).unwrap();
        assert_eq!(c.scope_settings["o/a"], ScopeSettings { max_runners: Some(1), ..Default::default() });
        c.drop_unknown_scopes();
        assert_eq!(c.scope_settings.keys().collect::<Vec<_>>(), ["o/a"]);
    }

    #[test]
    fn config_is_validated() {
        assert!(Config::default().validate().is_ok());
        assert!(Config { max_runners: 0, ..Config::default() }.validate().is_err());
        assert!(Config { max_runners: 65, ..Config::default() }.validate().is_err());
        assert!(Config { image: "a b".into(), ..Config::default() }.validate().is_err());
        assert!(Config { labels: "x;rm".into(), ..Config::default() }.validate().is_err());
        assert!(Config { scopes: vec![Scope::repo("a/b/c")], ..Config::default() }.validate().is_err());
        assert_eq!(parse_scope("a/b"), Scope::repo("a/b"));
        assert_eq!(parse_scope("acme"), Scope::org("acme"));
        assert_eq!(parse_scope("org:a/b"), Scope::org("a/b"));
    }

    #[test]
    fn jobs_wait_for_the_image_without_taking_a_place() {
        let unbuilt: HashSet<String> = ["o/a".to_string()].into();
        let queue = aged(&[("o/a", &[1, 2]), ("org", &[3])]);
        let a = super::plan(&cfg(1), &[], &queue, &HashSet::new(), &unbuilt);
        assert_eq!(a, [Action::Build { scope: "o/a".into() }, Action::Spawn { scope: "org".into() }]);
        // nothing waits, or no runner would start anyway: nothing to build
        assert!(super::plan(&cfg(1), &[], &q(&[]), &HashSet::new(), &unbuilt).is_empty());
        assert!(super::plan(&Config { paused: true, ..cfg(1) }, &[], &queue, &HashSet::new(), &unbuilt).is_empty());
        let off = with(1, "o/a", ScopeSettings { enabled: false, ..Default::default() });
        assert_eq!(super::plan(&off, &[], &queue, &HashSet::new(), &unbuilt), [Action::Spawn { scope: "org".into() }]);
    }

    #[test]
    fn a_scope_has_its_own_profile_and_cache() {
        let own = Profile { env: [("CARGO_HOME".to_string(), "/x".to_string())].into(), ..Default::default() };
        let c = |profile: &str, image: Option<&str>| Config {
            profiles: [("mine".to_string(), own.clone())].into(),
            ..with(3, "o/a", ScopeSettings { profile: Some(profile.into()), image: image.map(String::from), ..Default::default() })
        };
        assert!(c("mine", None).validate().is_ok() && c("node", None).validate().is_ok());
        assert!(c("gone", None).validate().is_err() && c("", None).validate().is_err());
        // no profile: the image as it is
        assert_eq!((cfg(3).profile_for("o/a"), cfg(3).recipe_for("o/a"), c("base", None).recipe_for("o/a")), ("base", None, None));
        assert_eq!(c("node", None).recipe_for("org"), None);
        // the target's own image makes its own variant of the profile
        let (usual, special) = (c("node", None), c("node", Some("me/r:1")));
        assert_ne!(usual.recipe_for("o/a"), special.recipe_for("o/a"));
        assert_eq!(special.recipes_of("node"), [special.recipe_for("o/a").unwrap()]);
        assert_eq!(cfg(3).recipes_of("node"), usual.recipes_of("node"));
        assert!(usual.recipes_of("base").is_empty() && usual.recipes_of("gone").is_empty());
        // the shared target folder only for Rust; a variable of the profile stays
        let has = |c: Config, k: &str| c.cache_env("o/a").iter().any(|(n, _)| *n == k);
        assert!(has(c("rust", None), "CARGO_TARGET_DIR") && !has(c("node", None), "CARGO_TARGET_DIR") && !has(cfg(3), "CARGO_TARGET_DIR"));
        assert!(has(cfg(3), "CARGO_HOME") && !has(c("mine", None), "CARGO_HOME") && has(c("mine", None), "PIP_CACHE_DIR"));

        // a copy of a Rust preset too
        let mut copy = c("mine", None);
        copy.profiles.get_mut("mine").unwrap().cargo_target = true;
        assert!(has(copy, "CARGO_TARGET_DIR"));

        let c = with(3, "o/a", ScopeSettings { cache_enabled: Some(false), cache_max_gb: Some(2), ..Default::default() });
        assert_eq!((c.cache_enabled_for("o/a"), c.cache_enabled_for("org")), (false, true));
        assert_eq!((c.cache_limit_mb("o/a"), c.cache_limit_mb("org")), (2048, 10240));
        assert!(with(3, "o/a", ScopeSettings { cache_max_gb: Some(0), ..Default::default() }).validate().is_err());
    }

    #[test]
    fn a_config_from_before_profiles_still_loads() {
        let old = r#"{"scopes":[{"kind":"repo","path":"o/a"}],"image":"me/r:1","scope_settings":{"o/a":{"image":"me/own:1"}}}"#;
        let c: Config = serde_json::from_str(old).unwrap();
        assert!(c.validate().is_ok() && c.profiles.is_empty());
        assert_eq!(c.cache, CacheConfig::default());
        assert_eq!((c.image_for("o/a"), c.recipe_for("o/a")), ("me/own:1", None));
        // own profiles whose id is a preset's by now
        let c = parse_config(
            r#"{"scopes":[{"kind":"repo","path":"o/a"}],"profiles":{"go":{"apt":["jq"]},"go-custom":{}},"scope_settings":{"o/a":{"profile":"go"}}}"#,
        )
        .unwrap();
        assert_eq!((c.profile_for("o/a"), c.profiles["go-custom-2"].label.as_str()), ("go-custom-2", "go"));
        assert_eq!(c.profiles["go-custom-2"].apt, ["jq"]);
        assert!(c.profiles.len() == 2 && parse_config("{\"max_runners\":0}").is_none());
        // partial entries
        let c: Config = serde_json::from_str(r#"{"cache":{"max_gb":3},"profiles":{"x":{"apt":["jq"]}}}"#).unwrap();
        assert_eq!((c.cache.max_gb, c.cache.auto_clean, c.profiles["x"].apt.len()), (3, true, 1));
    }
}
