//! Server mode: runners as Docker containers, started when jobs wait and removed when idle.
//!
//! Every poll the loop reads the queued jobs of the watched repositories/organizations (through
//! `gh`), the managed containers (`docker`, found by their label) and the runners GitHub knows,
//! and `plan` turns that into "start N runners" / "remove this one". The labels a job asks for choose
//! the profile of its runner (`Routes`). Runners are ephemeral: a
//! container takes one job and exits; it stays visible for a moment, then it is removed and goes
//! into the history (history.rs). The registration token reaches the container through its
//! environment, never through a command line, a log or this module's state.

use crate::gh::{self, Scope};
use crate::gh_login;
use crate::history::{self, store, Entry, Job, Outcome};
use crate::profiles::{self, Profile, Recipe};
use crate::caches::{self, CacheConfig};
use crate::load::{self, AutoMax};
use crate::tunnel::{self, WebhookConfig};
use crate::{hook, joblog, redact, sys, watch, work};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Label on every container this module starts; the loop touches nothing else.
const LABEL: &str = "runner-manager=1";
const LABEL_SCOPE: &str = "runner-manager.scope";
const LABEL_PROFILE: &str = "runner-manager.profile";
/// What the container was started with (`Config::setup_of`): another value today = it is out of date.
const LABEL_SETUP: &str = "runner-manager.setup";
/// The runner's place in its target's cache (`caches::env`).
const LABEL_SLOT: &str = "runner-manager.slot";
/// The labels every GitHub runner may have by itself.
const BUILT_IN_LABELS: [&str; 8] = ["self-hosted", "linux", "windows", "macos", "x64", "x86", "arm64", "arm"];
const MAX_ATTACHED: usize = 20;
/// A container that has not registered with GitHub after this long is broken.
const REGISTER_GRACE: Duration = Duration::from_secs(180);
/// A runner that had a job this recently is left alone, whatever is said about it now.
const BUSY_HOLD: Duration = Duration::from_secs(120);
/// Between taking a runner off GitHub's list and the last look for a job that came just before.
const LAST_JOB: Duration = Duration::from_secs(2);
/// The most time for one `docker rm`: on a NAS a big container takes a while. And the pauses between tries.
const RM_LIMIT: Duration = Duration::from_secs(120);
const RM_PAUSES: [u64; 3] = [0, 3, 10];
/// The pauses before a removed container's runner is taken off GitHub's list: it refuses until it notices
/// that the job is lost.
const FORGET_PAUSES: [u64; 6] = [0, 5, 30, 120, 600, 1800];
/// After a removal that did not work: until the next try, doubled each time.
const REMOVE_AGAIN: (u64, u64) = (15, 300);
/// docker's answers to small questions.
const ASK_LIMIT: Duration = Duration::from_secs(20);
/// Whether a repository is public is asked again after this time: known, and not.
const VISIBILITY: (Duration, Duration) = (Duration::from_secs(3600), Duration::from_secs(300));
/// A container whose processes cannot be seen for this long is reported.
const BLIND: Duration = Duration::from_secs(60);
const MAX_RUNNERS_CEILING: u32 = 64;
/// How long an ended container stays visible: without an error, and with one.
const DONE_LINGER: Duration = Duration::from_secs(20);
const ERROR_LINGER: Duration = Duration::from_secs(180);
/// The most GitHub calls per look for runs in progress (open jobs there, and who runs what).
const PROGRESS_CALLS: u32 = 20;
/// A repository without a sign of work is looked at this often for runs in progress.
const PROGRESS_REST: Duration = Duration::from_secs(60);
/// And over time: so many at once, and then one per so many seconds.
const PROGRESS_BUDGET: (f64, f64) = (60.0, 2.4);
/// The jobs of a queued run are asked for again after this time, even if nothing seems to have changed there.
const RUN_FRESH: Duration = Duration::from_secs(300);
/// The most runs per look and repository whose jobs are not known yet.
const NEW_RUNS: usize = 30;
/// A runner that GitHub calls offline for this long, without a job, takes none any more.
const OFFLINE_GRACE: Duration = Duration::from_secs(300);
/// A runner without a job that ends within so many seconds did not come up.
const START_TIME: u64 = 900;
/// A job is asked for its last output when it has run for so long.
const QUIET_FROM: Duration = Duration::from_secs(120);
/// `docker run` of an image that is here, and of one that has to be pulled first.
const RUN_LIMITS: (Duration, Duration) = (Duration::from_secs(120), Duration::from_secs(1800));
/// Idle for so long: it did come up.
const SETTLED: Duration = Duration::from_secs(60);
/// Seconds the failure of a profile's runners is shown after the last one.
const FAILING_SHOWN: u64 = 1800;
/// Of the output of a runner that did not come up.
const LAST_LINES: usize = 20;
/// A job that waits this long next to an idle runner for it: GitHub does not want to give it to that one.
const NOT_TAKEN: Duration = Duration::from_secs(180);
/// Finding a busy runner's job in an organization: tries per runner and the time between them.
const JOB_TRIES: u32 = 5;
const JOB_RETRY: Duration = Duration::from_secs(60);
/// Log lines kept of a removed container, and the most text one log answer holds.
const SAVED_LINES: usize = 400;
const MAX_LOG_BYTES: usize = 1_000_000;

/// A profile of a scope, and the runner label that asks for it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Attached {
    pub id: String,
    pub label: String,
}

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
    /// The default: for the jobs that ask for no profile by its label.
    pub profile: Option<String>,
    /// The profiles jobs can ask for by a label. The default needs no entry: without one its label is its
    /// id ("base": none).
    pub profiles: Vec<Attached>,
    pub cache_max_gb: Option<u64>,
    pub cache_enabled: Option<bool>,
    /// `Config::mount_docker_sock` for this scope only.
    pub mount_docker_sock: Option<bool>,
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
            profiles: Vec::new(),
            cache_max_gb: None,
            cache_enabled: None,
            mount_docker_sock: None,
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
    /// Instead of that number: as many as the host can carry (load.rs).
    pub auto_max: AutoMax,
    /// An idle runner is removed after this many seconds without a job.
    pub idle_timeout_secs: u64,
    /// Seconds between two looks at GitHub and Docker.
    pub poll_secs: u64,
    /// No new runners while paused (idle ones are still removed).
    pub paused: bool,
    /// Gives the runners the host's Docker socket so jobs can build images. That is root on the
    /// host for everyone who can push a workflow: only for repositories you trust. The default for
    /// `ScopeSettings::mount_docker_sock`.
    pub mount_docker_sock: bool,
    /// Differences per scope, by scope path. The fields above are the defaults.
    pub scope_settings: BTreeMap<String, ScopeSettings>,
    /// Own runner profiles by id, next to the built-in ones (profiles.rs).
    pub profiles: BTreeMap<String, Profile>,
    /// The cache volumes of the targets (caches.rs).
    pub cache: CacheConfig,
    /// GitHub tells us about waiting jobs (tunnel.rs).
    pub webhook: WebhookConfig,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            scopes: Vec::new(),
            watch_repos: Vec::new(),
            image: "myoung34/github-runner:latest".into(),
            labels: "docker".into(),
            max_runners: 3,
            auto_max: AutoMax::default(),
            idle_timeout_secs: 300,
            poll_secs: 30,
            paused: false,
            mount_docker_sock: false,
            scope_settings: BTreeMap::new(),
            profiles: BTreeMap::new(),
            cache: CacheConfig::default(),
            webhook: WebhookConfig::default(),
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
        check_max_runners(self.auto_max.min).and(check_max_runners(self.auto_max.max)).map_err(|e| format!("Auto: {e}"))?;
        if self.auto_max.min > self.auto_max.max {
            return Err("Auto: Minimum über der Obergrenze / minimum above the ceiling".into());
        }
        check_idle_timeout(self.idle_timeout_secs)?;
        for (path, s) in &self.scope_settings {
            s.validate().map_err(|e| format!("{path}: {e}"))?;
            for p in s.profile.iter().chain(s.profiles.iter().map(|a| &a.id)) {
                if profiles::preset(p).is_none() && !self.profiles.contains_key(p) {
                    return Err(format!("{path}: unbekanntes Profil / unknown profile: {p:?}"));
                }
            }
            self.check_attached(path, &s.profiles).map_err(|e| format!("{path}: {e}"))?;
        }
        profiles::validate(&self.profiles)?;
        self.cache.validate()?;
        self.webhook.validate()?;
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

    pub(crate) fn enabled_for(&self, scope: &str) -> bool {
        self.scope_settings.get(scope).is_none_or(|s| s.enabled)
    }

    fn max_runners_for(&self, scope: &str) -> u32 {
        self.scope_settings.get(scope).and_then(|s| s.max_runners).unwrap_or(self.max_runners)
    }

    fn idle_timeout_for(&self, scope: &str) -> Duration {
        Duration::from_secs(self.scope_settings.get(scope).and_then(|s| s.idle_timeout_secs).unwrap_or(self.idle_timeout_secs))
    }

    fn docker_sock_for(&self, scope: &str) -> bool {
        self.scope_settings.get(scope).and_then(|s| s.mount_docker_sock).unwrap_or(self.mount_docker_sock)
    }

    /// Every profile label must lead to exactly one profile, and no runner may have it by another way.
    fn check_attached(&self, scope: &str, list: &[Attached]) -> Result<(), String> {
        if list.len() > MAX_ATTACHED {
            return Err(format!("profiles: max. {MAX_ATTACHED}"));
        }
        let general: Vec<String> = self.label_list(scope).iter().map(|l| l.to_lowercase()).collect();
        let (mut ids, mut labels) = (HashSet::new(), HashSet::new());
        for a in list {
            let l = a.label.to_lowercase();
            if l.is_empty() || l.len() > 100 || !safe_chars(&l, "._-") {
                return Err(format!("Profil {}: ungültiges Label / invalid label: {:?}", a.id, a.label));
            }
            if BUILT_IN_LABELS.contains(&l.as_str()) || general.contains(&l) {
                return Err(format!("Label {l}: das haben schon alle Runner dieses Ziels / all runners of this target have it already"));
            }
            if !ids.insert(&a.id) {
                return Err(format!("Profil doppelt / profile listed twice: {}", a.id));
            }
            if !labels.insert(l) {
                return Err(format!("Label doppelt / label used twice: {}", a.label));
            }
        }
        // the default without an entry has its id as label
        match self.attached(scope).first() {
            Some((id, Some(l))) if !ids.contains(id) && labels.contains(&l.to_lowercase()) => Err(format!("Label doppelt / label used twice: {l}")),
            _ => Ok(()),
        }
    }

    /// The profiles of a scope with their labels, the default first.
    fn attached(&self, scope: &str) -> Vec<(String, Option<String>)> {
        let default = self.profile_for(scope);
        let list = self.scope_settings.get(scope).map_or(&[][..], |s| &s.profiles);
        let label = list.iter().find(|a| a.id == default).map(|a| a.label.clone()).or_else(|| {
            // the general labels win: every runner of the scope has those
            let taken = |l: &str| BUILT_IN_LABELS.contains(&l) || self.label_list(scope).iter().any(|g| g.eq_ignore_ascii_case(l));
            (default != profiles::BASE && !taken(default)).then(|| default.to_string())
        });
        let others = list.iter().filter(|a| a.id != default).map(|a| (a.id.clone(), Some(a.label.clone())));
        std::iter::once((default.to_string(), label)).chain(others).collect()
    }

    /// The labels a runner of this scope and profile is registered with (without the ones it always has).
    /// Only its own profile's: GitHub gives a job to any runner that has all labels the job asks for.
    fn runner_labels(&self, scope: &str, profile: &str) -> Vec<String> {
        let own = self.attached(scope).into_iter().find(|(id, _)| id == profile).and_then(|(_, l)| l);
        self.label_list(scope).into_iter().chain(own).collect()
    }

    fn image_of(&self, scope: &str, profile: &str) -> String {
        self.recipe_for(scope, profile).map_or_else(|| self.image_for(scope).to_string(), |r| r.image())
    }

    /// Everything that decides how a runner is started, as a short checksum. `None` = this scope starts no
    /// runners with this profile (any more).
    fn setup_of(&self, scope: &str, profile: &str) -> Option<String> {
        if !self.scopes.iter().any(|s| s.path == scope) || !self.attached(scope).iter().any(|(id, _)| id == profile) {
            return None;
        }
        let (image, labels) = (self.image_of(scope, profile), self.runner_labels(scope, profile).join(","));
        // with the host's Docker there is more to it: the network and the work folder (`spawn`)
        let docker = if self.docker_sock_for(scope) { format!("host {}", work::root().unwrap_or(std::path::Path::new("")).display()) } else { String::new() };
        // runners of a version with other folders in the cache go, too: they would share what must not be shared
        let cache = if self.cache_enabled_for(scope) { caches::LAYOUT } else { 0 };
        let all = format!("{image}\n{labels}\n{docker}\n{cache}");
        Some(Sha256::digest(all).iter().take(6).map(|b| format!("{b:02x}")).collect())
    }

    fn image_for(&self, scope: &str) -> &str {
        self.scope_settings.get(scope).and_then(|s| s.image.as_deref()).unwrap_or(&self.image)
    }

    /// The default profile.
    fn profile_for(&self, scope: &str) -> &str {
        self.scope_settings.get(scope).and_then(|s| s.profile.as_deref()).unwrap_or(profiles::BASE)
    }

    /// How the image of this scope's runners with this profile is built; `None` = `image_for` as it is.
    fn recipe_for(&self, scope: &str, profile: &str) -> Option<Recipe> {
        let own = self.scope_settings.get(scope).and_then(|s| s.image.as_deref());
        Recipe::new(&self.profiles, profile, own, &self.image)
    }

    /// The images a profile needs: one per base image of the scopes that use it, or the usual one.
    pub fn recipes_of(&self, id: &str) -> Vec<Recipe> {
        let mut v: Vec<Recipe> = Vec::new();
        let uses = |scope: &str| self.attached(scope).iter().any(|(i, _)| i == id);
        for r in self.scopes.iter().filter(|s| uses(&s.path)).filter_map(|s| self.recipe_for(&s.path, id)) {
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

    /// The variables that lead the tools of a profile's jobs to the cache; a variable set by an own profile wins.
    fn cache_env(&self, profile: &str, slot: u32) -> Vec<(&'static str, String)> {
        let env = caches::env(profiles::cargo_target(&self.profiles, profile), slot);
        env.into_iter().filter(|(k, _)| !profiles::sets(&self.profiles, profile, k)).collect()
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
            let scopes = self.scope_settings.values_mut().flat_map(|s| s.profile.iter_mut().chain(s.profiles.iter_mut().map(|a| &mut a.id)));
            let includes = self.profiles.values_mut().flat_map(|p| &mut p.includes);
            scopes.chain(includes).filter(|i| **i == id).for_each(|i| i.clone_from(&new));
            self.profiles.insert(new, p);
        }
    }

    /// The general runner labels of a scope, for all its profiles.
    fn label_list(&self, scope: &str) -> Vec<String> {
        let labels = self.scope_settings.get(scope).and_then(|s| s.labels.as_deref()).unwrap_or(&self.labels);
        labels.split(',').map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
    }

    /// Which jobs of this scope are ours, and for which profile.
    fn routes(&self, scope: &str) -> Routes {
        let arch = if std::env::consts::ARCH == "aarch64" { "arm64" } else { "x64" };
        let mut general: HashSet<String> = ["self-hosted", "linux", arch].iter().map(|s| s.to_string()).collect();
        general.extend(self.label_list(scope).into_iter().map(|l| l.to_lowercase()));
        Routes {
            general,
            by_label: self.attached(scope).into_iter().filter_map(|(id, l)| Some((l?.to_lowercase(), id))).collect(),
            default: self.profile_for(scope).to_string(),
            known: profiles::PRESETS.iter().map(|p| p.id.to_string()).chain(self.profiles.keys().cloned()).collect(),
        }
    }

    /// RM_MAX_RUNNERS: a number or "auto".
    fn set_max(&mut self, v: &str) {
        self.auto_max.enabled = v.eq_ignore_ascii_case("auto");
        self.max_runners = v.parse().unwrap_or(self.max_runners);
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
        if let Some(v) = env("RM_MAX_RUNNERS") {
            c.set_max(&v);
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
    tunnel::check();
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
    tunnel::check();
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

/// Whether a job runs in a container, by its processes: the runner has one of its own per job.
/// GitHub's word alone is not enough, it comes late and may be missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Work {
    Yes,
    No,
    /// Could not be seen. Counts as a possible job.
    Unknown,
}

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
    pub work: Work,
    /// How long ago GitHub or its processes last told of a job.
    pub busy_ago: Option<Duration>,
    /// Whether GitHub ever knew it, and how long its lists, read without an error, have been without it.
    pub registered: bool,
    pub unregistered_for: Duration,
    /// How long it has been idle (registered, online, no job).
    pub idle_for: Option<Duration>,
    /// How long GitHub has called it offline and without a job.
    pub offline_for: Option<Duration>,
    pub profile: String,
    /// Started for settings that are not the ones of today.
    pub stale: bool,
    /// Its removal is under way.
    pub leaving: bool,
    /// Its last removal did not work: not again yet.
    pub held: bool,
}

impl Cont {
    fn state(&self) -> &'static str {
        match self.gh {
            _ if !self.running && failed_exit(self.exit) => "error",
            _ if !self.running => "done",
            _ if self.leaving => "removing",
            _ if self.work == Work::Yes => "busy",
            Some((_, true)) => "busy",
            Some((true, false)) => "idle",
            _ => "starting",
        }
    }

    /// May have a job: GitHub or the container's processes say so, did so a moment ago, or cannot be asked.
    /// No automatic removal of any kind gets past this.
    fn may_work(&self) -> bool {
        self.work != Work::No || matches!(self.gh, Some((_, true))) || self.busy_ago.is_some_and(|d| d < BUSY_HOLD)
    }

    /// Certainly without a job and ready for one: only when GitHub and the container say so. One GitHub does
    /// not list may be starting, or finishing a job (an ephemeral runner is taken off the list then).
    fn free(&self) -> bool {
        self.running && self.gh == Some((true, false)) && !self.may_work()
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
const OFFLINE: &str = "bei GitHub offline / offline at GitHub";
const IDLE: &str = "Leerlauf / idle";
const STALE: &str = "Einstellungen geändert / settings changed";
const REPLACED: &str = "macht Platz für ein anderes Profil / makes room for another profile";
const OVER: &str = "mehr als erlaubt / more than allowed";
const BY_HAND: &str = "von Hand / by hand";

/// What the history says about a removal.
fn outcome(reason: &str, exit: Option<i32>) -> Outcome {
    match reason {
        IDLE | STALE | REPLACED | OVER => Outcome::Idle,
        NEVER_REGISTERED => Outcome::NeverRegistered,
        BY_HAND => Outcome::Manual,
        REGISTRATION_LOST | OFFLINE => Outcome::Error,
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
    /// The name of its workflow, "" = unknown.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub workflow: String,
    pub url: String,
    pub since: u64,
    /// The profile it gets; "" = it asks for one this scope does not have.
    pub profile: String,
    /// What it asks for.
    #[serde(skip)]
    pub labels: Vec<String>,
}

/// The queued jobs per scope path.
pub type Queue = BTreeMap<String, Vec<WaitJob>>;

/// A scope path and one of its profiles.
type Place = (String, String);

/// Which jobs of a scope are ours, and which profile they get. All labels in lower case, as GitHub's have
/// no case.
#[derive(Debug, Clone, Default, PartialEq)]
struct Routes {
    /// What all our runners there have.
    general: HashSet<String>,
    /// Profile by label.
    by_label: BTreeMap<String, String>,
    default: String,
    /// The ids of all profiles there are, used here or not.
    known: HashSet<String>,
}

impl Routes {
    /// The profile for a job with these labels; `None` = not one of ours. `Some("")` = it means our runners,
    /// but no profile here has all it asks for.
    fn profile(&self, job: &[String]) -> Option<&str> {
        let labels: Vec<String> = job.iter().map(|l| l.to_lowercase()).collect();
        if !labels.iter().any(|l| l == "self-hosted") {
            // GitHub gives a job to any runner with all its labels, "self-hosted" or not
            let ours = !labels.is_empty() && labels.iter().all(|l| self.general.contains(l) || self.by_label.contains_key(l));
            if !ours {
                return None;
            }
        }
        let mut wanted: Option<&str> = None;
        for l in labels.iter().filter(|l| !self.general.contains(*l)) {
            let id = match self.by_label.get(l) {
                Some(id) => id.as_str(),
                None if self.known.contains(l) => "",
                // somebody else's runner
                None => return None,
            };
            // two profiles: no runner has both labels
            wanted = Some(if wanted.is_none_or(|w| w == id) { id } else { "" });
        }
        Some(wanted.unwrap_or(&self.default))
    }
}

/// The jobs without a runner over all scopes, oldest first. `supply` is the number of runners of a scope
/// and profile that will take a job (starting or idle); the oldest of the rest wait. Equal times: in config
/// order.
fn waiting_list(cfg: &Config, queued: &Queue, supply: impl Fn(&str, &str) -> usize) -> Vec<WaitJob> {
    let mut all: Vec<WaitJob> = Vec::new();
    for s in &cfg.scopes {
        let mut jobs: Vec<&WaitJob> = queued.get(&s.path).into_iter().flatten().collect();
        jobs.sort_by_key(|j| j.since);
        let mut left: HashMap<&str, usize> = HashMap::new();
        for j in jobs {
            let n = left.entry(&j.profile).or_insert_with(|| supply(&s.path, &j.profile));
            if *n > 0 {
                *n -= 1;
            } else {
                all.push(j.clone());
            }
        }
    }
    all.sort_by_key(|j| j.since);
    all
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Remove { name: String, reason: &'static str },
    Spawn { scope: String, profile: String },
    /// A job waits, but the image of its profile has to be built first.
    Build { scope: String, profile: String },
}

/// What to do now. `queued` are the waiting jobs per scope path; scopes in `failed` could not be
/// read this time: their runners stay as they are and they get no new ones. The images of `unbuilt`
/// are not ready yet: their jobs wait without taking a place. Free places go to the jobs that wait
/// longest, whatever their scope and profile. When there is none, a runner that is idle and has no job
/// to wait for makes room. One that goes takes its place until it is gone, the next plan fills it.
pub fn plan(cfg: &Config, conts: &[Cont], queued: &Queue, failed: &HashSet<String>, unbuilt: &HashSet<Place>) -> Vec<Action> {
    let mut actions = Vec::new();
    let mut alive: Vec<&Cont> = Vec::new();
    // on their way out, with their place still taken
    let mut leaving: Vec<&Cont> = Vec::new();
    let jobs_for = |c: &Cont| queued.get(&c.scope).map_or(0, |q| q.iter().filter(|j| j.profile == c.profile).count());
    for c in conts {
        let mut remove = |reason| {
            actions.push(Action::Remove { name: c.name.clone(), reason });
            if c.running {
                leaving.push(c);
            }
        };
        if c.leaving {
            if c.running {
                leaving.push(c);
            }
        } else if !c.running {
            // stays visible for a moment, but takes no place
            if !c.held && c.exited_for.is_none_or(|d| d >= linger(c.exit)) {
                remove(FINISHED);
            }
        } else if failed.contains(&c.scope) || c.may_work() || c.held {
            alive.push(c);
        } else if c.gh.is_none() && c.unregistered_for > REGISTER_GRACE {
            remove(if c.registered { REGISTRATION_LOST } else { NEVER_REGISTERED });
        } else if c.offline_for.is_some_and(|d| d >= OFFLINE_GRACE) {
            // it would count as one that is starting, and its job would wait for ever
            remove(OFFLINE);
        } else if c.stale && c.free() {
            // whatever waits: it would take the job with the wrong image or labels
            remove(STALE);
        } else if (jobs_for(c) == 0 || !cfg.enabled_for(&c.scope)) && c.idle_for.is_some_and(|d| d >= cfg.idle_timeout_for(&c.scope)) {
            remove(IDLE);
        } else {
            alive.push(c);
        }
    }
    if cfg.paused {
        return actions;
    }
    // starting and idle runners will take a waiting job; busy ones will not, and stale ones must not
    let supply = |scope: &str, profile: &str| alive.iter().filter(|c| c.scope == scope && c.profile == profile && !c.stale && c.state() != "busy").count();
    let waiting = waiting_list(cfg, queued, supply);
    let taken = alive.len() + leaving.len();
    let mut room = (cfg.max_runners as usize).saturating_sub(taken);
    let mut here: HashMap<&str, usize> = HashMap::new();
    for c in alive.iter().chain(&leaving) {
        *here.entry(&c.scope).or_default() += 1;
    }
    // idle ones beyond the jobs of their profile, the longest idle last
    let mut spare: Vec<&Cont> = Vec::new();
    for c in alive.iter().filter(|c| c.idle_for.is_some() && c.free() && !c.held && !failed.contains(&c.scope)) {
        let same = spare.iter().filter(|o| o.scope == c.scope && o.profile == c.profile).count();
        if supply(&c.scope, &c.profile) > jobs_for(c) + same {
            spare.push(c);
        }
    }
    spare.sort_by_key(|c| c.idle_for);
    let over = taken.saturating_sub(cfg.max_runners as usize);
    // the maximum was lowered: idle ones go, those nobody waits for first; jobs run to their end
    let mut idle: Vec<&Cont> = alive.iter().copied().filter(|c| c.idle_for.is_some() && c.free() && !c.held && !failed.contains(&c.scope)).collect();
    idle.sort_by_key(|c| (spare.iter().any(|s| s.name == c.name), c.idle_for));
    for c in idle.iter().rev().take(alive.len().saturating_sub(cfg.max_runners as usize)) {
        actions.push(Action::Remove { name: c.name.clone(), reason: OVER });
        spare.retain(|s| s.name != c.name);
    }
    for j in &waiting {
        if failed.contains(&j.scope) || !cfg.enabled_for(&j.scope) {
            continue;
        }
        if unbuilt.contains(&(j.scope.clone(), j.profile.clone())) {
            let build = Action::Build { scope: j.scope.clone(), profile: j.profile.clone() };
            if !actions.contains(&build) {
                actions.push(build);
            }
            continue;
        }
        let max = cfg.max_runners_for(&j.scope) as usize;
        let n = here.get(j.scope.as_str()).copied().unwrap_or(0);
        if n >= max || room == 0 {
            // more runners than allowed (a maximum was lowered): one that goes makes no room yet
            if n > max || over > 0 {
                continue;
            }
            let fits = |c: &&Cont| n < max || c.scope == j.scope;
            if let Some(i) = leaving.iter().position(fits) {
                leaving.remove(i);
            } else if let Some(i) = spare.iter().rposition(fits) {
                actions.push(Action::Remove { name: spare.remove(i).name.clone(), reason: REPLACED });
            }
            continue;
        }
        actions.push(Action::Spawn { scope: j.scope.clone(), profile: j.profile.clone() });
        *here.entry(&j.scope).or_default() += 1;
        room -= 1;
    }
    actions
}

/// Whether jobs wait that would get a runner if more were allowed over all scopes: not those of a scope that
/// is off or at its own maximum, or whose image is not there. `here`: the scopes of the runners there are.
fn held_back(cfg: &Config, waiting: &[WaitJob], here: &[&str], unbuilt: &HashSet<Place>) -> bool {
    let own = |s: &str| cfg.scope_settings.get(s).and_then(|s| s.max_runners).unwrap_or(MAX_RUNNERS_CEILING) as usize;
    let could = |j: &&WaitJob| {
        cfg.enabled_for(&j.scope)
            && !unbuilt.contains(&(j.scope.clone(), j.profile.clone()))
            && here.iter().filter(|s| **s == j.scope).count() < own(&j.scope)
    };
    waiting.iter().filter(could).count() > (cfg.max_runners as usize).saturating_sub(here.len())
}

// ---- shared state ------------------------------------------------------------------------

#[derive(Clone, Serialize)]
pub struct RunnerView {
    pub name: String,
    pub scope: String,
    /// The profile it was started with.
    pub profile: String,
    /// "starting" | "idle" | "busy" | "removing" | "done" | "error"
    pub state: String,
    pub idle_secs: Option<u64>,
    pub age_secs: u64,
    /// Container start, unix seconds.
    pub started: u64,
    pub cpu_percent: Option<f64>,
    pub mem_mb: Option<f64>,
    pub job: Option<Job>,
    /// Busy: how long the job has written nothing.
    pub quiet_secs: Option<u64>,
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
    /// The removals under way, and the last ones that failed.
    leaving: HashMap<String, Leaving>,
    queued: BTreeMap<String, u32>,
    waiting: Vec<WaitJob>,
    events: VecDeque<Event>,
    docker_ok: bool,
    docker_detail: String,
    errors: BTreeMap<String, String>,
    /// Where the runners do not come up.
    failing: HashMap<Place, Failing>,
    /// Per target, where it is known.
    visibility: BTreeMap<String, Visibility>,
    last_tick: Option<u64>,
}

/// Whether strangers can reach the runners of a target: everybody can open a pull request in a public
/// repository, with a workflow of their own.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Visibility {
    pub public: bool,
    /// Which ones; for an organization of the ones watched.
    pub repos: Vec<String>,
}

/// `known`: whether a repository is public. `None` while nothing is known; one public repository is enough.
fn visibility(repos: &[String], known: impl Fn(&str) -> Option<bool>) -> Option<Visibility> {
    let public: Vec<String> = repos.iter().filter(|r| known(r) == Some(true)).cloned().collect();
    let sure = !public.is_empty() || (!repos.is_empty() && repos.iter().all(|r| known(r).is_some()));
    sure.then_some(Visibility { public: !public.is_empty(), repos: public })
}

/// The runners of a profile ended before they had a job. The next try waits, longer each time: every one costs
/// a registration at GitHub, and the reason is seldom gone a second later.
struct Failing {
    /// The settings they were started with: with others the count begins again.
    setup: String,
    times: u32,
    /// The exit code or the like, and the end of its output.
    what: String,
    end: String,
    /// Unix seconds.
    at: u64,
    next: Instant,
}

/// Seconds until the next try after so many failures in a row.
fn try_again_in(times: u32) -> u64 {
    (15 << times.saturating_sub(1).min(5)).min(300)
}

/// Notes that runners of a profile did not come up, one or several at once.
fn note_failure(place: Place, setup: &str, what: &str, end: String) {
    let mut s = shared();
    let old = s.failing.get(&place).filter(|f| f.setup == setup).map_or(0, |f| f.times);
    let times = old + 1;
    s.failing.insert(place, Failing { setup: setup.into(), times, what: what.into(), end, at: now(), next: Instant::now() + Duration::from_secs(try_again_in(times)) });
}

struct Leaving {
    /// Right now; else it failed, and docker's list says again what is there.
    active: bool,
    /// The user wants it, whatever runs there.
    hand: bool,
    tries: u32,
    next: Instant,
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

/// Looks because of an event: so many at once, and then one per so many seconds. Every look costs questions
/// at GitHub, and they are limited to 5000 an hour.
const EVENT_LOOKS: (f64, f64) = (10.0, 20.0);
static EVENT: AtomicBool = AtomicBool::new(false);

/// Next look as soon as `EVENT_LOOKS` allows it: GitHub told us about a job.
pub fn kick_for_event() {
    EVENT.store(true, Ordering::SeqCst);
}

/// So many at once (`rule.0`), and then one per `rule.1` seconds.
struct Budget {
    rule: (f64, f64),
    left: f64,
    at: Instant,
}

impl Budget {
    fn new(rule: (f64, f64)) -> Budget {
        Budget { rule, left: rule.0, at: Instant::now() }
    }

    fn take(&mut self, t: Instant) -> bool {
        self.left = (self.left + t.saturating_duration_since(self.at).as_secs_f64() / self.rule.1).min(self.rule.0);
        self.at = t;
        let ok = self.left >= 1.0;
        self.left -= if ok { 1.0 } else { 0.0 };
        ok
    }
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
    tunnel::wake();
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
    let (profiles, caches, webhook) = (profiles::snapshot(&cfg), caches::snapshot(&cfg, &running), tunnel::snapshot(&cfg));
    let s = shared();
    let broken = s.broken.iter().filter(|(t, _)| t.elapsed() < ERROR_LINGER).map(|(_, v)| v);
    let mut errors = s.errors.clone();
    if let Some(e) = watch::stuck() {
        errors.insert("Manager".into(), e);
    }
    json!({
        "config": s.cfg,
        "runners": s.runners.iter().chain(broken).collect::<Vec<_>>(),
        "queued": s.queued,
        "waiting": s.waiting,
        "events": s.events,
        "docker": { "ok": s.docker_ok, "detail": s.docker_detail },
        // why jobs with the host's Docker cannot mount their folders; "" = they can
        "work_error": work::root().err().unwrap_or(""),
        "errors": errors,
        "auto": load::snapshot(&s.cfg.auto_max),
        "visibility": s.visibility,
        "profiles": profiles,
        "caches": caches,
        "webhook": webhook,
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
    pub name: String,
    pub running: bool,
    pub scope: String,
    profile: String,
    /// `LABEL_SETUP`; "" = started by an earlier version.
    setup: String,
    /// `LABEL_SLOT`; 0 = none.
    pub slot: u32,
    created: Option<u64>,
    exit: Option<i32>,
    /// Never started: `docker run` failed, or is still at it.
    unborn: bool,
}

/// The lowest place number that is free.
fn free_slot(used: &[u32]) -> u32 {
    (1..).find(|n| !used.contains(n)).unwrap_or(1)
}

/// The managed containers, by their label.
pub(crate) fn list_containers() -> Result<Vec<Found>, String> {
    let mut c = docker();
    c.args(["ps", "-a", "--filter", &format!("label={LABEL}"), "--format"]);
    c.arg(format!("{{{{.Names}}}}|{{{{.State}}}}|{{{{.Label \"{LABEL_SCOPE}\"}}}}|{{{{.CreatedAt}}}}|{{{{.Status}}}}|{{{{.Label \"{LABEL_PROFILE}\"}}}}|{{{{.Label \"{LABEL_SETUP}\"}}}}|{{{{.Label \"{LABEL_SLOT}\"}}}}"));
    let o = sys::run_within(c, None, ASK_LIMIT)?;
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
            let mut p = l.splitn(8, '|');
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
                setup: p.next().unwrap_or("").to_string(),
                slot: p.next().and_then(|s| s.parse().ok()).unwrap_or(0),
                created: docker_time(created),
                exit: if state == "dead" { Some(-1) } else { code },
                unborn: state == "created",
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
    sys::run_within(c, None, ASK_LIMIT).map(|o| parse_stats(&o.stdout)).unwrap_or_default()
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

/// What `docker inspect` adds: the values that must stay out of the log, when the container ended, and
/// whether a process in it was killed because the memory was full.
fn inspect(name: &str) -> (Vec<String>, Option<u64>, bool) {
    let mut c = docker();
    c.args(["inspect", "--type", "container", "--format", "{{json .}}", name]);
    let v: Value = sys::run_within(c, None, ASK_LIMIT).ok().filter(|o| o.ok).and_then(|o| serde_json::from_str(o.stdout.trim()).ok()).unwrap_or_default();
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
    (secrets, ended, v["State"]["OOMKilled"].as_bool().unwrap_or(false))
}

/// The process the runner starts for a job, and ends with it.
const WORKER: &str = "Runner.Worker";

/// Looks for a job among the processes of a running container.
fn work_in(name: &str) -> Work {
    let ask = |args: &[&str]| {
        let mut c = docker();
        c.args(args);
        let o = sys::run_within(c, None, Duration::from_secs(10)).ok().filter(|o| o.ok)?;
        work_of(&o.stdout)
    };
    ask(&["top", name, "-eo", "pid,args"])
        // the host's ps is not there or another one
        .or_else(|| ask(&["exec", name, "sh", "-c", r"cat /proc/[0-9]*/cmdline | tr '\000' ' '"]))
        .unwrap_or(Work::Unknown)
}

/// Whether an ended container should long be gone. Not one that is still shown, nor one that is just starting.
pub(crate) fn ended_long_ago(f: &Found) -> bool {
    let over = |t: Option<u64>, d: Duration| t.is_none_or(|t| now().saturating_sub(t) >= d.as_secs());
    if f.unborn {
        return over(f.created, REGISTER_GRACE);
    }
    !f.running && over(inspect(&f.name).1, linger(f.exit))
}

/// From a list of processes, or its beginning alone (`ps` has a head line): that tells nothing.
fn work_of(processes: &str) -> Option<Work> {
    if processes.contains(WORKER) {
        Some(Work::Yes)
    } else {
        processes.lines().any(|l| !l.trim().is_empty() && !l.trim_start().starts_with("PID")).then_some(Work::No)
    }
}

/// The last lines of a container's output, without secrets.
fn container_log(name: &str, lines: usize, secrets: &[String]) -> Result<String, String> {
    let mut c = docker();
    c.args(["logs", "--tail", &lines.to_string(), "--timestamps", name]);
    let o = sys::run_within(c, None, ASK_LIMIT)?;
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

/// Whether a container of ours with this name runs; `None` = there is none.
pub fn runs(name: &str) -> Result<Option<bool>, String> {
    Ok(list_containers()?.iter().find(|f| f.name == name).map(|f| f.running))
}

/// What must not be seen of a container's output.
pub fn secrets_of(name: &str) -> Vec<String> {
    inspect(name).0
}

/// The job a runner has, as far as the last look knows.
pub fn job_of(name: &str) -> Option<Job> {
    shared().runners.iter().find(|r| r.name == name)?.job.clone()
}

/// Without `kill` docker itself refuses when the container runs (again).
fn remove_container(name: &str, kill: bool) -> Result<(), String> {
    let mut last = String::new();
    for pause in RM_PAUSES {
        std::thread::sleep(Duration::from_secs(pause));
        let mut c = docker();
        c.arg("rm").args(kill.then_some("-f")).arg(name);
        match sys::run_within(c, None, RM_LIMIT) {
            Ok(o) if o.ok => return Ok(()),
            Ok(o) => last = o.text(),
            Err(e) => last = e,
        }
        // what counts is whether it is there: docker may finish it alone, or somebody else was faster
        match runs(name) {
            Ok(None) => return Ok(()),
            Ok(Some(true)) if !kill => break,
            _ => {}
        }
    }
    Err(last)
}

/// Keeps a container's last output, removes it and puts it into the history, with `why`; tells it as an event.
/// Err = still there.
fn finish(f: &Found, started: u64, job: Option<Job>, reason: &str, why: &str) -> Result<(), String> {
    let t = Instant::now();
    let (secrets, ended, oom) = inspect(&f.name);
    let log = container_log(&f.name, SAVED_LINES, &secrets).unwrap_or_default();
    if !log.is_empty() {
        if let Err(e) = store().save_log(&f.name, &log) {
            event("warn", format!("{}: Log: {e}", f.name));
        }
    }
    remove_container(&f.name, f.running)?;
    let job = job.or_else(|| hook::job_of(&f.name)).or_else(|| job_from_log(&f.scope, &log));
    if let Some(j) = &job {
        joblog::keep(&f.name, j.clone(), secrets);
    }
    let mut why = format!("{reason}{}{why}", if why.is_empty() { "" } else { ": " });
    if !f.running {
        if let Some(code) = f.exit {
            why += &format!(", Exit-Code {code}");
        }
        if oom {
            why += ", Speicher voll: Prozess beendet / out of memory: process killed";
        }
    }
    let bad = !f.running && (failed_exit(f.exit) || oom);
    let with = job.as_ref().filter(|_| bad).map(|j| format!(", Job „{}“", j.name)).unwrap_or_default();
    event(if bad { "warn" } else { "info" }, format!("{}: entfernt in {1} s / removed in {1} s: {why}{with}", f.name, t.elapsed().as_secs()));
    let entry = Entry::new(&f.name, &f.scope, started, ended.unwrap_or_else(now), outcome(reason, f.exit), job);
    remember(Entry { detail: Some(why), ..entry });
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
    (s.kind == "repo" && !name.is_empty()).then(|| Job { name: name.into(), repo: s.path.clone(), url: format!("{}/actions", s.url()), ..Default::default() })
}

/// Every runner's name begins with this.
const NAME_PREFIX: &str = "rm-";
static COUNTER: AtomicU32 = AtomicU32::new(0);

fn short_id() -> String {
    let n = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    let k = COUNTER.fetch_add(1, Ordering::SeqCst).wrapping_mul(2_654_435_761);
    format!("{:06x}", (n ^ k ^ std::process::id()) & 0xff_ffff)
}

/// What the names of a target's runners begin with.
fn name_start(scope: &Scope) -> String {
    let part: String = scope
        .service_part()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect();
    format!("{NAME_PREFIX}{part}-")
}

fn container_name(scope: &Scope) -> String {
    format!("{}{}", name_start(scope), short_id())
}

/// Whether `container_name` could have made this name for the target.
pub(crate) fn is_our_name(scope: &str, name: &str) -> bool {
    name.strip_prefix(&name_start(&parse_scope(scope))).is_some_and(|id| id.len() == 6 && id.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')))
}

/// Starts one ephemeral runner container for a scope and one of its profiles, whose image must be there
/// already. `slot` is a place in its cache no other running one has.
fn spawn(cfg: &Config, scope: &Scope, profile: &str, slot: u32) -> Result<String, String> {
    let image = cfg.image_of(&scope.path, profile);
    watch::doing(format!("Cache für / for {}", scope.path));
    // held until the container is there: nobody may empty the volume in between
    let wanted = cfg.cache_enabled_for(&scope.path);
    let _lock = if wanted { caches::try_mounting() } else { None };
    // better a slow job than none
    if wanted && _lock.is_none() {
        event("warn", format!("{}: ohne Cache, er wird gerade aufgeräumt / without cache, it is being cleaned", scope.path));
    }
    let cache = _lock.as_ref().and_then(|_| {
        caches::prepare(&scope.path, &image, slot).map_err(|e| event("warn", format!("{}: ohne Cache / without cache: {e}", scope.path))).ok()
    });
    watch::doing(format!("GitHub: Runner anmelden / registration ({})", scope.path));
    let token = gh::runner_token(scope, "registration-token")?;
    let name = container_name(scope);
    // Err = the image is not here yet
    let user = profiles::image_user(&image);
    watch::doing(format!("docker run {name}{}", if user.is_ok() { "" } else { " (docker pull)" }));
    let mut c = docker();
    c.args(["run", "-d", "--name", &name, "--restart", "no", "--label", LABEL, "--label"]);
    c.arg(format!("{LABEL_SCOPE}={}", scope.path));
    c.arg("--label").arg(format!("{LABEL_PROFILE}={profile}"));
    c.arg("--label").arg(format!("{LABEL_SETUP}={}", cfg.setup_of(&scope.path, profile).unwrap_or_default()));
    if let Some(v) = &cache {
        c.arg("-v").arg(format!("{v}:/cache"));
        c.arg("--label").arg(format!("{LABEL_SLOT}={slot}"));
        for (k, v) in cfg.cache_env(profile, slot) {
            c.arg("-e").arg(format!("{k}={v}"));
        }
        if let Some(p) = caches::path_for(&image, slot) {
            c.arg("-e").arg(format!("PATH={p}"));
        }
    }
    if cfg.docker_sock_for(&scope.path) {
        c.args(["-v", "/var/run/docker.sock:/var/run/docker.sock"]);
        // the job's containers run next to this one: in the host's network what they publish is at its localhost
        c.args(["--network", "host", "--add-host", "host.docker.internal:host-gateway"]);
        // and the folders it gives them are the host's: its own has the same path there
        // the usual image runs as root, one of somebody's own perhaps not
        let user = user.clone().unwrap_or_default();
        let plain = !matches!(user.split(':').next().unwrap_or(""), "" | "root" | "0");
        let dir = work::root().ok().map(|r| r.join(&name));
        if let Some(d) = &dir {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        if let Some(group) = plain.then(|| work::open_to_user(dir.as_deref())).flatten() {
            c.arg("--group-add").arg(group.to_string());
        }
        match work::root() {
            Ok(root) => {
                let dir = root.join(&name).display().to_string();
                c.arg("-v").arg(format!("{dir}:{dir}")).arg("-e").arg(format!("RUNNER_WORKDIR={dir}"));
                if let Some(p) = work::address_order(root) {
                    c.arg("-v").arg(format!("{}:/etc/gai.conf:ro", p.display()));
                }
            }
            Err(e) => event("warn", format!("{name}: Ordner des Jobs sind für docker run -v nicht sichtbar / folders of the job are not visible to docker run -v: {e}")),
        }
    }
    // `-e NAME` without a value copies it from our environment: the token is on no command line
    c.env("RUNNER_TOKEN", &token);
    c.args(["-e", "RUNNER_TOKEN", "-e", "EPHEMERAL=true", "-e"]);
    c.arg(format!("RUNNER_NAME={name}"));
    c.arg("-e").arg(format!("LABELS={}", cfg.runner_labels(&scope.path, profile).join(",")));
    if scope.kind == "org" {
        c.arg("-e").arg(format!("ORG_NAME={}", scope.path)).args(["-e", "RUNNER_SCOPE=org"]);
    } else {
        c.arg("-e").arg(format!("REPO_URL={}", scope.url()));
    }
    c.arg(&image);
    let o = sys::run_within(c, None, if user.is_ok() { RUN_LIMITS.0 } else { RUN_LIMITS.1 })?;
    if o.ok {
        if let Some(v) = &cache {
            caches::used(v, &image, slot);
        }
        Ok(name)
    } else {
        // a container that could not be started is left there as "created"
        let _ = remove_container(&name, false);
        Err(o.text().replace(&token, "***"))
    }
}

// ---- GitHub ------------------------------------------------------------------------------

pub(crate) struct GhRunner {
    pub id: u64,
    pub online: bool,
    pub busy: bool,
}

/// A list of GitHub's, at most `pages` of 100 entries. `path` ends with its parameters.
fn all_of(path: &str, key: &str, pages: u32) -> Result<Vec<Value>, String> {
    Ok(whole_list(path, key, pages)?.0)
}

/// And whether these are all there are.
fn whole_list(path: &str, key: &str, pages: u32) -> Result<(Vec<Value>, bool), String> {
    let (mut all, mut total) = (Vec::new(), 0);
    for page in 1..=pages {
        let more = if page > 1 { format!("&page={page}") } else { String::new() };
        let mut v = gh::get(&format!("{path}{more}"))?;
        // an answer without the list is none: it must not look like an empty one
        let part = v[key].as_array_mut().map(std::mem::take).ok_or_else(|| format!("GitHub: „{key}“ fehlt in der Antwort / missing in the answer"))?;
        total = v["total_count"].as_u64().unwrap_or(total);
        let last = part.len() < 100;
        all.extend(part);
        if last {
            break;
        }
    }
    let complete = all.len() as u64 >= total;
    Ok((all, complete))
}

/// The runners by name, and whether these are all: one that is missing in a part of the list may still be there.
pub(crate) fn gh_runners(scope: &Scope) -> Result<(HashMap<String, GhRunner>, bool), String> {
    let (list, complete) = whole_list(&format!("{}/actions/runners?per_page=100", scope.api()), "runners", 10)?;
    let mut m = HashMap::new();
    for r in &list {
        if let (Some(n), Some(id)) = (r["name"].as_str(), r["id"].as_u64()) {
            m.insert(
                n.to_string(),
                GhRunner { id, online: r["status"].as_str() == Some("online"), busy: r["busy"].as_bool().unwrap_or(false) },
            );
        }
    }
    Ok((m, complete))
}

/// GitHub's and docker's times ("2026-12-29T10:00:00Z") in unix seconds.
pub(crate) fn unix_time(v: &Value) -> Option<u64> {
    chrono::DateTime::parse_from_rfc3339(v.as_str()?).ok()?.timestamp().try_into().ok()
}

/// The queued jobs of a run (`jobs` is GitHub's answer) that are meant for our runners.
fn queued_jobs(scope: &str, repo: &str, run: &Value, jobs: &Value, routes: &Routes) -> Vec<WaitJob> {
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    jobs["jobs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|j| j["status"].as_str() == Some("queued"))
        .filter_map(|j| {
            let labels: Vec<String> = j["labels"].as_array().into_iter().flatten().filter_map(|l| l.as_str().map(String::from)).collect();
            Some(WaitJob {
                scope: scope.into(),
                repo: repo.into(),
                job: text(&j["name"]),
                workflow: text(&j["workflow_name"]),
                url: text(&j["html_url"]),
                since: unix_time(&j["created_at"]).or_else(|| unix_time(&run["created_at"])).unwrap_or_else(now),
                profile: routes.profile(&labels)?.into(),
                labels,
            })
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
            Some((runner.to_string(), Job { name: text("name"), repo: repo.into(), url: text("html_url"), workflow: text("workflow_name") }))
        })
        .collect()
}

fn run_jobs(repo: &str, run: &Value) -> Result<Value, String> {
    let id = run["id"].as_u64().ok_or("run without id")?;
    Ok(json!({ "jobs": all_of(&format!("repos/{repo}/actions/runs/{id}/jobs?per_page=100"), "jobs", 3)? }))
}

/// Waiting jobs in one repository that are meant for our runners, from the runs that have not begun.
/// Each run costs a question, so the answers are kept as long as the run stays as it is: a long queue must
/// not use up GitHub's limit, or no runner could be started any more.
fn queued_in_repo(scope: &str, repo: &str, routes: &Routes, known: &mut HashMap<u64, KnownRun>) -> Result<Vec<WaitJob>, String> {
    let runs = gh::get(&format!("repos/{repo}/actions/runs?status=queued&per_page=100"))?;
    let runs: Vec<&Value> = runs["workflow_runs"].as_array().into_iter().flatten().collect();
    let (mut out, mut new, mut read, mut error) = (Vec::new(), 0, 0, None);
    // GitHub lists the newest first, but the oldest has waited longest
    for run in runs.iter().rev() {
        let (id, updated) = (run["id"].as_u64().unwrap_or(0), run["updated_at"].as_str());
        let fresh = known.get(&id).filter(|k| updated == Some(k.updated.as_str()) && k.at.elapsed() < RUN_FRESH);
        let jobs = match fresh {
            Some(k) => k.jobs.clone(),
            None if new >= NEW_RUNS => continue,
            None => {
                new += 1;
                match run_jobs(repo, run) {
                    Ok(jobs) => {
                        if let Some(u) = updated {
                            known.insert(id, KnownRun { updated: u.into(), at: Instant::now(), jobs: jobs.clone() });
                        }
                        jobs
                    }
                    // one that cannot be read does not hold up the others
                    Err(e) => {
                        error = Some(e);
                        continue;
                    }
                }
            }
        };
        read += 1;
        out.extend(queued_jobs(scope, repo, run, &jobs, routes));
    }
    match error {
        Some(e) if read == 0 => Err(e),
        _ => Ok(out),
    }
}

/// The jobs of a queued run as they were read.
struct KnownRun {
    /// GitHub's `updated_at` then.
    updated: String,
    at: Instant,
    jobs: Value,
}

/// Jobs that wait although a runner for them has been idle for long. From here everything is right, so the
/// reason is at GitHub; without a word both would wait for ever.
fn not_taken(conts: &[Cont], queued: &Queue, now: u64) -> Vec<(String, String)> {
    let idle = |j: &WaitJob| conts.iter().any(|c| c.scope == j.scope && c.profile == j.profile && !c.stale && c.free() && c.idle_for.is_some_and(|d| d >= NOT_TAKEN));
    queued
        .iter()
        .filter_map(|(scope, jobs)| {
            let j = jobs.iter().find(|j| now.saturating_sub(j.since) >= NOT_TAKEN.as_secs() && idle(j))?;
            Some((
                scope.clone(),
                format!(
                    "Job „{}“ ({}) wartet, obwohl ein passender Runner frei ist: GitHub teilt ihn nicht zu. Prüfe bei GitHub die Runner-Gruppe (darf dieses Repository sie nutzen, sind öffentliche Repositories erlaubt?) / the job waits although a runner for it is idle: GitHub does not assign it. Check the runner group at GitHub (may this repository use it, are public repositories allowed?)",
                    j.job, j.repo
                ),
            ))
        })
        .collect()
}

/// What the runs in progress of one repository showed.
struct Progress {
    at: Instant,
    /// Jobs still queued there, e.g. the rest of a matrix.
    waiting: Vec<WaitJob>,
}

/// Looks at the runs in progress of one repository. `calls` is what may still be asked.
fn look_at_progress(scope: &str, repo: &str, routes: &Routes, runners: &HashSet<String>, calls: &mut u32) -> (Vec<WaitJob>, Vec<(String, Job)>) {
    let (mut waiting, mut found) = (Vec::new(), Vec::new());
    *calls -= 1;
    let runs = gh::get(&format!("repos/{repo}/actions/runs?status=in_progress&per_page=30")).unwrap_or_default();
    for run in runs["workflow_runs"].as_array().into_iter().flatten().rev() {
        if *calls == 0 {
            break;
        }
        *calls -= 1;
        let Ok(jobs) = run_jobs(repo, run) else { continue };
        waiting.extend(queued_jobs(scope, repo, run, &jobs, routes));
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

/// The target an event of this repository belongs to: its own, else the one of its organization.
fn scope_of_event<'a>(cfg: &'a Config, repo: &str) -> Option<&'a Scope> {
    let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    let owner = repo.split('/').next()?;
    let own = cfg.scopes.iter().find(|s| s.kind == "repo" && same(&s.path, repo));
    own.or_else(|| {
        let org = cfg.scopes.iter().find(|s| s.kind == "org" && same(&s.path, owner))?;
        let mut listed = cfg.watch_repos.iter().filter(|r| r.split('/').next().is_some_and(|o| same(o, owner))).peekable();
        (listed.peek().is_none() || listed.any(|r| same(r, repo))).then_some(org)
    })
}

/// Takes a runner off GitHub's list. One that is not there any more is fine: GitHub removes a runner for one
/// job itself.
pub(crate) fn deregister(scope: &Scope, id: u64) -> Result<(), String> {
    match gh::api("DELETE", &format!("{}/actions/runners/{id}", scope.api()), None) {
        Err(e) if !e.contains("HTTP 404") => Err(e),
        _ => Ok(()),
    }
}

fn no_job(name: &str) -> Result<(), String> {
    match work_in(name) {
        Work::No => Ok(()),
        Work::Yes => Err("ein Job läuft / a job is running".into()),
        Work::Unknown => Err("unklar, ob ein Job läuft / cannot tell whether a job is running".into()),
    }
}

/// The last checks before a running container is removed for `reason`, on what is true now: the look that led
/// to it may be minutes old. After Ok GitHub gives the runner nothing more, and nothing runs in it. Err = it stays.
fn let_go(f: &Found, reason: &str) -> Result<(), String> {
    if f.unborn && list_containers()?.iter().any(|n| n.name == f.name && n.unborn) {
        return Ok(()); // there is nothing in it
    }
    no_job(&f.name)?;
    let sc = parse_scope(&f.scope);
    let (known, complete) = gh_runners(&sc)?;
    match known.get(&f.name) {
        Some(g) if g.busy => return Err("bei GitHub beschäftigt / busy at GitHub".into()),
        Some(g) if matches!(reason, NEVER_REGISTERED | REGISTRATION_LOST) || (reason == OFFLINE && g.online) => {
            return Err("ist wieder bei GitHub / is back at GitHub".into());
        }
        // GitHub refuses while a job runs
        Some(g) => {
            if let Err(e) = deregister(&sc, g.id) {
                let gone = gh_runners(&sc).is_ok_and(|(m, complete)| complete && !m.contains_key(&f.name));
                if !gone {
                    return Err(format!("GitHub meldet ihn nicht ab / GitHub does not let it go: {}", e.lines().next().unwrap_or("")));
                }
            }
        }
        None if !complete => return Err("GitHubs Liste ist unvollständig / GitHub's list is incomplete".into()),
        None => return Ok(()),
    }
    // a job given out just before: then the runner may finish it, it needs its registration no more
    std::thread::sleep(LAST_JOB);
    no_job(&f.name)
}

/// After a container was removed without asking GitHub: takes its runner off the list, as soon as GitHub lets it go.
fn forget(scope: &str, name: &str) {
    let sc = parse_scope(scope);
    let mut last = String::new();
    for pause in FORGET_PAUSES {
        std::thread::sleep(Duration::from_secs(pause));
        let r = gh_runners(&sc).and_then(|(m, _)| m.get(name).map_or(Ok(()), |g| deregister(&sc, g.id)));
        match r {
            Ok(()) => return,
            Err(e) => last = e,
        }
    }
    event("warn", format!("{name}: steht noch in GitHubs Liste, GitHub räumt ihn selbst weg / still in GitHub's list, GitHub clears it away itself ({})", last.lines().next().unwrap_or("")));
}

/// Marks the end of a removal, however it ends; a success has taken the mark away before.
struct Mark(String);

impl Drop for Mark {
    fn drop(&mut self) {
        if let Some(l) = shared().leaving.get_mut(&self.0) {
            let (first, most) = REMOVE_AGAIN;
            l.next = Instant::now() + Duration::from_secs((first << l.tries.min(8)).min(most));
            (l.active, l.hand) = (false, false);
            l.tries += 1;
        }
    }
}

/// Removes a container in the background: docker may take minutes, and nothing else shall wait for that.
/// Without `hand` a running one goes only if nothing runs in it. Err = why it stays is told as an event; the
/// state shown is always the one docker and GitHub have.
fn take_away(f: Found, view: RunnerView, reason: &'static str, facts: String, hand: bool) {
    {
        let mut s = shared();
        let l = s.leaving.entry(f.name.clone()).or_insert_with(|| Leaving { active: false, hand: false, tries: 0, next: Instant::now() });
        if l.active || (!hand && l.next > Instant::now()) {
            // the one under way goes on by hand if it would stop
            l.hand |= hand;
            return;
        }
        (l.active, l.hand) = (true, hand);
        if let Some(v) = s.runners.iter_mut().find(|v| v.name == f.name && f.running) {
            v.state = "removing".into();
        }
    }
    std::thread::spawn(move || {
        let mark = Mark(f.name.clone());
        let asked = || shared().leaving.get(&f.name).is_some_and(|l| l.hand);
        let go = |hand: bool| {
            if !f.running {
                return finish(&f, view.started, view.job.clone(), FINISHED, "").map(|()| failed_exit(f.exit));
            }
            if hand {
                let job = if work_in(&f.name) == Work::Yes { "ein Job lief noch / a job was still running" } else { "" };
                return finish(&f, view.started, view.job.clone(), BY_HAND, job).map(|()| true);
            }
            let_go(&f, reason)?;
            finish(&f, view.started, view.job.clone(), reason, &facts).map(|()| false)
        };
        let mut by_hand = hand;
        let mut r = go(by_hand);
        if r.is_err() && !by_hand && asked() {
            by_hand = true;
            r = go(true);
        }
        match r {
            Ok(listed) => {
                {
                    let mut s = shared();
                    s.leaving.remove(&f.name);
                    s.runners.retain(|v| v.name != f.name);
                    s.broken.retain(|(t, v)| v.name != f.name && t.elapsed() < ERROR_LINGER);
                    if !by_hand && f.running && matches!(reason, NEVER_REGISTERED | REGISTRATION_LOST | OFFLINE) {
                        s.broken.push((Instant::now(), RunnerView { state: "error".into(), ..view.clone() }));
                    }
                }
                if !by_hand && f.running && reason == NEVER_REGISTERED {
                    let log = store().read_log(&f.name).unwrap_or_default();
                    does_not_start(&f.name, &f.scope, &f.profile, &f.setup, NEVER_REGISTERED, &last_lines(&log));
                }
                drop(mark);
                if f.running {
                    // its place is free
                    kick();
                }
                if listed {
                    forget(&f.scope, &f.name);
                }
            }
            Err(e) => {
                drop(mark);
                // shown again as what it is
                kick();
                event("warn", format!("{}: bleibt / kept: {e} ({})", f.name, if by_hand { BY_HAND } else { reason }));
            }
        }
    });
}

/// Lets the removals that failed be tried again now, and the runners that did not come up.
pub(crate) fn forgive() {
    let t = Instant::now();
    let mut s = shared();
    s.leaving.values_mut().filter(|l| !l.active).for_each(|l| l.next = t);
    s.failing.values_mut().for_each(|f| f.next = t);
}

/// Somebody told it to end, e.g. the machine was shut down.
const TERMINATED: i32 = 143;

/// Why a runner ended without ever having a job: its exit code and the end of its output. `None` = it is not
/// that: it had one, or it was there for long.
fn start_failure(f: &Found, tr: &Track) -> Option<(String, Vec<String>)> {
    if tr.busy_at.is_some() || tr.job.is_some() || now().saturating_sub(tr.started) > START_TIME || (f.exit == Some(0) && tr.gh_seen.is_some()) || f.exit == Some(TERMINATED) {
        return None;
    }
    let (secrets, _, oom) = inspect(&f.name);
    let log = container_log(&f.name, SAVED_LINES, &secrets);
    // a job so short that no look has seen it
    if log.as_ref().is_ok_and(|l| l.contains("Running job: ")) {
        return None;
    }
    let mut what = f.exit.map_or("beendet / ended".to_string(), |c| format!("Exit-Code / exit code {c}"));
    if oom {
        what += ", Speicher voll / out of memory";
    }
    Some((what, last_lines(&log.unwrap_or_else(|e| e))))
}

/// The last lines with something in them, without docker's times.
pub(crate) fn last_lines(log: &str) -> Vec<String> {
    let bare = |l: &str| match l.split_once(' ') {
        Some((t, rest)) if chrono::DateTime::parse_from_rfc3339(t).is_ok() => rest.trim_end().to_string(),
        _ if chrono::DateTime::parse_from_rfc3339(l.trim()).is_ok() => String::new(),
        _ => l.trim_end().to_string(),
    };
    let mut v: Vec<String> = log.lines().rev().map(bare).filter(|l| !l.trim().is_empty()).take(LAST_LINES).map(|l| l.chars().take(300).collect()).collect();
    v.reverse();
    v
}

/// Tells it as an event, and at the target until a runner works again.
fn does_not_start(name: &str, scope: &str, profile: &str, setup: &str, what: &str, lines: &[String]) {
    let output = if lines.is_empty() { "keine Ausgabe / no output".to_string() } else { lines.join("\n") };
    event("warn", format!("{name}: Runner startet nicht / runner does not start ({what}):\n{output}"));
    let end = lines[lines.len().saturating_sub(3)..].join("\n");
    note_failure((scope.into(), profile.into()), setup, what, if end.is_empty() { output } else { end });
}

/// Removes a container that has ended, or was never started.
pub(crate) fn clear_ended(f: Found) {
    let known = shared().runners.iter().find(|v| v.name == f.name).cloned();
    let view = known.unwrap_or_else(|| Track::new(&f.scope, &f.profile, f.created.unwrap_or_else(now)).view(&f.name, "done"));
    // docker itself refuses if it runs by now
    take_away(Found { running: false, ..f }, view, FINISHED, String::new(), false);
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
    offline_since: Option<Instant>,
    /// Since when it is ended, and its exit code.
    exited: Option<(Instant, Option<i32>)>,
    /// GitHub's last word: (online, busy), and when.
    gh: Option<(bool, bool)>,
    gh_seen: Option<Instant>,
    /// Since when GitHub's list has been without it.
    missing_since: Option<Instant>,
    work: Work,
    /// Since when its processes cannot be seen.
    blind_since: Option<Instant>,
    /// When GitHub or its processes last told of a job.
    busy_at: Option<Instant>,
    job: Option<Job>,
    job_tries: u32,
    job_next: Instant,
    /// Since when it has been at work without a break, and what is known about its output.
    work_since: Option<Instant>,
    quiet: watch::Quiet,
}

impl Track {
    fn new(scope: &str, profile: &str, started: u64) -> Track {
        let t = Instant::now();
        Track { scope: scope.into(), profile: profile.into(), first_seen: t, started, idle_since: None, offline_since: None, exited: None, gh: None, gh_seen: None, missing_since: None, work: Work::Unknown, blind_since: None, busy_at: None, job: None, job_tries: 0, job_next: t, work_since: None, quiet: Default::default() }
    }

    fn busy(&self) -> bool {
        self.exited.is_none() && (self.work == Work::Yes || self.gh.is_some_and(|(_, busy)| busy))
    }

    /// What is known about a runner that is removed, for the event and the history.
    fn facts(&self) -> String {
        let secs = |t: Option<Instant>| t.map_or(0, |t| t.elapsed().as_secs());
        let github = match self.gh {
            Some((true, true)) => "online, Job / busy".to_string(),
            Some((false, true)) => "offline, Job / busy".to_string(),
            Some((true, false)) => format!("online, seit {0} s ohne Job / no job for {0} s", secs(self.idle_since)),
            Some((false, false)) => format!("seit {0} s offline / offline for {0} s", secs(self.offline_since)),
            None => format!("seit {0} s nicht in der Liste / not listed for {0} s", secs(self.missing_since)),
        };
        let last = self.busy_at.map_or("nie / never".to_string(), |t| format!("vor {0} s / {0} s ago", t.elapsed().as_secs()));
        format!("GitHub: {github}; Container: kein Job-Prozess / no job process; zuletzt beschäftigt / last busy: {last}")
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
            quiet_secs: self.quiet.secs,
        }
    }
}

/// What the loop keeps between two looks.
struct Memory {
    tracks: HashMap<String, Track>,
    /// The repositories of an organization, and when they were read.
    repos: HashMap<String, (Instant, Vec<String>)>,
    /// Per repository.
    progress: HashMap<String, Progress>,
    /// Per scope, as the jobs in `progress` were read.
    routes: HashMap<String, Routes>,
    /// Queued runs by id.
    runs: HashMap<u64, KnownRun>,
    progress_budget: Budget,
    /// Containers that are there although the history says they are gone, at the last look and at the one before:
    /// docker did not get rid of them after all.
    ghosts: HashSet<String>,
    back: HashSet<String>,
    /// Whether a repository is public, and when it was asked.
    public: HashMap<String, (Instant, Option<bool>)>,
}

impl Memory {
    fn new() -> Memory {
        Memory {
            tracks: HashMap::new(),
            repos: HashMap::new(),
            progress: HashMap::new(),
            routes: HashMap::new(),
            runs: HashMap::new(),
            progress_budget: Budget::new(PROGRESS_BUDGET),
            ghosts: HashSet::new(),
            back: HashSet::new(),
            public: HashMap::new(),
        }
    }
}

/// Reads the runs in progress where it is worth it: they hold the queued rest of a matrix, and tell
/// which job a busy runner has. `repos` are (scope, repository, what is served there). Bounded: at most
/// PROGRESS_CALLS questions per look, the repositories not looked at for longest first.
fn read_progress(mem: &mut Memory, mut repos: Vec<(Scope, String, Routes)>) {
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
    let mut calls = (0..PROGRESS_CALLS).take_while(|_| mem.progress_budget.take(t)).count() as u32;
    for (s, r, routes) in &repos {
        if calls == 0 {
            break;
        }
        let (waiting, found) = look_at_progress(&s.path, r, routes, &unknown, &mut calls);
        mem.progress.insert(r.clone(), Progress { at: Instant::now(), waiting });
        for (runner, job) in found {
            if let Some(tr) = mem.tracks.get_mut(&runner) {
                tr.job = Some(job);
            }
        }
    }
    mem.progress_budget.left += calls as f64;
}

/// Whether the targets are public, switched off or not.
fn look_at_visibility(cfg: &Config, mem: &mut Memory) -> BTreeMap<String, Visibility> {
    let mut out = BTreeMap::new();
    for s in cfg.scopes.iter().filter(|s| s.valid()) {
        let Ok(repos) = watched_repos(cfg, s, &mut mem.repos) else { continue };
        for r in &repos {
            let fresh = |(t, v): &(Instant, Option<bool>)| t.elapsed() < if v.is_some() { VISIBILITY.0 } else { VISIBILITY.1 };
            if !mem.public.get(r).is_some_and(fresh) {
                let v = gh::get(&format!("repos/{r}")).ok().as_ref().and_then(gh::is_public);
                // the last word stays when GitHub does not answer
                let old = mem.public.get(r).and_then(|(_, v)| *v);
                mem.public.insert(r.clone(), (Instant::now(), v.or(old)));
            }
        }
        if let Some(v) = visibility(&repos, |r| mem.public.get(r).and_then(|(_, v)| *v)) {
            out.insert(s.path.clone(), v);
        }
    }
    out
}

/// One look and its consequences.
fn tick(mem: &mut Memory) {
    let mut cfg = config();
    watch::doing("docker ps");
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
    let ghosts: HashSet<String> = {
        let h = store();
        found.iter().filter(|f| h.knows(&f.name)).map(|f| f.name.clone()).collect()
    };
    mem.back = ghosts.intersection(&mem.ghosts).cloned().collect();
    mem.ghosts = ghosts;
    // containers that went away without us
    let names: HashSet<&String> = found.iter().map(|f| &f.name).collect();
    let leaving: HashSet<String> = {
        let mut s = shared();
        s.docker_ok = true;
        s.docker_detail.clear();
        s.leaving.retain(|n, l| l.active || names.contains(n));
        s.leaving.iter().filter(|(_, l)| l.active).map(|(n, _)| n.clone()).collect()
    };
    let gone: Vec<String> = mem.tracks.keys().filter(|n| !names.contains(n)).cloned().collect();
    for name in gone {
        let Some(tr) = mem.tracks.remove(&name) else { continue };
        if leaving.contains(&name) {
            continue;
        }
        let (reason, exit) = tr.exited.map_or((BY_HAND, None), |(_, exit)| (FINISHED, exit));
        let (level, during) = if tr.busy() { ("warn", ", während ein Job lief / while a job was running") } else { ("info", "") };
        let why = format!("von außen entfernt, nicht vom Manager / removed from outside, not by the manager{during}");
        let entry = Entry::new(&name, &tr.scope, tr.started, now(), outcome(reason, exit), tr.job);
        if remember(Entry { detail: Some(why.clone()), ..entry }) {
            event(level, format!("{name}: {why}"));
        }
    }

    let mut failed: HashSet<String> = HashSet::new();
    let mut errors: BTreeMap<String, String> = BTreeMap::new();
    let mut known: HashMap<String, (HashMap<String, GhRunner>, bool)> = HashMap::new();
    let mut queued: Queue = BTreeMap::new();
    let mut watched: Vec<(Scope, String, Routes)> = Vec::new();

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
        watch::doing(format!("GitHub: {}", s.path));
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
        let routes = cfg.routes(&s.path);
        let changed = mem.routes.insert(s.path.clone(), routes.clone()).is_none_or(|old| old != routes);
        let mut jobs = Vec::new();
        match watched_repos(&cfg, s, &mut mem.repos) {
            Err(e) => {
                failed.insert(s.path.clone());
                errors.insert(s.path.clone(), e);
            }
            Ok(repos) => {
                for r in repos {
                    if changed {
                        // read with other profiles and labels
                        mem.progress.remove(&r);
                    }
                    match queued_in_repo(&s.path, &r, &routes, &mut mem.runs) {
                        Ok(j) => {
                            jobs.extend(j);
                            watched.push((s.clone(), r, routes.clone()));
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

    let seen = look_at_visibility(&cfg, mem);
    shared().visibility = seen;

    // a container of a target that cannot even be asked for
    failed.extend(found.iter().map(|f| &f.scope).filter(|s| !known.contains_key(*s)).cloned());
    mem.runs.retain(|_, k| k.at.elapsed() < RUN_FRESH);

    let t = Instant::now();
    let mut ended: BTreeMap<Place, (&Found, String, Vec<String>)> = BTreeMap::new();
    for f in &found {
        watch::doing(format!("docker top/exec {}", f.name));
        let tr = mem.tracks.entry(f.name.clone()).or_insert_with(|| Track::new(&f.scope, &f.profile, now()));
        tr.started = f.created.unwrap_or(tr.started);
        if !f.running {
            if tr.exited.is_none() && !leaving.contains(&f.name) {
                if let Some((what, lines)) = start_failure(f, tr) {
                    ended.insert((f.scope.clone(), f.profile.clone()), (f, what, lines));
                }
            }
            tr.exited.get_or_insert((t, f.exit));
            (tr.idle_since, tr.offline_since, tr.missing_since) = (None, None, None);
            continue;
        }
        tr.exited = None;
        tr.work = if f.unborn { Work::No } else { work_in(&f.name) };
        if tr.work == Work::Unknown {
            let since = tr.blind_since.get_or_insert(t);
            if t.duration_since(*since) >= BLIND {
                errors.entry(f.scope.clone()).or_insert_with(|| {
                    format!("{}: Prozesse nicht lesbar (docker top), der Runner wird deshalb nie automatisch entfernt / cannot read its processes, so the runner is never removed automatically", f.name)
                });
            }
        } else {
            tr.blind_since = None;
        }
        if tr.work == Work::Yes {
            tr.busy_at = Some(Instant::now());
        }
        if tr.job.is_none() {
            tr.job = hook::job_of(&f.name);
        }
        if tr.work == Work::Yes {
            // a job that has just begun is not silent
            if tr.work_since.get_or_insert(t).elapsed() >= QUIET_FROM {
                tr.quiet.look(&f.name, tr.job.as_ref().map(|j| j.name.as_str()), || inspect(&f.name).0);
            }
        } else {
            (tr.work_since, tr.quiet) = (None, Default::default());
        }
        let Some((m, complete)) = known.get(&f.scope) else {
            // not read this time: the last word stays, and every waiting time begins again
            (tr.idle_since, tr.offline_since, tr.missing_since) = (None, None, None);
            continue;
        };
        tr.gh = m.get(&f.name).map(|g| (g.online, g.busy));
        if tr.gh.is_some() {
            tr.gh_seen = Some(t);
        }
        if tr.gh.is_some() || !complete {
            tr.missing_since = None;
        } else {
            tr.missing_since.get_or_insert(t);
        }
        if tr.busy() {
            tr.busy_at = Some(Instant::now());
        }
        match tr.gh {
            Some((true, false)) if tr.work == Work::No => {
                tr.idle_since.get_or_insert(t);
            }
            _ => tr.idle_since = None,
        }
        if tr.gh == Some((false, false)) {
            tr.offline_since.get_or_insert(t);
        } else {
            tr.offline_since = None;
        }
    }
    // several of one profile at once are one failure
    for ((scope, profile), (f, what, lines)) in &ended {
        does_not_start(&f.name, scope, profile, &f.setup, what, lines);
    }
    let repos: HashSet<&String> = watched.iter().map(|(_, r, _)| r).collect();
    mem.progress.retain(|r, _| repos.contains(r));
    watch::doing("GitHub: laufende Workflows / workflows in progress");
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

    // and what GitHub told us by itself: it knows earlier than its lists
    let seen: HashSet<String> = queued.values().flatten().map(|j| j.url.clone()).collect();
    let status = |repo: &str, id: u64| gh::get(&format!("repos/{repo}/actions/jobs/{id}")).ok()?["status"].as_str().map(String::from);
    for (repo, job) in hook::jobs(&seen, status) {
        let Some(s) = scope_of_event(&cfg, &repo) else { continue };
        let Some(jobs) = queued.get_mut(&s.path) else { continue };
        let one = queued_jobs(&s.path, &repo, &Value::Null, &json!({ "jobs": [job] }), &cfg.routes(&s.path));
        jobs.extend(one.into_iter().filter(|j| !seen.contains(&j.url)));
    }

    // nobody can take these: said at the target, and no runner is started for them
    for (scope, jobs) in &mut queued {
        jobs.retain(|j| {
            if j.profile.is_empty() {
                errors.entry(scope.clone()).or_insert_with(|| {
                    let labels = j.labels.join(", ");
                    format!("Job „{}“ verlangt [{labels}]: kein Profil dieses Ziels hat alle diese Labels / no profile of this target has all these labels", j.job)
                });
            }
            !j.profile.is_empty()
        });
    }

    // (under way, or not again yet) as it is now: reading GitHub took its time
    let going: HashMap<String, (bool, bool)> = {
        let t = Instant::now();
        shared().leaving.iter().map(|(n, l)| (n.clone(), (l.active, !l.active && l.next > t))).collect()
    };
    let conts: Vec<Cont> = found
        .iter()
        // gone since they were listed
        .filter(|f| mem.back.contains(&f.name) || !store().knows(&f.name))
        .filter_map(|f| {
            let tr = mem.tracks.get(&f.name)?;
            let (leaving, held) = going.get(&f.name).copied().unwrap_or_default();
            Some(Cont {
                leaving,
                held,
                name: f.name.clone(),
                scope: f.scope.clone(),
                running: f.running,
                exit: f.exit,
                exited_for: tr.exited.map(|(since, _)| since.elapsed()),
                age: tr.first_seen.elapsed(),
                gh: tr.gh,
                work: tr.work,
                busy_ago: tr.busy_at.map(|b| b.elapsed()),
                registered: tr.gh_seen.is_some(),
                unregistered_for: tr.missing_since.map(|m| m.elapsed()).unwrap_or_default(),
                idle_for: tr.idle_since.map(|i| i.elapsed()),
                offline_for: tr.offline_since.map(|i| i.elapsed()),
                profile: f.profile.clone(),
                stale: cfg.setup_of(&f.scope, &f.profile).as_ref() != Some(&f.setup),
            })
        })
        .collect();

    // where runners do not come up, and until when that waits
    let mut paused: HashSet<Place> = HashSet::new();
    {
        let works = |place: &Place, x: &Failing| {
            conts.iter().filter(|c| c.running && !c.stale && (&c.scope, &c.profile) == (&place.0, &place.1)).any(|c| {
                let since = mem.tracks.get(&c.name).map_or(0, |tr| tr.started);
                since >= x.at.saturating_sub(5) && (c.state() == "busy" || c.idle_for.is_some_and(|d| d >= SETTLED))
            })
        };
        let mut s = shared();
        s.failing.retain(|p, x| cfg.setup_of(&p.0, &p.1).as_ref() == Some(&x.setup) && now().saturating_sub(x.at) < FAILING_SHOWN && !works(p, x));
        for (p, x) in &s.failing {
            let wait = x.next.saturating_duration_since(Instant::now()).as_secs();
            let next = if wait > 0 { format!("\nNächster Versuch in {wait} s / next try in {wait} s") } else { String::new() };
            errors.entry(p.0.clone()).or_insert_with(|| format!("Runner startet nicht / runner does not start ({}, {}×, {}): {}{next}", p.1, x.times, x.what, x.end));
            if wait > 0 {
                paused.insert(p.clone());
            }
        }
    }

    for (scope, e) in watch::network_trouble() {
        if cfg.scopes.iter().any(|s| s.path == scope) {
            errors.entry(scope).or_insert(e);
        }
    }
    for (scope, e) in not_taken(&conts, &queued, now()) {
        errors.entry(scope).or_insert(e);
    }

    // the targets whose image is not there; a failed build is shown at the target
    watch::doing("docker image ls");
    let images = profiles::refresh();
    let mut unbuilt: HashSet<Place> = HashSet::new();
    for s in &cfg.scopes {
        for (id, _) in cfg.attached(&s.path) {
            let Some(image) = cfg.recipe_for(&s.path, &id).map(|r| r.image()).filter(|i| !profiles::usable(i)) else { continue };
            let unapproved = || {
                let t = "importiert, wird erst nach „Jetzt bauen“ gebaut / imported, is built once you press “Build now”";
                profiles::unapproved(&cfg.profiles, &id).map(|i| format!("{i}: {t}"))
            };
            let failure = images.clone().err().or_else(unapproved).or_else(|| profiles::failure(&image));
            if let Some(e) = failure.filter(|_| cfg.enabled_for(&s.path)) {
                errors.entry(s.path.clone()).or_insert_with(|| format!("Profil {id} nicht bereit / profile not ready: {e}"));
            }
            unbuilt.insert((s.path.clone(), id));
        }
    }

    // these wait without taking a place, too; their image is there, so nothing is built
    unbuilt.extend(paused);
    let running = conts.iter().filter(|c| c.running).count();
    let busy = conts.iter().filter(|c| c.running && c.state() == "busy").count();
    if let Some(n) = load::limit(&cfg.auto_max, running, busy) {
        cfg.max_runners = n;
    }
    let actions = plan(&cfg, &conts, &queued, &failed, &unbuilt);
    let mut started: Vec<RunnerView> = Vec::new();
    let mut slots: HashMap<&str, Vec<u32>> = HashMap::new();
    for f in found.iter().filter(|f| f.running) {
        slots.entry(&f.scope).or_default().push(f.slot);
    }
    for a in &actions {
        match a {
            Action::Remove { name, reason } => {
                let (Some(f), Some(tr)) = (found.iter().find(|f| &f.name == name), mem.tracks.get(name)) else { continue };
                let facts = if f.running { tr.facts() } else { String::new() };
                take_away(f.clone(), tr.view(name, "removing"), reason, facts, false);
            }
            Action::Build { scope, profile } => {
                if let Some(r) = cfg.recipe_for(scope, profile).filter(|_| profiles::unapproved(&cfg.profiles, profile).is_none()) {
                    profiles::request(&r, false);
                }
            }
            Action::Spawn { scope, profile } => {
                let sc = parse_scope(scope);
                let used = slots.entry(scope).or_default();
                let slot = free_slot(used);
                match spawn(&cfg, &sc, profile, slot) {
                    Ok(name) => {
                        used.push(slot);
                        watch::check_network(&name, scope);
                        event("info", format!("{name}: gestartet / started ({scope}, {profile})"));
                        let tr = Track::new(scope, profile, now());
                        started.push(tr.view(&name, "starting"));
                        mem.tracks.insert(name, tr);
                    }
                    Err(e) => {
                        event("warn", format!("{scope}: {e}"));
                        errors.entry(scope.clone()).or_insert_with(|| format!("Runner startet nicht / runner does not start: {e}"));
                    }
                }
            }
        }
    }
    let there: HashSet<&str> = found.iter().map(|f| f.name.as_str()).chain(mem.tracks.keys().map(String::as_str)).collect();
    work::clean(NAME_PREFIX, &there);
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
    let removals: HashSet<&String> = actions.iter().filter_map(|a| if let Action::Remove { name, .. } = a { Some(name) } else { None }).collect();
    let going = |c: &Cont| c.leaving || removals.contains(&c.name);
    // an ended one that goes is as good as gone
    let left: Vec<&Cont> = conts.iter().filter(|c| c.running || !going(c)).collect();
    watch::doing("docker stats");
    let stats = container_stats(&left.iter().filter(|c| c.running).map(|c| c.name.as_str()).collect::<Vec<_>>());
    let mut view: Vec<RunnerView> = left
        .iter()
        .filter_map(|c| {
            let mut v = mem.tracks.get(&c.name)?.view(&c.name, if going(c) { "removing" } else { c.state() });
            (v.cpu_percent, v.mem_mb) = stats.get(&c.name).copied().unwrap_or_default();
            Some(v)
        })
        .chain(started)
        .collect();
    let supply = |scope: &str, profile: &str| {
        view.iter().filter(|v| v.scope == scope && v.profile == profile && matches!(v.state.as_str(), "starting" | "idle")).count()
    };
    let waiting = waiting_list(&cfg, &queued, supply);
    let here = view.iter().filter(|v| !matches!(v.state.as_str(), "done" | "error")).map(|v| v.scope.as_str()).collect::<Vec<_>>();
    load::demand(!cfg.paused && held_back(&cfg, &waiting, &here, &unbuilt));
    {
        // removed by hand while we were looking
        let h = store();
        view.retain(|v| mem.back.contains(&v.name) || !h.knows(&v.name));
    }
    view.sort_by(|a, b| a.name.cmp(&b.name));
    let mut s = shared();
    // a removal that has begun or ended since the plan
    for v in &mut view {
        if s.leaving.get(&v.name).is_some_and(|l| l.active) {
            v.state = "removing".into();
        }
    }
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
        if !mem.back.contains(&name) && store().knows(&name) {
            mem.tracks.remove(&name);
            continue;
        }
        let Some(tr) = mem.tracks.get(&name) else { continue };
        let exit = tr.exited.and_then(|(_, e)| e);
        let f = Found { name: name.clone(), running: false, scope: tr.scope.clone(), profile: tr.profile.clone(), setup: String::new(), slot: 0, created: None, exit, unborn: false };
        take_away(f, tr.view(&name, "done"), FINISHED, String::new(), false);
    }
}

/// Starts the background loop.
pub fn start() {
    watch::start();
    load::start();
    std::thread::spawn(|| {
        let mut mem = Memory::new();
        let mut budget = Budget::new(EVENT_LOOKS);
        loop {
            EVENT.store(false, Ordering::SeqCst);
            tick(&mut mem);
            watch::doing("");
            let wait = Duration::from_secs(config().poll_secs);
            let t = Instant::now();
            while t.elapsed() < wait && !KICK.swap(false, Ordering::SeqCst) {
                if EVENT.load(Ordering::SeqCst) && budget.take(Instant::now()) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
                sweep(&mut mem);
            }
        }
    });
}

/// Removes a runner by hand (the web UI's button); a running job is killed. Returns at once, the work goes on
/// in the background.
pub fn stop_runner(name: &str) -> Result<(), String> {
    let found = list_containers()?;
    let mut s = shared();
    let known = s.runners.iter().find(|v| v.name == name).cloned();
    let Some(f) = found.into_iter().find(|f| f.name == name) else {
        // only its error or its last state is still shown
        let n = s.broken.len();
        s.broken.retain(|(_, v)| v.name != name);
        s.runners.retain(|v| v.name != name);
        return if known.is_some() || s.broken.len() < n { Ok(()) } else { Err("unknown runner".into()) };
    };
    drop(s);
    let view = known.unwrap_or_else(|| Track::new(&f.scope, &f.profile, now()).view(name, "removing"));
    let view = RunnerView { started: f.created.unwrap_or(view.started), ..view };
    take_away(f, view, BY_HAND, String::new(), true);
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
            work: if gh.is_some_and(|(_, busy)| busy) { Work::Yes } else { Work::No },
            busy_ago: None,
            registered: gh.is_some(),
            unregistered_for: Duration::from_secs(age),
            idle_for: idle.map(Duration::from_secs),
            offline_for: None,
            profile: "base".into(),
            stale: false,
            leaving: false,
            held: false,
        }
    }

    fn job(scope: &str, profile: &str, since: u64) -> WaitJob {
        WaitJob { scope: scope.into(), profile: profile.into(), since, ..Default::default() }
    }

    fn spawn_of(scope: &str) -> Action {
        Action::Spawn { scope: scope.into(), profile: "base".into() }
    }

    /// So many jobs per scope, all of the same age.
    fn q(v: &[(&str, u32)]) -> Queue {
        v.iter().map(|(k, n)| (k.to_string(), vec![job(k, "base", 0); *n as usize])).collect()
    }

    /// Jobs per scope with their times.
    fn aged(v: &[(&str, &[u64])]) -> Queue {
        v.iter().map(|(s, t)| (s.to_string(), t.iter().map(|t| job(s, "base", *t)).collect())).collect()
    }

    fn started(a: &[Action]) -> Vec<&str> {
        a.iter().filter_map(|a| if let Action::Spawn { scope, .. } = a { Some(scope.as_str()) } else { None }).collect()
    }

    fn spawns(a: &[Action]) -> usize {
        a.iter().filter(|a| matches!(a, Action::Spawn { .. })).count()
    }

    #[test]
    fn a_failed_start_shows_the_end_of_the_output_and_waits_longer_each_time() {
        assert_eq!([1, 2, 3, 5, 6, 60].map(try_again_in), [15, 30, 60, 240, 300, 300]);
        let log = "2026-12-29T10:00:00.000000001Z Configuring\n2026-12-29T10:00:01.000000001Z \n2026-12-29T10:00:02.000000001Z   at x  \nno stamp here\n2026-12-29T10:00:03.000000001Z\n";
        assert_eq!(last_lines(log), ["Configuring", "  at x", "no stamp here"]);
        let long: String = (0..50).map(|n| format!("{n}\n")).collect();
        let l = last_lines(&long);
        assert_eq!((l.len(), l[0].as_str(), l[19].as_str()), (LAST_LINES, "30", "49"));
        assert!(last_lines("").is_empty());
    }

    #[test]
    fn events_go_to_the_right_target() {
        let mut c = Config { scopes: vec![Scope::org("acme"), Scope::repo("O/App"), Scope::repo("acme/own")], ..Default::default() };
        let to = |c: &Config, r: &str| scope_of_event(c, r).map(|s| s.path.clone());
        assert_eq!(to(&c, "o/app").as_deref(), Some("O/App"));
        assert_eq!((to(&c, "Acme/own").as_deref(), to(&c, "acme/other").as_deref()), (Some("acme/own"), Some("acme")));
        assert_eq!((to(&c, "o/other"), to(&c, "acme2/x")), (None, None));
        // the organization has a list; the one of another does not count
        c.watch_repos = vec!["other/x".into()];
        assert_eq!(to(&c, "acme/other").as_deref(), Some("acme"));
        c.watch_repos.push("acme/x".into());
        assert_eq!((to(&c, "acme/other"), to(&c, "acme/X").as_deref()), (None, Some("acme")));
    }

    #[test]
    fn many_events_do_not_use_up_githubs_limit() {
        let t = Instant::now();
        let mut b = Budget { rule: EVENT_LOOKS, left: EVENT_LOOKS.0, at: t };
        assert_eq!((0..100).filter(|_| b.take(t)).count(), 10);
        // an hour full of events, asked every half second
        assert_eq!((1..=7200).filter(|n| b.take(t + Duration::from_millis(500 * n))).count(), 180);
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
        assert_eq!(a, vec![spawn_of("o/a"), spawn_of("org")]);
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
        let list = |supply: &dyn Fn(&str) -> usize| waiting_list(&cfg(1), &queue, |s, _| supply(s)).iter().map(|j| j.since).collect::<Vec<_>>();
        assert_eq!(list(&|_| 0), [100, 200, 300, 400, 500]);
        assert_eq!(list(&|s| if s == "o/a" { 1 } else { 0 }), [200, 300, 400, 500]);
        assert_eq!(list(&|s| if s == "o/a" { 9 } else { 1 }), [400]);
        assert_eq!(
            serde_json::to_value(WaitJob { scope: "o/a".into(), repo: "o/a".into(), job: "build".into(), url: "u".into(), since: 7, profile: "go".into(), ..Default::default() }).unwrap(),
            json!({ "scope": "o/a", "repo": "o/a", "job": "build", "url": "u", "since": 7, "profile": "go" })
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
        let f = |name: &str, running, scope: &str, created, exit| Found { name: name.into(), running, scope: scope.into(), profile: "base".into(), setup: "".into(), slot: 0, created, exit, unborn: false };
        assert_eq!(
            v,
            [f("rm-a", true, "o/a", Some(1798538400), None), f("rm-b", false, "o/a", Some(1798538400), Some(137)), f("rm-c", false, "org", None, None), f("rm-e", false, "org", None, Some(-1))]
        );
        let v = parse_ps("rm-a|exited|o/a|2026-12-29 10:00:00 +0000 UTC|Exited (0) 2 seconds ago|node|0a1b|3\n");
        assert_eq!((v[0].profile.as_str(), v[0].setup.as_str(), v[0].slot, v[0].exit), ("node", "0a1b", 3, Some(0)));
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
            { "name": "build (1)", "status": "in_progress", "runner_name": "rm-1", "workflow_name": "CI", "html_url": "https://github.com/o/a/1", "labels": ["self-hosted"] },
            { "name": "other", "status": "in_progress", "runner_name": "GitHub Actions 2", "labels": ["ubuntu-latest"] },
            { "name": "build (2)", "status": "queued", "runner_name": null, "html_url": "https://github.com/o/a/2", "created_at": "2026-12-29T10:00:00Z", "labels": ["self-hosted", "linux"] },
            { "name": "build (3)", "status": "queued", "html_url": "https://github.com/o/a/3", "labels": ["self-hosted"] },
            { "name": "gpu", "status": "queued", "labels": ["self-hosted", "gpu"] },
        ] });
        let names: HashSet<String> = ["rm-1".to_string(), "rm-2".to_string()].into();
        assert_eq!(jobs_of("o/a", &jobs, &names), [("rm-1".to_string(), Job { name: "build (1)".into(), repo: "o/a".into(), url: "https://github.com/o/a/1".into(), workflow: "CI".into() })]);
        let w = queued_jobs("o", "o/a", &json!({ "created_at": "2026-12-29T09:00:00Z" }), &jobs, &cfg(1).routes("o/a"));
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
    fn a_lower_maximum_lets_idle_runners_go() {
        let of = |n: &str, idle| cont(n, "o/a", true, Some((true, false)), Some(idle), 999);
        let busy = |n: &str| cont(n, "o/a", true, Some((true, true)), None, 999);
        let goes = |n: &str| Action::Remove { name: n.into(), reason: OVER };
        let none = HashSet::new();
        // not all have to: the longest idle first
        let all = [busy("b"), of("i1", 5), of("i2", 20)];
        assert_eq!(plan(&cfg(3), &all, &q(&[]), &none), []);
        assert_eq!(plan(&cfg(2), &all, &q(&[]), &none), [goes("i2")]);
        assert_eq!(plan(&cfg(1), &all, &q(&[("o/a", 9)]), &none), [goes("i2"), goes("i1")]);
        // jobs run to their end, and nothing starts before there are fewer
        assert_eq!(plan(&cfg(1), &[busy("b"), busy("c")], &q(&[("o/a", 9)]), &none), []);
        // one is on its way out already
        let half = [busy("b"), Cont { leaving: true, ..of("i1", 5) }, of("i2", 20)];
        assert_eq!(plan(&cfg(2), &half, &q(&[]), &none), []);
        // one nobody waits for goes before the one a job waits for
        let two = [of("i1", 20), Cont { scope: "org".into(), ..of("i2", 5) }];
        assert_eq!(plan(&cfg(1), &two, &q(&[("o/a", 1)]), &none), [goes("i2")]);
    }

    #[test]
    fn only_the_limit_holds_jobs_back() {
        let wait = |n: usize, scope: &str| vec![WaitJob { scope: scope.into(), profile: "base".into(), ..Default::default() }; n];
        let none = HashSet::new();
        assert!(held_back(&cfg(2), &wait(1, "o/a"), &["o/a", "org"], &none));
        // there is room, or nobody waits
        assert!(!held_back(&cfg(3), &wait(1, "o/a"), &["o/a", "org"], &none));
        assert!(!held_back(&cfg(2), &[], &["o/a", "org"], &none));
        // the target's own maximum, a target that is off, an image that is not there
        let own = with(2, "o/a", ScopeSettings { max_runners: Some(1), ..Default::default() });
        assert!(!held_back(&own, &wait(5, "o/a"), &["o/a", "org"], &none));
        assert!(held_back(&own, &wait(1, "org"), &["o/a", "org"], &none));
        let off = with(2, "o/a", ScopeSettings { enabled: false, ..Default::default() });
        assert!(!held_back(&off, &wait(5, "o/a"), &["org", "org"], &none));
        assert!(!held_back(&cfg(2), &wait(5, "o/a"), &["org", "org"], &[("o/a".to_string(), "base".to_string())].into()));
    }

    #[test]
    fn the_maximum_is_a_number_or_auto() {
        let set = |v: &str| {
            let mut c = Config::default();
            c.set_max(v);
            (c.auto_max.enabled, c.max_runners)
        };
        assert_eq!((set("7"), set("auto"), set("AUTO"), set("x")), ((false, 7), (true, 3), (true, 3), (false, 3)));
        let auto = |min, max| Config { auto_max: AutoMax { enabled: true, min, max }, ..Config::default() }.validate();
        assert!(auto(1, 8).is_ok() && auto(4, 4).is_ok());
        assert!(auto(0, 8).is_err() && auto(5, 4).is_err() && auto(1, 65).is_err());
    }

    /// Every reason to remove a running container, against every sign of a job.
    #[test]
    fn nothing_removes_a_runner_that_may_have_a_job() {
        let long = Duration::from_secs(99_999);
        let idle = cont("n", "o/a", true, Some((true, false)), Some(99_999), 99_999);
        let reasons = [
            (IDLE, idle.clone()),
            (STALE, Cont { stale: true, idle_for: Some(Duration::ZERO), ..idle.clone() }),
            (OFFLINE, Cont { gh: Some((false, false)), idle_for: None, offline_for: Some(long), ..idle.clone() }),
            (REGISTRATION_LOST, Cont { gh: None, idle_for: None, ..idle.clone() }),
            (NEVER_REGISTERED, Cont { gh: None, registered: false, idle_for: None, ..idle.clone() }),
            // a job of another target needs its place
            (REPLACED, Cont { idle_for: Some(Duration::ZERO), ..idle.clone() }),
        ];
        let mut off = cfg(1);
        off.scope_settings.insert("o/a".into(), ScopeSettings { enabled: false, ..Default::default() });
        let configs = [cfg(1), Config { paused: true, ..cfg(1) }, off, Config { scopes: vec![Scope::org("org")], ..cfg(1) }];
        for (reason, c) in reasons {
            let queue = q(&[("org", 1)]);
            let gone = Action::Remove { name: "n".into(), reason };
            assert_eq!(plan(&configs[0], &[c.clone()], &queue, &HashSet::new()), [gone], "{reason}");
            let signs = [
                Cont { gh: Some((true, true)), ..c.clone() },
                Cont { gh: Some((false, true)), ..c.clone() },
                Cont { work: Work::Yes, ..c.clone() },
                Cont { work: Work::Unknown, ..c.clone() },
                Cont { busy_ago: Some(BUSY_HOLD - Duration::from_secs(1)), ..c.clone() },
            ];
            for cfg in &configs {
                for sign in &signs {
                    assert_eq!(plan(cfg, &[sign.clone()], &queue, &HashSet::new()), [], "{reason} {sign:?}");
                }
                // GitHub could not be read
                assert_eq!(plan(cfg, &[c.clone()], &queue, &["o/a".to_string()].into()), [], "{reason}");
            }
            // a while after its job it is one like the others
            let after = Cont { busy_ago: Some(BUSY_HOLD), ..c };
            assert_eq!(plan(&configs[0], &[after], &queue, &HashSet::new()).len(), 1, "{reason}");
        }
    }

    #[test]
    fn one_public_repository_makes_a_target_public() {
        let of = |repos: &[&str]| {
            let repos: Vec<String> = repos.iter().map(|r| r.to_string()).collect();
            visibility(&repos, |r| match r { "o/open" => Some(true), "o/closed" => Some(false), _ => None })
        };
        let public = |repos: &[&str]| Some(Visibility { public: !repos.is_empty(), repos: repos.iter().map(|r| r.to_string()).collect() });
        assert_eq!(of(&["o/open"]), public(&["o/open"]));
        assert_eq!(of(&["o/closed"]), public(&[]));
        assert_eq!(of(&["o/closed", "o/open", "o/unknown"]), public(&["o/open"]));
        // not called private as long as one is not known
        assert_eq!((of(&["o/closed", "o/unknown"]), of(&[])), (None, None));
        assert_eq!(gh::is_public(&json!({ "private": false })), Some(true));
        assert_eq!((gh::is_public(&json!({ "private": true })), gh::is_public(&json!({}))), (Some(false), None));
    }

    #[test]
    fn a_job_shows_in_the_processes() {
        let top = "PID                 COMMAND\n4242                /usr/bin/dumb-init /bin/bash /entrypoint.sh\n4300                ./bin/Runner.Listener run --startuptype service\n";
        assert_eq!(work_of(top), Some(Work::No));
        assert_eq!(work_of(&format!("{top}4400                /actions-runner/bin/Runner.Worker spawnclient 123 126\n")), Some(Work::Yes));
        // no process at all cannot be true
        assert_eq!((work_of(""), work_of("PID                 COMMAND\n")), (None, None));
        let c = Cont { work: Work::Yes, ..cont("n", "o/a", true, None, None, 10) };
        // working although GitHub does not list it: no help for a waiting job
        assert_eq!(c.state(), "busy");
        assert_eq!(plan(&cfg(2), &[c], &q(&[("o/a", 1)]), &HashSet::new()), [spawn_of("o/a")]);
    }

    #[test]
    fn exited_and_never_registered_containers_are_removed() {
        let c = [cont("x", "o/a", false, None, None, 5), cont("n", "o/a", true, None, None, 181), cont("w", "o/a", true, None, None, 30)];
        let a = plan(&cfg(3), &c, &q(&[]), &HashSet::new());
        assert_eq!(a.len(), 2);
    }

    #[test]
    fn a_runner_that_stays_offline_does_not_hold_up_its_job() {
        let off = |secs| Cont { offline_for: Some(Duration::from_secs(secs)), ..cont("n", "o/a", true, Some((false, false)), None, secs) };
        let of = |c: Cont| plan(&cfg(3), &[c], &q(&[("o/a", 1)]), &HashSet::new());
        assert_eq!(of(off(60)), []);
        assert_eq!(of(off(300)), [Action::Remove { name: "n".into(), reason: OFFLINE }, spawn_of("o/a")]);
    }

    #[test]
    fn says_when_github_does_not_assign_a_job() {
        let c = [cont("n", "o/a", true, Some((true, false)), Some(200), 300)];
        let q = |profile: &str, since: u64| Queue::from([("o/a".to_string(), vec![WaitJob { job: "build".into(), ..job("o/a", profile, since) }])]);
        assert!(matches!(&not_taken(&c, &q("base", 1000), 1200)[..], [(s, e)] if s == "o/a" && e.contains("„build“") && e.contains("runner group")));
        // it has just begun to wait, or for another profile, or the runner has only just come
        assert!(not_taken(&c, &q("base", 1000), 1100).is_empty() && not_taken(&c, &q("node", 1000), 1200).is_empty());
        assert!(not_taken(&[cont("n", "o/a", true, Some((true, false)), Some(20), 300)], &q("base", 1000), 1200).is_empty());
        assert!(not_taken(&[cont("n", "o/a", true, Some((true, true)), None, 300)], &q("base", 1000), 1200).is_empty());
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
        let of = |c: &Config, v: &[&str]| c.routes("o/a").profile(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>()).map(String::from);
        let is = |p: &str| Some(p.to_string());
        let plain = cfg(1);
        assert_eq!((of(&plain, &["self-hosted"]), of(&plain, &["self-hosted", "Linux", "docker"])), (is("base"), is("base")));
        assert_eq!((of(&plain, &["self-hosted", "gpu"]), of(&plain, &["ubuntu-latest"]), of(&plain, &["node"])), (None, None, None));
        // a profile there is, but not here: no runner without it may take the job
        assert_eq!(of(&plain, &["self-hosted", "node"]), is(""));

        let c = attached(Some("node"), &[("rust", "Rust"), ("node-rust", "both"), ("base", "plain")]);
        assert_eq!(c.validate(), Ok(()));
        assert_eq!((of(&c, &["self-hosted", "docker"]), of(&c, &["self-hosted", "docker", "NODE"])), (is("node"), is("node")));
        assert_eq!((of(&c, &["self-hosted", "rust"]), of(&c, &["both", "docker", "self-hosted"]), of(&c, &["self-hosted", "plain"])), (is("rust"), is("node-rust"), is("base")));
        // "self-hosted" is not needed when all the others are ours
        assert_eq!((of(&c, &["Rust"]), of(&c, &["linux", "docker"]), of(&c, &["node"])), (is("rust"), is("node"), is("node")));
        assert_eq!((of(&c, &["rust", "gpu"]), of(&c, &["go"]), of(&c, &[])), (None, None, None));
        // two profiles, the id where the label is another one, and labels of others
        assert_eq!((of(&c, &["self-hosted", "node", "rust"]), of(&c, &["self-hosted", "node-rust"])), (is(""), is("")));
        assert_eq!((of(&c, &["self-hosted", "rust", "gpu"]), of(&c, &["self-hosted", "go", "gpu"])), (None, None));
    }

    /// o/a with this default and these (profile, label).
    fn attached(default: Option<&str>, list: &[(&str, &str)]) -> Config {
        let profiles = list.iter().map(|(id, label)| Attached { id: id.to_string(), label: label.to_string() }).collect();
        with(3, "o/a", ScopeSettings { profile: default.map(String::from), profiles, ..Default::default() })
    }

    #[test]
    fn a_runner_has_the_label_of_its_profile_only() {
        let c = attached(Some("node"), &[("rust", "rust"), ("base", "plain")]);
        assert_eq!(c.attached("o/a").iter().map(|(i, l)| (i.as_str(), l.as_deref().unwrap_or("-"))).collect::<Vec<_>>(), [("node", "node"), ("rust", "rust"), ("base", "plain")]);
        assert_eq!((c.runner_labels("o/a", "node"), c.runner_labels("o/a", "rust")), (vec!["docker".to_string(), "node".into()], vec!["docker".to_string(), "rust".into()]));
        // the base image as default has none, so it gets no job that asks for a profile
        assert_eq!(cfg(1).runner_labels("o/a", "base"), ["docker"]);
        // the default's label can be another one
        assert_eq!(attached(Some("node"), &[("node", "js")]).runner_labels("o/a", "node"), ["docker", "js"]);
        // the preset "docker" as in settings from before: its id is a general label already
        assert_eq!(attached(Some("docker"), &[]).attached("o/a"), [("docker".to_string(), None)]);

        for (default, list) in [
            (None, vec![("rust", "docker")]),
            (None, vec![("rust", "Self-Hosted")]),
            (None, vec![("rust", "x64")]),
            (None, vec![("rust", "")]),
            (None, vec![("rust", "a b")]),
            (None, vec![("rust", "a,b")]),
            (None, vec![("rust", "a"), ("node", "A")]),
            (None, vec![("rust", "a"), ("rust", "b")]),
            (None, vec![("gone", "a")]),
            (Some("node"), vec![("rust", "node")]),
        ] {
            assert!(attached(default, &list).validate().is_err(), "{default:?} {list:?}");
        }
        assert_eq!(attached(Some("node"), &[("rust", "node"), ("node", "js")]).validate(), Ok(()));
    }

    #[test]
    fn every_profile_gets_the_runners_its_jobs_need() {
        let c = attached(Some("node"), &[("rust", "rust"), ("node-rust", "node-rust")]);
        let at = |profile: &str| Action::Spawn { scope: "o/a".into(), profile: profile.into() };
        let runner = |name: &str, profile: &str, gh, idle| Cont { profile: profile.into(), ..cont(name, "o/a", true, gh, idle, 100) };
        let queue = |jobs: &[(&str, u64)]| -> Queue { [("o/a".to_string(), jobs.iter().map(|(p, t)| job("o/a", p, *t)).collect())].into() };
        let none = HashSet::new();
        // first in, first out over the profiles; three places
        let all = queue(&[("node", 40), ("rust", 10), ("node-rust", 20), ("rust", 30)]);
        assert_eq!(plan(&c, &[], &all, &none), [at("rust"), at("node-rust"), at("rust")]);
        // an idle or starting runner only helps its own profile
        let some = [runner("n", "node", Some((true, false)), Some(5)), runner("r", "rust", None, None)];
        assert_eq!(plan(&c, &some, &all, &none), [at("node-rust")]);
        assert_eq!(waiting_list(&c, &all, |_, p| (p == "rust") as usize).iter().map(|j| j.since).collect::<Vec<_>>(), [20, 30, 40]);
        // the target's own maximum counts over its profiles
        let mut two = c.clone();
        two.scope_settings.get_mut("o/a").unwrap().max_runners = Some(2);
        assert_eq!(plan(&two, &[], &all, &none), [at("rust"), at("node-rust")]);

        // only the image that is missing is built, the others go on
        let unbuilt: HashSet<Place> = [("o/a".to_string(), "rust".to_string())].into();
        let build = Action::Build { scope: "o/a".into(), profile: "rust".into() };
        assert_eq!(super::plan(&c, &[], &all, &none, &unbuilt), [build, at("node-rust"), at("node")]);

        // an idle one of another profile goes after its time, although jobs wait at the target
        let old = [runner("n", "node", Some((true, false)), Some(61))];
        assert_eq!(plan(&c, &old, &queue(&[("rust", 1)]), &none), [Action::Remove { name: "n".into(), reason: IDLE }, at("rust")]);
    }

    #[test]
    fn an_idle_runner_makes_room_for_another_profile() {
        let c = Config { max_runners: 2, ..attached(Some("node"), &[("rust", "rust")]) };
        let runner = |name: &str, scope: &str, profile: &str, busy, idle| Cont { profile: profile.into(), ..cont(name, scope, true, Some((true, busy)), idle, 100) };
        let queue = |scope: &str, jobs: &[&str]| -> Queue { [(scope.to_string(), jobs.iter().map(|p| job(scope, p, 1)).collect())].into() };
        let goes = |name: &str| Action::Remove { name: name.into(), reason: REPLACED };
        let rust = Action::Spawn { scope: "o/a".into(), profile: "rust".into() };
        let none = HashSet::new();
        let two = [runner("a", "o/a", "node", false, Some(5)), runner("b", "o/a", "node", false, Some(9))];
        // the longest idle one, and only as many as needed
        assert_eq!(plan(&c, &two, &queue("o/a", &["rust"]), &none), [goes("b")]);
        // it is on its way: no second one goes for the same job, but one for another
        let mut later = two.clone();
        later[1].leaving = true;
        assert_eq!(plan(&c, &later, &queue("o/a", &["rust"]), &none), []);
        assert_eq!(plan(&c, &later, &queue("o/a", &["rust", "rust"]), &none), [goes("a")]);
        assert_eq!(plan(&c, &later[..1], &queue("o/a", &["rust"]), &none), [rust]);
        // docker did not remove it: another one, not this one again and again
        (later[1].leaving, later[1].held) = (false, true);
        assert_eq!(plan(&c, &later, &queue("o/a", &["rust"]), &none), [goes("a")]);
        // one of them has a job coming
        assert_eq!(plan(&c, &two, &queue("o/a", &["rust", "node"]), &none).len(), 1);
        assert!(plan(&c, &two, &queue("o/a", &["node", "node", "rust"]), &none).is_empty());
        // busy ones stay
        let busy = [runner("a", "o/a", "node", true, None), runner("b", "o/a", "rust", true, None)];
        assert!(plan(&c, &busy, &queue("o/a", &["rust"]), &none).is_empty());
        // for another target too
        assert_eq!(plan(&c, &two, &queue("org", &["base"]), &none), [goes("b")]);
        // at the target's own maximum only one of its own
        let mut own = Config { max_runners: 5, ..c.clone() };
        own.scope_settings.get_mut("o/a").unwrap().max_runners = Some(1);
        let mixed = [runner("a", "o/a", "node", true, None), runner("b", "org", "base", false, Some(9))];
        assert!(plan(&own, &mixed, &queue("o/a", &["rust"]), &none).is_empty());
        // over a lowered maximum: no new one for the one that goes
        assert!(started(&plan(&Config { max_runners: 1, ..c.clone() }, &two, &queue("o/a", &["rust"]), &none)).is_empty());
        // the image is not there: nobody has to go yet
        let unbuilt: HashSet<Place> = [("o/a".to_string(), "rust".to_string())].into();
        assert_eq!(super::plan(&c, &two, &queue("o/a", &["rust"]), &none, &unbuilt).len(), 1);
    }

    #[test]
    fn a_runner_of_other_settings_takes_no_more_jobs() {
        let stale = |gh, registered| Cont { stale: true, registered, ..cont("s", "o/a", true, gh, None, 100) };
        let none = HashSet::new();
        let goes = || Action::Remove { name: "s".into(), reason: STALE };
        // idle: at once, although jobs wait; they get a new one
        let idle = [stale(Some((true, false)), true)];
        assert_eq!(plan(&cfg(1), &idle, &q(&[("o/a", 1)]), &none), [goes()]);
        // it still has the only place; the next one starts when it is gone
        let leaving = [Cont { leaving: true, ..stale(Some((true, false)), true) }];
        assert_eq!(plan(&cfg(1), &leaving, &q(&[("o/a", 1)]), &none), []);
        assert_eq!(plan(&cfg(1), &[], &q(&[("o/a", 1)]), &none), [spawn_of("o/a")]);
        assert_eq!(plan(&cfg(2), &idle, &q(&[("o/a", 1)]), &none), [goes(), spawn_of("o/a")]);
        assert_eq!(plan(&Config { paused: true, ..cfg(1) }, &idle, &q(&[]), &none), [goes()]);
        // never with a job, nor when GitHub does not say that it has none: offline, finishing one, not listed
        // (starting, or this manager was restarted and has not seen it before)
        for c in [stale(Some((true, true)), true), stale(Some((false, true)), true), stale(Some((false, false)), true), stale(None, true), stale(None, false)] {
            assert!(plan(&cfg(1), std::slice::from_ref(&c), &q(&[("o/a", 1)]), &none).is_empty(), "{:?} {}", c.gh, c.registered);
        }
        // one that never registers goes after the usual time
        let lost = Cont { unregistered_for: REGISTER_GRACE + Duration::from_secs(1), ..stale(None, false) };
        assert_eq!(plan(&cfg(1), &[lost], &q(&[]), &none), [Action::Remove { name: "s".into(), reason: NEVER_REGISTERED }]);
        assert!(plan(&cfg(1), &[stale(Some((true, false)), true)], &q(&[]), &["o/a".to_string()].into()).is_empty());
        // the one that is finishing is no help for the waiting job
        assert_eq!(plan(&cfg(2), &[stale(None, true)], &q(&[("o/a", 1)]), &none), [spawn_of("o/a")]);
        assert_eq!(plan(&cfg(1), &[stale(Some((true, false)), true)], &q(&[]), &none), [goes()]);
    }

    #[test]
    fn docker_access_is_a_matter_of_the_target() {
        let c = |global, own| Config { mount_docker_sock: global, ..with(3, "o/a", ScopeSettings { mount_docker_sock: own, ..Default::default() }) };
        let is = |c: Config| (c.docker_sock_for("o/a"), c.docker_sock_for("org"));
        assert_eq!((is(c(false, None)), is(c(false, Some(true)))), ((false, false), (true, false)));
        assert_eq!((is(c(true, None)), is(c(true, Some(false)))), ((true, true), (false, true)));
        // settings from before: the global value counts
        let old: Config = serde_json::from_str(r#"{"mount_docker_sock":true,"scope_settings":{"o/a":{"profile":"node"}}}"#).unwrap();
        assert!(old.docker_sock_for("o/a"));
        // the same as the global value is no change for the runners
        assert_eq!(c(true, None).setup_of("o/a", "base"), c(false, Some(true)).setup_of("o/a", "base"));
    }

    #[test]
    fn runners_of_a_target_have_different_places_in_the_cache() {
        assert_eq!((free_slot(&[]), free_slot(&[0, 1, 3]), free_slot(&[2, 1])), (1, 2, 3));
        let env = |slot| cfg(1).cache_env("node", slot).into_iter().filter(|(k, _)| k.starts_with("NX_")).map(|(_, v)| v).collect::<Vec<_>>();
        assert_eq!(env(2), ["/cache/nx/2/cache", "/cache/nx/2/data"]);
        // a profile may say otherwise
        let own = Profile { env: [("NX_CACHE_DIRECTORY".to_string(), "/x".to_string())].into(), ..Default::default() };
        let c = Config { profiles: [("mine".to_string(), own)].into(), ..cfg(1) };
        assert_eq!(c.cache_env("mine", 1).iter().filter(|(k, _)| k.starts_with("NX_")).count(), 1);
    }

    #[test]
    fn changed_settings_are_noticed() {
        let c = attached(Some("mine"), &[("rust", "rust")]);
        let c = Config { profiles: [("mine".to_string(), Profile { includes: vec!["part".into()], ..Default::default() }), ("part".to_string(), Profile::default())].into(), ..c };
        assert_eq!(c.validate(), Ok(()));
        let (mine, rust) = (c.setup_of("o/a", "mine").unwrap(), c.setup_of("o/a", "rust").unwrap());
        assert_ne!(mine, rust);
        let after = |f: &dyn Fn(&mut Config)| {
            let mut n = c.clone();
            f(&mut n);
            (n.setup_of("o/a", "mine").as_ref() == Some(&mine), n.setup_of("o/a", "rust").as_ref() == Some(&rust))
        };
        fn own(c: &mut Config) -> &mut ScopeSettings {
            c.scope_settings.get_mut("o/a").unwrap()
        }
        // what has nothing to do with the containers
        assert_eq!(after(&|c| (c.max_runners, c.paused, c.idle_timeout_secs) = (9, true, 99)), (true, true));
        assert_eq!(after(&|c| c.profiles.get_mut("mine").unwrap().label = "Name".into()), (true, true));
        // another default: both are still there, with their labels
        assert_eq!(after(&|c| (own(c).profile, own(c).profiles[0].id, own(c).profiles[0].label) = (Some("rust".into()), "mine".into(), "mine".into())), (true, true));
        // the recipe, also of an included profile
        assert_eq!(after(&|c| c.profiles.get_mut("part").unwrap().setup = "x".into()), (false, true));
        // detached, another label, another image, other general settings
        assert_eq!(after(&|c| own(c).profiles.clear()), (true, false));
        assert_eq!(after(&|c| own(c).profile = None), (false, true));
        assert_eq!(after(&|c| own(c).profiles[0].label = "rs".into()), (true, false));
        for f in [
            (&|c: &mut Config| own(c).image = Some("me/r:1".into())) as &dyn Fn(&mut Config),
            &|c| c.image = "me/r:1".into(),
            &|c| c.labels = "big".into(),
            &|c| c.mount_docker_sock = true,
            &|c| own(c).mount_docker_sock = Some(true),
            &|c| c.cache.enabled = false,
            &|c| c.scopes.clear(),
        ] {
            assert_eq!(after(f), (false, false));
        }
        // a base image runner from before the target had a profile, or from an earlier version
        assert!(c.setup_of("o/a", "base").is_none() && cfg(1).setup_of("o/a", "base").is_some_and(|s| !s.is_empty()));
    }

    fn with(max: u32, scope: &str, s: ScopeSettings) -> Config {
        Config { scope_settings: [(scope.to_string(), s)].into(), ..cfg(max) }
    }

    #[test]
    fn a_scope_has_its_own_maximum_below_the_global_one() {
        let c = with(4, "o/a", ScopeSettings { max_runners: Some(2), ..Default::default() });
        let count = |a: &[Action], s: &str| a.iter().filter(|a| matches!(a, Action::Spawn { scope, .. } if scope == s)).count();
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
        assert_eq!(plan(&c, &[], &q(&[("o/a", 2), ("org", 1)]), &HashSet::new()), vec![spawn_of("org")]);
        let run = |state, idle| plan(&c, &[cont("r", "o/a", true, Some(state), idle, 999)], &q(&[("o/a", 2)]), &HashSet::new());
        assert_eq!(run((true, false), Some(61)).len(), 1);
        assert!(run((true, false), Some(59)).is_empty());
        assert!(run((true, true), None).is_empty());
    }

    #[test]
    fn a_scope_has_its_own_labels_and_image() {
        let c = with(3, "o/a", ScopeSettings { labels: Some("GPU, big".into()), image: Some("me/r:1".into()), ..Default::default() });
        let ours = |scope: &str, l: &str| c.routes(scope).profile(&["self-hosted".to_string(), l.to_string()]).is_some_and(|p| p == "base");
        assert!(ours("o/a", "gpu") && !ours("o/a", "docker") && ours("org", "docker") && !ours("org", "gpu"));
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
        assert_eq!((old.max_runners, old.auto_max.enabled, old.scope_settings.len()), (5, false, 0));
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
        let unbuilt: HashSet<Place> = [("o/a".to_string(), "base".to_string())].into();
        let queue = aged(&[("o/a", &[1, 2]), ("org", &[3])]);
        let a = super::plan(&cfg(1), &[], &queue, &HashSet::new(), &unbuilt);
        assert_eq!(a, [Action::Build { scope: "o/a".into(), profile: "base".into() }, spawn_of("org")]);
        // nothing waits, or no runner would start anyway: nothing to build
        assert!(super::plan(&cfg(1), &[], &q(&[]), &HashSet::new(), &unbuilt).is_empty());
        assert!(super::plan(&Config { paused: true, ..cfg(1) }, &[], &queue, &HashSet::new(), &unbuilt).is_empty());
        let off = with(1, "o/a", ScopeSettings { enabled: false, ..Default::default() });
        assert_eq!(super::plan(&off, &[], &queue, &HashSet::new(), &unbuilt), [spawn_of("org")]);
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
        assert_eq!((cfg(3).profile_for("o/a"), cfg(3).recipe_for("o/a", "base"), c("base", None).recipe_for("o/a", "base")), ("base", None, None));
        assert_eq!(c("node", None).image_of("org", "base"), Config::default().image);
        // the target's own image makes its own variant of the profile
        let (usual, special) = (c("node", None), c("node", Some("me/r:1")));
        assert_ne!(usual.recipe_for("o/a", "node"), special.recipe_for("o/a", "node"));
        assert_eq!(special.recipes_of("node"), [special.recipe_for("o/a", "node").unwrap()]);
        assert_eq!(cfg(3).recipes_of("node"), usual.recipes_of("node"));
        assert!(usual.recipes_of("base").is_empty() && usual.recipes_of("gone").is_empty());
        // the shared target folder only for Rust; a variable of the profile stays
        let has = |c: Config, k: &str| c.cache_env(c.profile_for("o/a"), 1).iter().any(|(n, _)| *n == k);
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
        assert_eq!((c.image_for("o/a"), c.image_of("o/a", "base").as_str()), ("me/own:1", "me/own:1"));
        // own profiles whose id is a preset's by now
        let c = parse_config(
            r#"{"scopes":[{"kind":"repo","path":"o/a"}],"profiles":{"go":{"apt":["jq"]},"go-custom":{"includes":["go"]}},"scope_settings":{"o/a":{"profile":"go","profiles":[{"id":"go","label":"golang"}]}}}"#,
        )
        .unwrap();
        assert_eq!((c.profile_for("o/a"), c.profiles["go-custom-2"].label.as_str()), ("go-custom-2", "go"));
        assert_eq!((c.profiles["go-custom-2"].apt.join(","), c.profiles["go-custom"].includes.join(",")), ("jq".into(), "go-custom-2".into()));
        assert_eq!(c.attached("o/a"), [("go-custom-2".to_string(), Some("golang".to_string()))]);
        assert!(c.profiles.len() == 2 && parse_config("{\"max_runners\":0}").is_none());
        // partial entries
        let c: Config = serde_json::from_str(r#"{"cache":{"max_gb":3},"profiles":{"x":{"apt":["jq"]}}}"#).unwrap();
        assert_eq!((c.cache.max_gb, c.cache.auto_clean, c.profiles["x"].apt.len()), (3, true, 1));
    }
}
