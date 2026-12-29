//! Server mode: runners as Docker containers, started when jobs wait and removed when idle.
//!
//! Every poll the loop reads the queued jobs of the watched repositories/organizations (through
//! `gh`), the managed containers (`docker`, found by their label) and the runners GitHub knows,
//! and `plan` turns that into "start N runners" / "remove this one". Runners are ephemeral: a
//! container takes one job and exits. The registration token reaches the container through its
//! environment, never through a command line, a log or this module's state.

use crate::gh::{self, Scope};
use crate::sys;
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
/// A container that has not registered with GitHub after this long is broken.
const REGISTER_GRACE: Duration = Duration::from_secs(180);
const MAX_RUNNERS_CEILING: u32 = 64;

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
        }
    }
}

fn safe_chars(s: &str, extra: &str) -> bool {
    s.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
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
        if self.image.trim().is_empty() || !safe_chars(&self.image, "._:/@-") {
            return Err("Ungültiges Image / invalid image".into());
        }
        if !safe_chars(&self.labels, "._,- ") {
            return Err("Ungültige Labels / invalid labels".into());
        }
        if !(1..=MAX_RUNNERS_CEILING).contains(&self.max_runners) {
            return Err(format!("max_runners: 1-{MAX_RUNNERS_CEILING}"));
        }
        if !(30..=86_400).contains(&self.idle_timeout_secs) {
            return Err("idle_timeout_secs: 30-86400".into());
        }
        if !(15..=600).contains(&self.poll_secs) {
            return Err("poll_secs: 15-600".into());
        }
        Ok(())
    }

    /// The runner labels as the runner is configured (without the ones it always has).
    fn label_list(&self) -> Vec<String> {
        self.labels.split(',').map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
    }

    /// The labels a job may ask for to be served by our runners.
    fn served_labels(&self) -> HashSet<String> {
        let arch = if std::env::consts::ARCH == "aarch64" { "arm64" } else { "x64" };
        let mut set: HashSet<String> = ["self-hosted", "linux", arch].iter().map(|s| s.to_string()).collect();
        set.extend(self.label_list().into_iter().map(|l| l.to_lowercase()));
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
    kick();
    Ok(st.login)
}

pub fn logout() {
    gh::set_token(None);
    let _ = std::fs::remove_file(token_path());
    kick();
}

#[cfg(unix)]
fn write_private(p: &std::path::Path, text: &str) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(p).map_err(|e| e.to_string())?;
    f.write_all(text.as_bytes()).map_err(|e| e.to_string())
}

#[cfg(not(unix))]
fn write_private(p: &std::path::Path, text: &str) -> Result<(), String> {
    std::fs::write(p, text).map_err(|e| e.to_string())
}

fn load_config() -> Config {
    match std::fs::read_to_string(config_path()) {
        Ok(s) => serde_json::from_str(&s).ok().filter(|c: &Config| c.validate().is_ok()).unwrap_or_default(),
        Err(_) => Config::from_env(),
    }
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
    /// Since when the container is known.
    pub age: Duration,
    /// What GitHub says about the runner of this name: (online, busy). `None` = not registered.
    pub gh: Option<(bool, bool)>,
    /// How long it has been idle (registered, online, no job).
    pub idle_for: Option<Duration>,
}

impl Cont {
    fn state(&self) -> &'static str {
        match self.gh {
            _ if !self.running => "exited",
            Some((_, true)) => "busy",
            Some((true, false)) => "idle",
            _ => "starting",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Remove { name: String, reason: &'static str },
    Spawn { scope: String },
}

/// What to do now. `queued` are the waiting jobs per scope path; scopes in `failed` could not be
/// read this time: their runners stay as they are and they get no new ones.
pub fn plan(cfg: &Config, conts: &[Cont], queued: &BTreeMap<String, u32>, failed: &HashSet<String>) -> Vec<Action> {
    let mut actions = Vec::new();
    let mut alive: Vec<&Cont> = Vec::new();
    for c in conts {
        let is_failed = failed.contains(&c.scope);
        let q = queued.get(&c.scope).copied().unwrap_or(0);
        if !c.running {
            actions.push(Action::Remove { name: c.name.clone(), reason: "fertig / finished" });
        } else if is_failed {
            alive.push(c);
        } else if c.gh.is_none() && c.age > REGISTER_GRACE {
            actions.push(Action::Remove { name: c.name.clone(), reason: "nicht bei GitHub angemeldet / never registered" });
        } else if q == 0 && c.idle_for.is_some_and(|d| d >= Duration::from_secs(cfg.idle_timeout_secs)) {
            actions.push(Action::Remove { name: c.name.clone(), reason: "Leerlauf / idle" });
        } else {
            alive.push(c);
        }
    }
    if cfg.paused {
        return actions;
    }
    let mut room = (cfg.max_runners as usize).saturating_sub(alive.len());
    for s in &cfg.scopes {
        if failed.contains(&s.path) || room == 0 {
            continue;
        }
        let waiting = queued.get(&s.path).copied().unwrap_or(0) as usize;
        // starting and idle runners will take a waiting job; busy ones will not
        let supply = alive.iter().filter(|c| c.scope == s.path && c.state() != "busy").count();
        let n = waiting.saturating_sub(supply).min(room);
        for _ in 0..n {
            actions.push(Action::Spawn { scope: s.path.clone() });
        }
        room -= n;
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
    pub state: String,
    pub idle_secs: Option<u64>,
    pub age_secs: u64,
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
    queued: BTreeMap<String, u32>,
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

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn event(level: &'static str, msg: impl Into<String>) {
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

pub fn set_config(c: Config) -> Result<(), String> {
    c.validate()?;
    save_config(&c)?;
    shared().cfg = c;
    kick();
    Ok(())
}

pub fn snapshot() -> Value {
    let s = shared();
    json!({
        "config": s.cfg,
        "runners": s.runners,
        "queued": s.queued,
        "events": s.events,
        "docker": { "ok": s.docker_ok, "detail": s.docker_detail },
        "errors": s.errors,
        "last_tick": s.last_tick,
        "now": now(),
    })
}

// ---- docker ------------------------------------------------------------------------------

fn docker() -> std::process::Command {
    sys::hidden("docker")
}

/// The managed containers: (name, running, scope).
fn list_containers() -> Result<Vec<(String, bool, String)>, String> {
    let mut c = docker();
    c.args(["ps", "-a", "--filter", &format!("label={LABEL}"), "--format"]);
    c.arg(format!("{{{{.Names}}}}|{{{{.State}}}}|{{{{.Label \"{LABEL_SCOPE}\"}}}}"));
    let o = sys::run(c, None)?;
    if !o.ok {
        return Err(o.text());
    }
    Ok(o
        .stdout
        .lines()
        .filter_map(|l| {
            let mut p = l.splitn(3, '|');
            Some((p.next()?.to_string(), matches!(p.next()?, "running" | "created" | "restarting"), p.next()?.to_string()))
        })
        .collect())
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
    format!("rm-{part}-{}", short_id())
}

/// Starts one ephemeral runner container for a scope.
fn spawn(cfg: &Config, scope: &Scope) -> Result<String, String> {
    let token = gh::runner_token(scope, "registration-token")?;
    let name = container_name(scope);
    let mut c = docker();
    c.args(["run", "-d", "--name", &name, "--restart", "no", "--label", LABEL, "--label"]);
    c.arg(format!("{LABEL_SCOPE}={}", scope.path));
    if cfg.mount_docker_sock {
        c.args(["-v", "/var/run/docker.sock:/var/run/docker.sock"]);
    }
    // `-e NAME` without a value copies it from our environment: the token is on no command line
    c.env("RUNNER_TOKEN", &token);
    c.args(["-e", "RUNNER_TOKEN", "-e", "EPHEMERAL=true", "-e"]);
    c.arg(format!("RUNNER_NAME={name}"));
    c.arg("-e").arg(format!("LABELS={}", cfg.label_list().join(",")));
    if scope.kind == "org" {
        c.arg("-e").arg(format!("ORG_NAME={}", scope.path)).args(["-e", "RUNNER_SCOPE=org"]);
    } else {
        c.arg("-e").arg(format!("REPO_URL={}", scope.url()));
    }
    c.arg(&cfg.image);
    let o = sys::run(c, None)?;
    if o.ok {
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

/// Waiting jobs in one repository that our runners could take.
fn queued_in_repo(repo: &str, served: &HashSet<String>) -> Result<u32, String> {
    let runs = gh::get(&format!("repos/{repo}/actions/runs?status=queued&per_page=30"))?;
    let mut n = 0;
    for run in runs["workflow_runs"].as_array().into_iter().flatten() {
        let Some(id) = run["id"].as_u64() else { continue };
        let jobs = gh::get(&format!("repos/{repo}/actions/runs/{id}/jobs?per_page=100"))?;
        for j in jobs["jobs"].as_array().into_iter().flatten() {
            if j["status"].as_str() != Some("queued") {
                continue;
            }
            let labels: Vec<String> = j["labels"].as_array().into_iter().flatten().filter_map(|l| l.as_str().map(String::from)).collect();
            if job_matches(&labels, served) {
                n += 1;
            }
        }
    }
    Ok(n)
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

struct Track {
    first_seen: Instant,
    idle_since: Option<Instant>,
}

/// One look and its consequences.
fn tick(tracks: &mut HashMap<String, Track>, repo_cache: &mut HashMap<String, (Instant, Vec<String>)>) {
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
    {
        let mut s = shared();
        s.docker_ok = true;
        s.docker_detail.clear();
    }
    let served = cfg.served_labels();
    let mut failed: HashSet<String> = HashSet::new();
    let mut errors: BTreeMap<String, String> = BTreeMap::new();
    let mut known: HashMap<String, HashMap<String, GhRunner>> = HashMap::new();
    let mut queued: BTreeMap<String, u32> = BTreeMap::new();

    // the scopes to read: the configured ones and those of containers still around
    let mut scopes: Vec<Scope> = cfg.scopes.clone();
    for (_, _, sc) in &found {
        if !scopes.iter().any(|s| &s.path == sc) {
            let s = parse_scope(sc);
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
        if !cfg.scopes.contains(s) {
            continue;
        }
        let mut total = 0;
        match watched_repos(&cfg, s, repo_cache) {
            Err(e) => {
                failed.insert(s.path.clone());
                errors.insert(s.path.clone(), e);
            }
            Ok(repos) => {
                for r in &repos {
                    match queued_in_repo(r, &served) {
                        Ok(n) => total += n,
                        // an organization's repository may have no Actions or no access
                        Err(e) if s.kind == "org" => errors.insert(r.clone(), e).map(|_| ()).unwrap_or(()),
                        Err(e) => {
                            failed.insert(s.path.clone());
                            errors.insert(s.path.clone(), e);
                        }
                    }
                }
            }
        }
        queued.insert(s.path.clone(), total);
    }

    let t = Instant::now();
    let names: HashSet<&String> = found.iter().map(|(n, _, _)| n).collect();
    tracks.retain(|k, _| names.contains(k));
    let conts: Vec<Cont> = found
        .iter()
        .map(|(name, running, scope)| {
            let g = known.get(scope).and_then(|m| m.get(name));
            let tr = tracks.entry(name.clone()).or_insert(Track { first_seen: t, idle_since: None });
            let gh_state = g.map(|g| (g.online, g.busy));
            match gh_state {
                Some((true, false)) => {
                    tr.idle_since.get_or_insert(t);
                }
                _ => tr.idle_since = None,
            }
            Cont {
                name: name.clone(),
                scope: scope.clone(),
                running: *running,
                age: t.duration_since(tr.first_seen),
                gh: gh_state,
                idle_for: tr.idle_since.map(|i| t.duration_since(i)),
            }
        })
        .collect();

    let actions = plan(&cfg, &conts, &queued, &failed);
    for a in &actions {
        match a {
            Action::Remove { name, reason } => {
                let c = conts.iter().find(|c| &c.name == name);
                let mut blocked = None;
                if let (Some(c), true) = (c, c.is_some_and(|c| c.running)) {
                    // deregister first: GitHub refuses while a job runs, so a job is never killed
                    if let Some(g) = known.get(&c.scope).and_then(|m| m.get(name)) {
                        if let Err(e) = deregister(&parse_scope(&c.scope), g.id) {
                            blocked = Some(e);
                        }
                    }
                }
                match blocked {
                    Some(e) => event("warn", format!("{name}: bleibt / kept ({e})")),
                    None => match remove_container(name) {
                        Ok(()) => event("info", format!("{name}: entfernt / removed ({reason})")),
                        Err(e) => event("warn", format!("{name}: {e}")),
                    },
                }
            }
            Action::Spawn { scope } => {
                let sc = parse_scope(scope);
                match spawn(&cfg, &sc) {
                    Ok(name) => event("info", format!("{name}: gestartet / started ({scope})")),
                    Err(e) => event("warn", format!("{scope}: {e}")),
                }
            }
        }
    }
    let waiting: u32 = queued.values().sum();
    if !cfg.paused && waiting > 0 && conts.iter().filter(|c| c.running).count() >= cfg.max_runners as usize {
        let mut s = shared();
        let msg = format!("Maximum {} erreicht, {waiting} Jobs warten / limit reached, jobs waiting", cfg.max_runners);
        if s.events.front().map(|e| e.msg.as_str()) != Some(msg.as_str()) {
            s.events.push_front(Event { ts: now(), level: "info", msg });
        }
    }

    // the view: containers as they are after the actions
    let removed: HashSet<&String> = actions
        .iter()
        .filter_map(|a| match a {
            Action::Remove { name, .. } => Some(name),
            _ => None,
        })
        .collect();
    let mut view: Vec<RunnerView> = conts
        .iter()
        .filter(|c| !removed.contains(&c.name))
        .map(|c| RunnerView {
            name: c.name.clone(),
            scope: c.scope.clone(),
            state: c.state().into(),
            idle_secs: c.idle_for.map(|d| d.as_secs()),
            age_secs: c.age.as_secs(),
        })
        .collect();
    view.sort_by(|a, b| a.name.cmp(&b.name));
    let mut s = shared();
    s.runners = view;
    s.queued = queued;
    s.errors = errors;
    s.last_tick = Some(now());
}

/// Starts the background loop.
pub fn start() {
    std::thread::spawn(|| {
        let mut tracks = HashMap::new();
        let mut repo_cache = HashMap::new();
        loop {
            tick(&mut tracks, &mut repo_cache);
            let wait = Duration::from_secs(config().poll_secs);
            let t = Instant::now();
            while t.elapsed() < wait && !KICK.swap(false, Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    });
}

/// Removes a runner by hand (the web UI's button); a running job is killed.
pub fn stop_runner(name: &str) -> Result<(), String> {
    let found = list_containers()?;
    let (_, _, scope) = found.iter().find(|(n, _, _)| n == name).ok_or("unknown runner")?;
    let sc = parse_scope(scope);
    if let Ok(m) = gh_runners(&sc) {
        if let Some(g) = m.get(name) {
            let _ = deregister(&sc, g.id);
        }
    }
    remove_container(name)?;
    event("info", format!("{name}: von Hand entfernt / removed by hand"));
    kick();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(max: u32) -> Config {
        Config { scopes: vec![Scope::repo("o/a"), Scope::org("org")], max_runners: max, idle_timeout_secs: 60, ..Config::default() }
    }

    fn cont(name: &str, scope: &str, running: bool, gh: Option<(bool, bool)>, idle: Option<u64>, age: u64) -> Cont {
        Cont {
            name: name.into(),
            scope: scope.into(),
            running,
            age: Duration::from_secs(age),
            gh,
            idle_for: idle.map(Duration::from_secs),
        }
    }

    fn q(v: &[(&str, u32)]) -> BTreeMap<String, u32> {
        v.iter().map(|(k, n)| (k.to_string(), *n)).collect()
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
        let served = cfg(1).served_labels();
        let l = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(job_matches(&l(&["self-hosted"]), &served));
        assert!(job_matches(&l(&["self-hosted", "Linux", "docker"]), &served));
        assert!(!job_matches(&l(&["self-hosted", "gpu"]), &served));
        assert!(!job_matches(&l(&["ubuntu-latest"]), &served));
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
}
