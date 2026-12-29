//! Server mode: GitHub's webhook without an open port. One click starts a `cloudflared` container, which
//! gives the listener of hook.rs an address on the internet, and creates the webhooks at GitHub for it.
//!
//! Two kinds: a quick tunnel (no account; a new address at every start, so the webhooks are updated then)
//! and a named one (the token of a tunnel in the user's Cloudflare account, and its fixed address).
//!
//! The tunnel leads to the listener only. In a container the manager joins a docker network of its own with
//! `cloudflared`, the listener opens its port on the address it has there, and the web UI answers nothing
//! that comes in at that address. A loop looks after it all: what is missing is made, what changed is
//! brought up to date, and what the user switched off is taken away again, at GitHub too.
//!
//! GitHub learns an address only after it has proved to lead here (probe.rs): a name that is asked for before it
//! exists stays unknown to a name server for a while, and then every delivery fails.

use crate::autoscale::{self, config, data_dir, docker, event, write_private, Config};
use crate::gh::{self, Scope};
use crate::hook::{self, Listener};
use crate::probe::{self, Outside, Reach};
use crate::{cloudflare, redact, sys};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub(crate) const IMAGE: &str = "cloudflare/cloudflared:latest";
const CONTAINER: &str = "runner-manager-tunnel";
/// Docker leaves a container's published ports and its default route with the network whose name sorts first:
/// that must stay the one of the web UI.
const NETWORK: &str = "zz-runner-manager-tunnel";
/// The manager's name in that network. It stays when the manager's container is made anew by an update, so
/// the tunnel and its address stay too.
const ALIAS: &str = "runner-manager-hook";
pub(crate) const LABEL_ROLE: &str = "runner-manager.role";
const LABEL_SETUP: &str = "runner-manager.tunnel";
const DEFAULT_PORT: u16 = 8081;
/// Between two looks: while something is on its way, and when all is well.
const LOOK_SOON: Duration = Duration::from_secs(2);
const LOOK: Duration = Duration::from_secs(15);
/// A new container has to be connected by then.
const START_TIME: Duration = Duration::from_secs(90);
const BACKOFF: (Duration, Duration) = (Duration::from_secs(10), Duration::from_secs(300));
/// Between two looks at GitHub's webhooks: after a change (how did the ping go?), after an error, and else.
const SYNC_SOON: Duration = Duration::from_secs(20);
const SYNC_ERROR: Duration = Duration::from_secs(300);
const SYNC: Duration = Duration::from_secs(900);
const PINGS: u32 = 5;
/// A new address needs a moment: the first question for its name comes after this time.
const SETTLE: Duration = Duration::from_secs(5);
/// It has not proved to work until then: GitHub gets it all the same, perhaps only we cannot ask.
const PROBE_TIME: Duration = Duration::from_secs(120);
/// And until then: another quick tunnel.
const PROBE_LIMIT: Duration = Duration::from_secs(300);
const PULL_AGAIN: Duration = Duration::from_secs(86_400);

/// The part of the settings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebhookConfig {
    pub enabled: bool,
    /// The address of a named tunnel, "https://host"; "" = quick tunnel. Its token is not in here.
    pub public_url: String,
}

impl WebhookConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !self.public_url.is_empty() && public_url(&self.public_url).as_ref() != Ok(&self.public_url) {
            return Err("Ungültige öffentliche URL / invalid public URL".into());
        }
        Ok(())
    }
}

/// "hooks.example.com" or "https://hooks.example.com/" as "https://hooks.example.com".
pub(crate) fn public_url(s: &str) -> Result<String, String> {
    let host = s.trim().trim_end_matches('/').to_lowercase();
    let host = host.strip_prefix("https://").unwrap_or(&host);
    let host = host.strip_suffix(hook::PATH).unwrap_or(host);
    let label = |l: &str| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && !l.ends_with('-') && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if host.len() > 253 || !host.contains('.') || !host.split('.').all(label) {
        return Err("Öffentliche URL: nur der Name, z. B. hooks.example.com / public URL: just the host name, e.g. hooks.example.com".into());
    }
    Ok(format!("https://{host}"))
}

/// The token itself, also from the whole command Cloudflare shows ("cloudflared ... --token eyJ...").
fn tunnel_token(s: &str) -> Result<String, String> {
    let ok = |w: &&str| (40..=4096).contains(&w.len()) && w.chars().all(|c| c.is_ascii_alphanumeric() || "+/=_-".contains(c));
    let words: Vec<&str> = s.split(|c: char| c.is_whitespace() || c == '\'' || c == '"').map(|w| w.strip_prefix("TUNNEL_TOKEN=").or(w.strip_prefix("--token=")).unwrap_or(w)).collect();
    words.iter().find(|w| w.starts_with("eyJ") && ok(w)).map(|w| w.to_string()).ok_or_else(|| "Kein gültiges Tunnel-Token / not a valid tunnel token".into())
}

// ---- what is kept ------------------------------------------------------------------------

/// A webhook at GitHub that we made.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Hook {
    scope: Scope,
    id: u64,
}

/// `webhook.json` in the data directory, mode 600.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    /// Marks our webhooks in their address.
    id: String,
    /// What GitHub signs the events with. Never shown.
    secret: String,
    /// The address of the quick tunnel and the container that has it.
    url: String,
    container: String,
    hooks: Vec<Hook>,
}

fn saved_path() -> PathBuf {
    data_dir().join("webhook.json")
}

fn token_path() -> PathBuf {
    data_dir().join("tunnel-token")
}

pub(crate) fn random_hex(bytes: usize) -> Result<String, String> {
    let mut b = vec![0u8; bytes];
    getrandom::getrandom(&mut b).map_err(|e| e.to_string())?;
    Ok(b.iter().map(|b| format!("{b:02x}")).collect())
}

impl Saved {
    fn load() -> Option<Saved> {
        serde_json::from_str(&std::fs::read_to_string(saved_path()).ok()?).ok()
    }

    fn create() -> Result<Saved, String> {
        let s = Saved { id: random_hex(8)?, secret: random_hex(32)?, ..Default::default() };
        s.save()?;
        Ok(s)
    }

    fn save(&self) -> Result<(), String> {
        let (p, tmp) = (saved_path(), data_dir().join("webhook.json.tmp"));
        write_private(&tmp, &serde_json::to_string(self).map_err(|e| e.to_string())?)?;
        std::fs::rename(&tmp, &p).map_err(|e| e.to_string())
    }
}

fn load_token() -> Option<String> {
    std::fs::read_to_string(token_path()).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

// ---- for the web UI ----------------------------------------------------------------------

/// A target and its webhook.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
struct Target {
    scope: String,
    ok: bool,
    error: String,
    /// How the last delivery went.
    delivery: Delivery,
    /// What GitHub says about it, in its own words.
    answer: String,
}

/// GitHub's words for the last delivery; its "502" may also mean that it did not find the host.
fn answer_of(last_response: &Value) -> String {
    let word = |k: &str| last_response[k].as_str().map(str::trim).filter(|s| !s.is_empty() && *s != "active");
    word("message").or(word("status")).unwrap_or("").chars().filter(|c| !c.is_control()).take(160).collect()
}

/// What GitHub says about the last delivery of a webhook.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Delivery {
    #[default]
    None,
    Ok,
    /// With the status GitHub got; 0 = no answer at all.
    Failed(u64),
}

impl Delivery {
    fn of(last_response: &Value) -> Delivery {
        match (last_response["code"].as_u64(), last_response["status"].as_str()) {
            (Some(200..=299), _) => Delivery::Ok,
            (Some(c), _) if c > 0 => Delivery::Failed(c),
            (_, None | Some("unused")) => Delivery::None,
            _ => Delivery::Failed(0),
        }
    }
}

#[derive(Default)]
struct View {
    /// "off" | "stopping" | "starting" | "ready" | "error"
    state: &'static str,
    url: String,
    error: String,
    /// What a named tunnel must lead to.
    service: String,
    /// Where our own listener is.
    listen: Option<SocketAddr>,
    /// Why the address does not work yet: `Reach::code`, and more about it.
    hint: Option<(&'static str, String)>,
    targets: Vec<Target>,
}

static VIEW: Mutex<Option<View>> = Mutex::new(None);
/// The manager's address in the tunnel's network.
static TUNNEL_SIDE: Mutex<Option<IpAddr>> = Mutex::new(None);
static WAKE: AtomicBool = AtomicBool::new(false);
static CHECK: AtomicBool = AtomicBool::new(false);
/// The test found the way broken: look at all of it again.
static BROKEN: AtomicBool = AtomicBool::new(false);

fn view<T>(f: impl FnOnce(&mut View) -> T) -> T {
    f(VIEW.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(|| View { state: "off", ..Default::default() }))
}

pub fn snapshot(cfg: &Config) -> Value {
    let named = !cfg.webhook.public_url.is_empty();
    view(|v| {
        json!({
            "mode": if named { "named" } else { "quick" },
            "state": match (cfg.webhook.enabled, v.state) {
                (true, "off" | "stopping") => "starting",
                (false, "ready" | "starting") => "stopping",
                (_, s) => s,
            },
            "url": v.url,
            "error": v.error,
            "service": if v.service.is_empty() { format!("http://{ALIAS}:{}", port()) } else { v.service.clone() },
            "has_token": token_path().exists(),
            "targets": v.targets,
            "hint": v.hint.as_ref().map(|(code, detail)| json!({ "code": code, "detail": detail })),
            "test": *test(),
            "cloudflare": cloudflare::snapshot(),
            "events": hook::snapshot(),
        })
    })
}

/// Whether a connection came in at the address only the tunnel's container knows: there is no web UI there.
pub fn is_tunnel_side(local: IpAddr) -> bool {
    *TUNNEL_SIDE.lock().unwrap_or_else(|e| e.into_inner()) == Some(local.to_canonical())
}

/// Look now: something was changed.
pub fn wake() {
    WAKE.store(true, Ordering::SeqCst);
}

/// Look at the webhooks now too, and have GitHub send a ping.
pub fn check() {
    CHECK.store(true, Ordering::SeqCst);
    wake();
}

/// Switches it on by hand. A token or an address = a named tunnel, else a quick one. What we made at Cloudflare for
/// another one goes.
pub fn setup_by_hand(token: &str, address: &str) -> Result<(), String> {
    cloudflare::halt();
    setup(token, address)?;
    cloudflare::drop_it()
}

pub fn setup(token: &str, address: &str) -> Result<(), String> {
    let mut c = config();
    c.webhook = WebhookConfig { enabled: true, public_url: String::new() };
    if !token.trim().is_empty() || !address.trim().is_empty() {
        c.webhook.public_url = public_url(address)?;
        match token.trim() {
            "" if load_token().is_none() => return Err("Tunnel-Token fehlt / tunnel token missing".into()),
            "" => {}
            t => {
                let t = tunnel_token(t)?;
                std::fs::create_dir_all(data_dir()).map_err(|e| e.to_string())?;
                write_private(&token_path(), &t)?;
            }
        }
    } else {
        let _ = std::fs::remove_file(token_path());
    }
    autoscale::set_config(c)?;
    check();
    Ok(())
}

/// Switches it off; the loop takes everything away.
pub fn stop() -> Result<(), String> {
    // first, so that a setup under way does not switch it on again
    cloudflare::drop_it()?;
    let mut c = config();
    c.webhook = WebhookConfig::default();
    autoscale::set_config(c)?;
    let _ = std::fs::remove_file(token_path());
    *test() = None;
    Ok(())
}

// ---- the test of the whole way -----------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
struct Step {
    /// "listener" | "tunnel" | "address" | "ping" | "github"
    id: &'static str,
    /// "run" | "ok" | "bad" | "skip"
    state: &'static str,
    /// The reason; the web UI has the words for it.
    code: &'static str,
    detail: String,
}

/// The last test, for the web UI.
#[derive(Debug, Serialize)]
struct Test {
    running: bool,
    at: u64,
    steps: Vec<Step>,
}

static TEST: Mutex<Option<Test>> = Mutex::new(None);

fn test() -> std::sync::MutexGuard<'static, Option<Test>> {
    TEST.lock().unwrap_or_else(|e| e.into_inner())
}

const STEPS: [&str; 5] = ["listener", "tunnel", "address", "ping", "github"];

/// Tries the way of an event, one part after the other, in the background.
pub fn start_test() -> Result<(), String> {
    if !config().webhook.enabled {
        return Err("Der Webhook ist aus / the webhook is off".into());
    }
    {
        let mut t = test();
        if t.as_ref().is_some_and(|t| t.running) {
            return Ok(());
        }
        let steps = STEPS.iter().map(|id| Step { id, state: "run", code: "", detail: String::new() }).collect();
        *t = Some(Test { running: true, at: autoscale::now(), steps });
    }
    std::thread::spawn(|| {
        let failed = run_test(|id, r| {
            let mut t = test();
            let Some(s) = t.as_mut().and_then(|t| t.steps.iter_mut().find(|s| s.id == id)) else { return };
            (s.state, s.code, s.detail) = match r {
                Ok(d) => ("ok", "ok", d),
                Err((c, d)) => ("bad", c, d),
            };
        });
        if let Some(t) = test().as_mut() {
            t.running = false;
            t.steps.iter_mut().filter(|s| s.state == "run").for_each(|s| s.state = "skip");
        }
        if failed {
            // what can be repaired is repaired with the next look
            BROKEN.store(true, Ordering::SeqCst);
        }
        // and the list of the webhooks gets what GitHub says now
        check();
    });
    Ok(())
}

type Told = Result<String, (&'static str, String)>;

/// Every part tells how it went. True = one failed.
fn run_test(mut tell: impl FnMut(&'static str, Told)) -> bool {
    let (listen, public) = view(|v| (v.listen, v.url.clone()));
    let Some(saved) = Saved::load() else {
        tell("listener", Err(("off", String::new())));
        return true;
    };
    let one = match listen.map(|a| (a, probe::listener(a))) {
        Some((a, Ok(401))) => Ok(a.to_string()),
        Some((a, Ok(s))) => Err(("status", format!("{a}: HTTP {s}"))),
        Some((a, Err(e))) => Err(("closed", format!("{a}: {e}"))),
        None => Err(("off", String::new())),
    };
    hook::forgive(matches!(one, Ok(_)) as u64);
    let failed = one.is_err();
    tell("listener", one);
    if failed {
        return true;
    }

    let secrets: Vec<String> = std::iter::once(saved.secret.clone()).chain(load_token()).collect();
    let log = container_log(&secrets).unwrap_or_default();
    let two = match find_container() {
        Ok(Some(c)) if c.running => match health(&log) {
            Health::Connected => Ok(String::new()),
            Health::Starting => Err(("starting", last_error(&log))),
            Health::Refused => Err(("refused", last_error(&log))),
        },
        Ok(_) => Err(("stopped", String::new())),
        Err(e) => Err(("docker", redact::clean(&e, &secrets))),
    };
    let two = two.and_then(|_| if public.is_empty() { Err(("starting", String::new())) } else { Ok(String::new()) });
    let failed = two.is_err();
    tell("tunnel", two);
    if failed {
        return true;
    }

    let told = |r: Reach| (r.code(), [r.detail(), if r.code() == "origin" { origin_error(&log) } else { String::new() }].join(" ").trim().to_string());
    let found = Outside::find(&public).and_then(|o| {
        match (o.status("GET", hook::PATH, None, ""), o.status("POST", hook::PATH, None, "{}")) {
            (Ok(404), Ok(401)) => {
                hook::forgive(1);
                Ok(o)
            }
            (Ok(404), Ok(s)) | (Ok(s), _) => Err(Reach::Status(s)),
            (Err(e), _) => Err(Reach::NoAnswer(e)),
        }
    });
    let mut bad = false;
    match found {
        Ok(o) => {
            tell("address", Ok(public.clone()));
            let ping = match o.ping(&saved.secret) {
                Reach::Ok => Ok(String::new()),
                r => Err(told(r)),
            };
            bad |= ping.is_err();
            tell("ping", ping);
        }
        Err(e) => {
            bad = true;
            tell("address", Err(told(e)));
        }
    }

    // GitHub, too, when the address does not work from here: it may see more than we do
    let four = ask_github(&gh::api, &saved, Duration::from_secs(20));
    bad |= four.is_err();
    tell("github", four);
    bad
}

/// Has GitHub send a ping for every webhook and waits for how that went.
fn ask_github(api: Api, saved: &Saved, limit: Duration) -> Told {
    if saved.hooks.is_empty() {
        return Err(("no_hooks", String::new()));
    }
    let path = |h: &Hook| format!("{}/hooks/{}", h.scope.api(), h.id);
    let pings = |h: &Hook| -> Result<Vec<Value>, String> {
        let all = api("GET", &format!("{}/deliveries?per_page=10", path(h)), None)?;
        Ok(all.as_array().into_iter().flatten().filter(|d| d["event"] == "ping").cloned().collect())
    };
    let mut open: Vec<(&Hook, Vec<Value>)> = Vec::new();
    let mut bad: Vec<String> = Vec::new();
    for h in &saved.hooks {
        match pings(h).and_then(|old| api("POST", &format!("{}/pings", path(h)), None).map(|_| old)) {
            Ok(old) => open.push((h, old.iter().map(|d| d["id"].clone()).collect())),
            Err(e) => bad.push(format!("{}: {}", h.scope.path, e.lines().next().unwrap_or(""))),
        }
    }
    let end = Instant::now() + limit;
    let mut good = 0;
    while !open.is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(1500).min(limit / 4));
        open.retain(|(h, old)| {
            let Some(d) = pings(h).ok().and_then(|p| p.into_iter().find(|d| !old.contains(&d["id"]))) else { return true };
            match d["status_code"].as_u64() {
                Some(200..=299) => good += 1,
                s => bad.push(format!("{}: HTTP {} {}", h.scope.path, s.unwrap_or(0), d["status"].as_str().unwrap_or("").chars().take(120).collect::<String>())),
            }
            false
        });
    }
    bad.extend(open.iter().map(|(h, _)| format!("{}: ?", h.scope.path)));
    if bad.is_empty() { Ok(format!("{good}/{good}")) } else { Err(("delivery", bad.join("\n"))) }
}

// ---- docker ------------------------------------------------------------------------------

pub(crate) fn run_docker(args: &[&str], env: Option<(&str, &str)>) -> Result<String, String> {
    let mut c = docker();
    c.args(args);
    if let Some((k, v)) = env {
        c.env(k, v);
    }
    let o = sys::run(c, None)?;
    if o.ok {
        Ok(o.stdout.trim().to_string())
    } else {
        let t = o.text();
        Err(if t.is_empty() { format!("docker {}: {}", args[0], o.code) } else { t })
    }
}

fn port() -> u16 {
    std::env::var("RM_HOOK_PORT").ok().and_then(|p| p.trim().parse().ok()).filter(|p| *p > 0).unwrap_or(DEFAULT_PORT)
}

/// The container this program runs in: the id in the path of a file docker puts into every container.
fn container_of(mountinfo: &str) -> Option<String> {
    mountinfo
        .lines()
        .filter(|l| [" /etc/hostname ", " /etc/hosts ", " /etc/resolv.conf "].iter().any(|f| l.contains(f)))
        .filter_map(|l| l.split_once("/containers/")?.1.split('/').next())
        .find(|id| id.len() == 64 && id.chars().all(|c| c.is_ascii_hexdigit()))
        .map(String::from)
}

/// RM_CONTAINER says it where it cannot be found out ("none" = not in a container).
pub fn own_container() -> Option<String> {
    match std::env::var("RM_CONTAINER").ok().filter(|c| !c.trim().is_empty()) {
        Some(c) if c.trim() == "none" => None,
        Some(c) => Some(c.trim().to_string()),
        None => container_of(&std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default())
            .or_else(|| std::path::Path::new("/.dockerenv").exists().then(|| std::fs::read_to_string("/etc/hostname").ok().map(|h| h.trim().to_string()))?),
    }
}

/// Where the listener is and how the tunnel's container gets there.
#[derive(Debug, Clone, PartialEq)]
struct Place {
    listen: SocketAddr,
    /// The address for `cloudflared`.
    service: String,
    network: Option<&'static str>,
}

/// The address `cloudflared` has to use for the listener.
pub(crate) fn service() -> Result<String, String> {
    find_place(false).map(|p| p.service)
}

/// The manager's address in the network and whether it can be found there by its name, from docker's answer
/// "address name name ...".
fn joined(answer: &str) -> (Option<IpAddr>, bool) {
    let mut words = answer.split_whitespace();
    (words.next().and_then(|a| a.parse().ok()), words.any(|a| a == ALIAS))
}

/// Finds the place; in a container it makes the network and joins it. `again`: leaves it first.
fn find_place(again: bool) -> Result<Place, String> {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let port = port();
    let local = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let me = match own_container() {
        Some(c) if run_docker(&["inspect", "--format", "{{.HostConfig.NetworkMode}}", &c], None)? != "host" => c,
        // Docker Desktop leads this name to the computer's own 127.0.0.1
        _ if !cfg!(target_os = "linux") => return Ok(Place { listen: local, service: format!("http://host.docker.internal:{port}"), network: None }),
        _ => return Ok(Place { listen: local, service: format!("http://127.0.0.1:{port}"), network: Some("host") }),
    };
    if run_docker(&["network", "inspect", "--format", "{{.Id}}", NETWORK], None).is_err() {
        run_docker(&["network", "create", "--label", &format!("{LABEL_ROLE}=tunnel"), NETWORK], None)?;
    }
    let format = format!("{{{{with index .NetworkSettings.Networks \"{NETWORK}\"}}}}{{{{.IPAddress}}}}{{{{range .Aliases}}}} {{{{.}}}}{{{{end}}}}{{{{end}}}}");
    let address = || run_docker(&["inspect", "--format", &format, &me], None).map(|a| joined(&a));
    let (mut ip, named) = address()?;
    if ip.is_some() && (again || !named) {
        // somebody else joined it (a program that makes containers anew copies the networks, not always the
        // names in them): cloudflared would not find us
        run_docker(&["network", "disconnect", NETWORK, &me], None)?;
        ip = None;
    }
    if ip.is_none() {
        run_docker(&["network", "connect", "--alias", ALIAS, NETWORK, &me], None)?;
        ip = address()?.0;
    }
    let ip = ip.ok_or_else(|| format!("Keine Adresse im Netz {NETWORK} / no address in this network"))?;
    Ok(Place { listen: SocketAddr::new(ip, port), service: format!("http://{ALIAS}:{port}"), network: Some(NETWORK) })
}

/// The tunnel's container as docker knows it.
#[derive(Debug, Clone, PartialEq)]
struct Found {
    id: String,
    running: bool,
    setup: String,
}

/// `None` = there is none.
fn find_container() -> Result<Option<Found>, String> {
    let format = format!("{{{{.Id}}}}|{{{{.State.Running}}}}|{{{{index .Config.Labels \"{LABEL_ROLE}\"}}}}|{{{{index .Config.Labels \"{LABEL_SETUP}\"}}}}");
    let out = match run_docker(&["container", "inspect", "--format", &format, CONTAINER], None) {
        Ok(o) => o,
        Err(e) if e.to_lowercase().contains("no such container") => return Ok(None),
        Err(e) => return Err(e),
    };
    let f: Vec<&str> = out.split('|').collect();
    match f[..] {
        [id, running, "tunnel", setup] => Ok(Some(Found { id: id.into(), running: running == "true", setup: setup.into() })),
        _ => Err(format!("Der Container {CONTAINER} ist nicht von uns / this container is not ours")),
    }
}

/// The container with everything it depends on: another value = it has to be made anew.
fn setup_hash(place: &Place, token: Option<&str>, saved: &Saved) -> String {
    let all = json!([IMAGE, place.service, place.network, token, saved.id]).to_string();
    Sha256::digest(all.as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// `docker run` for it. The token is only named: docker takes its value from our environment.
fn run_args(place: &Place, named: bool, setup: &str) -> Vec<String> {
    let mut a: Vec<String> = ["run", "-d", "--name", CONTAINER, "--restart", "no", "--cap-drop", "ALL", "--security-opt", "no-new-privileges"].map(String::from).into();
    a.extend(["--label".into(), format!("{LABEL_ROLE}=tunnel"), "--label".into(), format!("{LABEL_SETUP}={setup}")]);
    if let Some(n) = place.network {
        a.extend(["--network".into(), n.into()]);
    }
    if named {
        a.extend(["-e", "TUNNEL_TOKEN", IMAGE, "tunnel", "--no-autoupdate", "run"].map(String::from));
    } else {
        a.extend([IMAGE, "tunnel", "--no-autoupdate", "--url", &place.service].map(String::from));
    }
    a
}

/// The address of a quick tunnel from the output of `cloudflared`: the last one it names.
fn quick_url(log: &str) -> Option<String> {
    const DOMAIN: &str = ".trycloudflare.com";
    log.match_indices("https://")
        .filter_map(|(i, p)| {
            let rest = &log[i + p.len()..];
            let host = &rest[..rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '.')).unwrap_or(rest.len())];
            let name = host.strip_suffix(DOMAIN)?;
            // the service that gives them out
            (!name.is_empty() && !name.contains('.') && !matches!(name, "api" | "login" | "www")).then(|| format!("https://{host}"))
        })
        .last()
}

#[derive(Debug, PartialEq)]
enum Health {
    Starting,
    Connected,
    /// Cloudflare does not know the tunnel (any more).
    Refused,
}

fn health(log: &str) -> Health {
    let last = |s: &str| log.rfind(s);
    match (last("Registered tunnel connection"), last("Unauthorized")) {
        (up, Some(no)) if up.is_none_or(|u| u < no) => Health::Refused,
        (Some(_), _) => Health::Connected,
        _ => Health::Starting,
    }
}

/// The last reason `cloudflared` gives for not reaching the listener: "dial tcp: lookup runner-manager-hook ...".
fn origin_error(log: &str) -> String {
    let line = log.lines().rev().find(|l| l.contains("Unable to reach the origin service"));
    let why = line.and_then(|l| l.split_once("origin service")).map_or("", |(_, r)| r.trim_start_matches(['.', ' ']));
    let why = why.strip_prefix("The service may be down or it may not be responding to traffic from cloudflared: ").unwrap_or(why);
    why.split("\" ").next().unwrap_or("").trim_matches('"').chars().take(200).collect()
}

/// The line that says best why it ended.
fn last_error(log: &str) -> String {
    let lines: Vec<&str> = log.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let bad = |l: &&&str| l.contains(" ERR ") || l.to_lowercase().contains("error") || l.contains("not valid");
    lines.iter().rev().find(bad).or(lines.last()).map_or(String::new(), |l| l.chars().take(400).collect())
}

fn container_log(secrets: &[String]) -> Result<String, String> {
    let mut c = docker();
    c.args(["logs", "--tail", "1000", CONTAINER]);
    let o = sys::run(c, None)?;
    if !o.ok {
        return Err(redact::clean(&o.text(), secrets));
    }
    Ok(redact::clean(&o.text(), secrets))
}

// ---- GitHub ------------------------------------------------------------------------------

type Api<'a> = &'a dyn Fn(&str, &str, Option<&Value>) -> Result<Value, String>;

/// Our mark in the address: this is how a webhook of ours is found again.
fn hook_url(public: &str, id: &str) -> String {
    format!("{public}{}?rm={id}", hook::PATH)
}

/// The reason in words, for the error GitHub gives.
fn hook_error(scope: &Scope, e: &str) -> String {
    let short = e.lines().next().unwrap_or("").chars().take(300).collect::<String>();
    if !(e.contains("HTTP 403") || e.contains("HTTP 404")) || e.to_lowercase().contains("rate limit") {
        return short;
    }
    if scope.kind == "org" {
        format!("Keine Rechte für Webhooks der Organisation: du musst Owner sein, und die Anmeldung braucht admin:org_hook (abmelden und neu anmelden) / no permission for the organization's webhooks: you must be an owner, and the sign-in needs admin:org_hook (sign out and in again) ({short})")
    } else {
        format!("Keine Rechte für Webhooks: das Konto muss Admin dieses Repositorys sein, ein eigenes Token braucht die Berechtigung Webhooks (read and write) / no permission for webhooks: the account must be an admin of this repository, a token of your own needs the Webhooks permission (read and write) ({short})")
    }
}

/// Makes the scope have exactly one webhook of ours, as it should be; asks GitHub for changes only where one
/// is needed. Returns it and how its last delivery went.
fn sync_hook(api: Api, scope: &Scope, known: Option<u64>, saved: &Saved, public: &str) -> Result<(Hook, Delivery, String), String> {
    let base = format!("{}/hooks", scope.api());
    let (url, mark) = (hook_url(public, &saved.id), format!("{}?rm={}", hook::PATH, saved.id));
    let body = json!({
        "active": true,
        "events": ["workflow_job"],
        "config": { "url": url, "content_type": "json", "insecure_ssl": "0", "secret": saved.secret },
    });
    let all = api("GET", &format!("{base}?per_page=100"), None)?;
    let ours: Vec<&Value> = all
        .as_array()
        .into_iter()
        .flatten()
        .filter(|h| h["id"].is_u64() && (h["id"].as_u64() == known || h["config"]["url"].as_str().is_some_and(|u| u.ends_with(&mark))))
        .collect();
    let Some(one) = ours.iter().find(|h| h["id"].as_u64() == known).or(ours.first()) else {
        let mut new = body;
        new["name"] = json!("web");
        let made = api("POST", &base, Some(&new))?;
        let id = made["id"].as_u64().ok_or("GitHub: webhook without id")?;
        return Ok((Hook { scope: scope.clone(), id }, Delivery::None, String::new()));
    };
    let id = one["id"].as_u64().unwrap_or_default();
    for h in ours.iter().filter(|h| h["id"] != one["id"]) {
        api("DELETE", &format!("{base}/{}", h["id"]), None)?;
    }
    let c = &one["config"];
    let same = known == Some(id)
        && one["active"] == json!(true)
        && one["events"] == body["events"]
        && c["url"] == body["config"]["url"]
        && c["content_type"] == "json"
        && c["insecure_ssl"].as_str().is_none_or(|s| s == "0");
    if !same {
        api("PATCH", &format!("{base}/{id}"), Some(&body))?;
    }
    // the one to the old address says nothing
    let delivery = if same { Delivery::of(&one["last_response"]) } else { Delivery::None };
    let answer = if matches!(delivery, Delivery::Failed(_)) { answer_of(&one["last_response"]) } else { String::new() };
    Ok((Hook { scope: scope.clone(), id }, delivery, answer))
}

/// `Ok` = it is gone, or it is out of our reach (which is said).
fn delete_hook(api: Api, h: &Hook) -> Result<(), String> {
    match api("DELETE", &format!("{}/hooks/{}", h.scope.api(), h.id), None) {
        Ok(_) => Ok(()),
        Err(e) if e.contains("HTTP 404") => Ok(()),
        Err(e) if e.contains("HTTP 403") && !e.to_lowercase().contains("rate limit") => {
            let page = if h.scope.kind == "org" { format!("https://github.com/organizations/{}/settings/hooks", h.scope.path) } else { format!("{}/settings/hooks", h.scope.url()) };
            event("warn", format!("Webhook bitte selbst löschen / please delete the webhook yourself: {page}"));
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// All targets: `wanted` get their webhook, the others lose it. `saved.hooks` is what is there afterwards.
fn sync_all(api: Api, wanted: &[Scope], saved: &mut Saved, public: &str) -> Vec<Target> {
    let mut targets = Vec::new();
    for s in wanted {
        let known = saved.hooks.iter().find(|h| &h.scope == s).map(|h| h.id);
        targets.push(match sync_hook(api, s, known, saved, public) {
            Ok((h, delivery, answer)) => {
                saved.hooks.retain(|o| &o.scope != s);
                saved.hooks.push(h);
                Target { scope: s.path.clone(), ok: true, delivery, answer, ..Default::default() }
            }
            Err(e) => Target { scope: s.path.clone(), error: hook_error(s, &e), ..Default::default() },
        });
    }
    let (keep, old): (Vec<Hook>, Vec<Hook>) = std::mem::take(&mut saved.hooks).into_iter().partition(|h| wanted.contains(&h.scope));
    saved.hooks = keep;
    for h in old {
        if let Err(e) = delete_hook(api, &h) {
            targets.push(Target { scope: h.scope.path.clone(), error: hook_error(&h.scope, &e), ..Default::default() });
            saved.hooks.push(h);
        }
    }
    targets
}

// ---- the loop ----------------------------------------------------------------------------

#[derive(Default)]
struct Worker {
    listener: Option<Listener>,
    place: Option<Place>,
    /// The container that was started last and when; it has some time to connect.
    started: Option<Instant>,
    fails: u32,
    /// Not before this time.
    next_start: Option<Instant>,
    pulled: Option<Instant>,
    /// (address, targets) of the last look at GitHub, when, and when to look again.
    synced: Option<(String, Vec<Scope>, Instant, Duration)>,
    /// Pings sent again because the first one failed.
    pings: u32,
    /// Whether the address leads here.
    way: Option<Way>,
    /// Leave and join the network with the next look at the place.
    join_again: bool,
    /// While switched off: the next try to delete the webhooks that are left.
    cleaned: Option<Instant>,
    /// The error said last in the events.
    said: String,
}

/// What is known about the way to an address from outside.
struct Way {
    /// The address and the container it leads to.
    of: (String, String),
    since: Instant,
    next: Instant,
    tries: u32,
    works: bool,
    /// GitHub got it before it worked.
    given: bool,
}

impl Worker {
    /// Brings everything to where it should be, one step at a time. Returns when to look again.
    fn step(&mut self) -> Duration {
        let cfg = config();
        cloudflare::tick();
        if !cfg.webhook.enabled {
            return self.take_away();
        }
        self.cleaned = None;
        match self.keep_up(&cfg) {
            Ok(wait) => wait,
            Err(e) => {
                self.place = None;
                view(|v| {
                    v.state = "error";
                    v.error = e.clone();
                });
                if self.said != e {
                    event("error", format!("Tunnel: {e}"));
                    self.said = e;
                }
                LOOK
            }
        }
    }

    fn keep_up(&mut self, cfg: &Config) -> Result<Duration, String> {
        let mut saved = match Saved::load().filter(|s| !s.id.is_empty() && !s.secret.is_empty()) {
            Some(s) => s,
            None => {
                self.listener = None;
                Saved::create()?
            }
        };
        let named = !cfg.webhook.public_url.is_empty();
        let token = if named { Some(load_token().ok_or("Tunnel-Token fehlt / tunnel token missing")?) } else { None };
        let secrets: Vec<String> = std::iter::once(saved.secret.clone()).chain(token.clone()).collect();

        if BROKEN.swap(false, Ordering::SeqCst) {
            (self.place, self.way) = (None, None);
        }
        let place = match &self.place {
            Some(p) => p.clone(),
            None => {
                let p = find_place(std::mem::take(&mut self.join_again))?;
                *TUNNEL_SIDE.lock().unwrap_or_else(|e| e.into_inner()) = Some(p.listen.ip()).filter(|_| p.network == Some(NETWORK));
                view(|v| (v.service, v.listen) = (p.service.clone(), Some(p.listen)));
                cloudflare::lead_to(&p.service);
                self.place.insert(p).clone()
            }
        };
        if self.listener.as_ref().is_none_or(|l| l.addr != place.listen) {
            self.listener = None;
            self.listener = Some(Listener::open(place.listen, saved.secret.clone())?);
        }

        // the container
        let setup = setup_hash(&place, token.as_deref(), &saved);
        let found = find_container()?;
        let Some(c) = found.as_ref().filter(|c| c.running && c.setup == setup) else {
            if let Some(c) = &found {
                if c.setup == setup && self.started.take().is_some() {
                    // it ended by itself
                    return Err(self.failed(last_error(&container_log(&secrets).unwrap_or_default())));
                }
            }
            if self.next_start.is_some_and(|t| Instant::now() < t) && !CHECK.swap(false, Ordering::SeqCst) {
                return Ok(LOOK_SOON);
            }
            view(|v| {
                v.state = "starting";
                v.url.clear();
            });
            if found.is_some() {
                run_docker(&["rm", "-f", CONTAINER], None)?;
            }
            if self.pulled.is_none_or(|t| t.elapsed() > PULL_AGAIN) {
                // without the internet the one that is there does it
                let _ = run_docker(&["pull", IMAGE], None);
                self.pulled = Some(Instant::now());
            }
            let args = run_args(&place, named, &setup);
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            if let Err(e) = run_docker(&args, token.as_deref().map(|t| ("TUNNEL_TOKEN", t))) {
                let _ = run_docker(&["rm", "-f", CONTAINER], None);
                return Err(self.failed(redact::clean(&e, &secrets)));
            }
            self.started = Some(Instant::now());
            return Ok(LOOK_SOON);
        };
        let log = container_log(&secrets)?;
        let health = health(&log);
        if health == Health::Refused || (health == Health::Starting && self.started.get_or_insert_with(Instant::now).elapsed() > START_TIME) {
            let why = if health == Health::Refused { last_error(&log) } else { format!("Keine Verbindung zu Cloudflare / no connection to Cloudflare. {}", last_error(&log)) };
            let _ = run_docker(&["rm", "-f", CONTAINER], None);
            return Err(self.failed(why));
        }
        let public = if named {
            cfg.webhook.public_url.clone()
        } else {
            if let Some(url) = quick_url(&log) {
                if saved.url != url || saved.container != c.id {
                    (saved.url, saved.container) = (url, c.id.clone());
                    saved.save()?;
                }
            }
            // the beginning of a long log is not read any more
            if saved.container == c.id { saved.url.clone() } else { String::new() }
        };
        if health == Health::Starting || public.is_empty() {
            view(|v| {
                v.state = "starting";
                v.url = public;
            });
            return Ok(LOOK_SOON);
        }
        self.started.get_or_insert_with(Instant::now);
        // of an earlier tunnel: the new one works without that
        let _ = cloudflare::remove_dropped();
        (self.fails, self.next_start) = (0, None);
        self.said.clear();
        if !self.reachable(&public, &c.id, &saved, &log, named)? {
            view(|v| {
                v.state = "starting";
                v.url = public;
                v.error.clear();
            });
            return Ok(LOOK_SOON);
        }
        view(|v| {
            v.state = "ready";
            v.url = public.clone();
            v.error.clear();
        });
        self.look_at_hooks(cfg, &mut saved, &public)?;
        Ok(LOOK)
    }

    /// Whether GitHub may get the address: it has proved to lead here, or we have tried for long enough.
    fn reachable(&mut self, public: &str, container: &str, saved: &Saved, log: &str, named: bool) -> Result<bool, String> {
        let of = (public.to_string(), container.to_string());
        if self.way.as_ref().is_none_or(|w| w.of != of) {
            let settle = if std::env::var("RM_PROBE_URL").is_ok() { Duration::ZERO } else { SETTLE };
            view(|v| v.hint = None);
            self.way = Some(Way { of, since: Instant::now(), next: Instant::now() + settle, tries: 0, works: false, given: false });
        }
        let Some(w) = self.way.as_mut() else { return Ok(false) };
        if w.works || Instant::now() < w.next {
            return Ok(w.works || w.given);
        }
        let r = probe::reach(public, &saved.secret);
        if r == Reach::Ok {
            w.works = true;
            view(|v| v.hint = None);
            event("info", format!("Tunnel: {public} ist erreichbar / can be reached"));
            if w.given {
                // GitHub's deliveries so far have failed
                CHECK.store(true, Ordering::SeqCst);
            }
            return Ok(true);
        }
        w.tries += 1;
        w.next = Instant::now() + Duration::from_secs((3 * w.tries as u64).min(30));
        let why = [r.detail(), if r.code() == "origin" { origin_error(log) } else { String::new() }].join(" ").trim().to_string();
        view(|v| v.hint = Some((r.code(), why.clone())));
        if r.code() == "origin" && w.tries % 4 == 2 {
            // cloudflared does not find us: join its network anew, with a new address and the name
            (self.place, self.join_again) = (None, true);
        }
        let blind = matches!(r, Reach::Blind(_));
        if !w.given && (blind || w.since.elapsed() > PROBE_TIME) {
            w.given = true;
            event("warn", format!("Tunnel: {public} ist von hier aus nicht erreichbar, der Webhook wird trotzdem eingerichtet / cannot be reached from here, the webhook is set up all the same ({} {why})", r.code()));
        }
        if !named && !blind && w.since.elapsed() > PROBE_LIMIT {
            let _ = run_docker(&["rm", "-f", CONTAINER], None);
            return Err(self.failed(format!("{public} ist nicht erreichbar, neuer Quick Tunnel / cannot be reached, another quick tunnel ({} {why})", r.code())));
        }
        Ok(self.way.as_ref().is_some_and(|w| w.given))
    }

    /// The next start waits longer every time. Gives the text back.
    fn failed(&mut self, e: String) -> String {
        let wait = (BACKOFF.0 * 2u32.pow(self.fails.min(6))).min(BACKOFF.1);
        self.fails += 1;
        self.started = None;
        self.next_start = Some(Instant::now() + wait);
        if e.is_empty() { "cloudflared wurde beendet / cloudflared ended".into() } else { e }
    }

    fn look_at_hooks(&mut self, cfg: &Config, saved: &mut Saved, public: &str) -> Result<(), String> {
        let wanted: Vec<Scope> = cfg.scopes.iter().filter(|s| cfg.enabled_for(&s.path)).cloned().collect();
        let ping = CHECK.swap(false, Ordering::SeqCst);
        let new = self.synced.as_ref().is_none_or(|(u, w, ..)| u != public || w != &wanted);
        if !new && !ping && self.synced.as_ref().is_some_and(|(_, _, at, wait)| at.elapsed() < *wait) {
            return Ok(());
        }
        let before = saved.clone();
        let targets = sync_all(&gh::api, &wanted, saved, public);
        if *saved != before {
            saved.save()?;
        }
        // a new address takes a moment until the whole internet knows it: GitHub's first ping may fail
        let failed = |h: &Hook| targets.iter().any(|t| t.scope == h.scope.path && matches!(t.delivery, Delivery::Failed(_)));
        let retry = !new && saved.hooks.iter().any(failed);
        self.pings = if new || ping { 0 } else { self.pings.saturating_add(retry as u32) };
        for h in saved.hooks.iter().filter(|h| before.hooks.contains(h) && (ping || retry && failed(h))) {
            let _ = gh::api("POST", &format!("{}/hooks/{}/pings", h.scope.api(), h.id), None);
        }
        if new {
            event("info", format!("Webhook: {public}, {} von/of {}", targets.iter().filter(|t| t.ok).count(), targets.len()));
        }
        // GitHub may take half an hour to notice that a name exists now: fewer tries then, but no end of them
        let wait = if targets.iter().any(|t| !t.ok) || retry && self.pings > PINGS {
            SYNC_ERROR
        } else if new || ping || retry || saved.hooks != before.hooks {
            SYNC_SOON
        } else {
            SYNC
        };
        for t in targets.iter().filter(|t| !t.ok) {
            if view(|v| !v.targets.contains(t)) {
                event("warn", format!("Webhook {}: {}", t.scope, t.error));
            }
        }
        view(|v| v.targets = targets);
        self.synced = Some((public.into(), wanted, Instant::now(), wait));
        Ok(())
    }

    /// Switched off: nothing may be left, here and at GitHub.
    fn take_away(&mut self) -> Duration {
        self.listener = None;
        (self.place, self.synced, self.started, self.fails, self.next_start) = (None, None, None, 0, None);
        (self.way, self.join_again) = (None, false);
        let Some(mut saved) = Saved::load() else {
            let error = cloudflare::remove_dropped().err().unwrap_or_default();
            view(|v| *v = View { state: if error.is_empty() { "off" } else { "error" }, error, ..Default::default() });
            return LOOK;
        };
        let again = CHECK.swap(false, Ordering::SeqCst);
        if !again && self.cleaned.is_some_and(|t| t.elapsed() < SYNC_ERROR) {
            return LOOK;
        }
        view(|v| (v.state, v.url) = ("stopping", String::new()));
        let mut error = self.remove_docker().err().unwrap_or_default();
        if error.is_empty() {
            // the tunnel's container is gone: Cloudflare lets go of the tunnel
            error = cloudflare::remove_dropped().err().unwrap_or_default();
        }
        let targets = sync_all(&gh::api, &[], &mut saved, "");
        if error.is_empty() && targets.is_empty() {
            let _ = std::fs::remove_file(saved_path());
            hook::forget();
            event("info", "Webhook & Tunnel: entfernt / removed");
            view(|v| *v = View { state: "off", ..Default::default() });
        } else {
            let _ = saved.save();
            if error.is_empty() {
                error = "Webhooks bei GitHub sind noch da, neuer Versuch in 5 Minuten / webhooks at GitHub are left, next try in 5 minutes".into();
            }
            view(|v| *v = View { state: "error", error, targets, ..Default::default() });
        }
        self.cleaned = Some(Instant::now());
        LOOK
    }

    fn remove_docker(&mut self) -> Result<(), String> {
        if find_container()?.is_some() {
            run_docker(&["rm", "-f", CONTAINER], None)?;
        }
        if run_docker(&["network", "inspect", "--format", "{{.Id}}", NETWORK], None).is_ok() {
            if let Some(me) = own_container() {
                let _ = run_docker(&["network", "disconnect", NETWORK, &me], None);
            }
            run_docker(&["network", "rm", NETWORK], None)?;
        }
        *TUNNEL_SIDE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(())
    }
}

/// Removes the network when there is no tunnel (the loop does it when it is switched off, unless docker did not
/// answer then). True = there was one.
pub fn clean_up() -> Result<bool, String> {
    let there = || run_docker(&["network", "inspect", "--format", "{{.Id}}", NETWORK], None).is_ok();
    if config().webhook.enabled || Saved::load().is_some() || find_container()?.is_some() || !there() {
        return Ok(false);
    }
    if let Some(me) = own_container() {
        let _ = run_docker(&["network", "disconnect", NETWORK, &me], None);
    }
    run_docker(&["network", "rm", NETWORK], None).map(|_| true)
}

/// Starts the background loop.
pub fn start() {
    std::thread::spawn(|| {
        cloudflare::clear_login();
        let mut w = Worker::default();
        loop {
            let (wait, t) = (w.step(), Instant::now());
            while t.elapsed() < wait && !WAKE.swap(false, Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn finds_the_address_of_a_quick_tunnel() {
        let log = "2026-12-29T10:00:00Z INF Thank you for trying Cloudflare Tunnel. (https://developers.cloudflare.com/cloudflare-one/connections/connect-apps)\n\
            2026-12-29T10:00:00Z INF Requesting new quick Tunnel on trycloudflare.com...\n\
            2026-12-29T10:00:04Z INF +--------------------------------------------------------------------------------------------+\n\
            2026-12-29T10:00:04Z INF |  Your quick Tunnel has been created! Visit it at (it may take some time to be reachable):  |\n\
            2026-12-29T10:00:04Z INF |  https://seasonal-deck-organisms-sf.trycloudflare.com                                       |\n\
            2026-12-29T10:00:04Z INF +--------------------------------------------------------------------------------------------+\n";
        assert_eq!(quick_url(log).as_deref(), Some("https://seasonal-deck-organisms-sf.trycloudflare.com"));
        assert_eq!(health(log), Health::Starting);
        let up = format!("{log}2026-12-29T10:00:05Z INF Registered tunnel connection connIndex=0 location=fra08 protocol=quic\n");
        assert_eq!(health(&up), Health::Connected);
        assert_eq!(health(&format!("{up}ERR Register tunnel error from server side error=\"Unauthorized: Tunnel not found\"\n")), Health::Refused);
        // the last one counts
        assert_eq!(quick_url(&format!("{log}https://b-2.trycloudflare.com")).as_deref(), Some("https://b-2.trycloudflare.com"));
        for no in [
            "",
            "failed to request quick Tunnel: Post \"https://api.trycloudflare.com/tunnel\": dial tcp: lookup api.trycloudflare.com",
            "see https://login.trycloudflare.com/x and https://trycloudflare.com",
            "https://evil.com/a.trycloudflare.com",
            "https://a.trycloudflare.com.evil.com",
            "https://a.b.trycloudflare.com",
            "http://a.trycloudflare.com",
        ] {
            assert_eq!(quick_url(no), None, "{no}");
        }
    }

    #[test]
    fn says_why_it_ended() {
        let log = "INF Starting tunnel\n2026-12-29T10:00:00Z ERR Couldn't start tunnel error=\"x\"\nINF bye\n\n";
        assert!(last_error(log).contains("Couldn't start"));
        assert_eq!((last_error("a\nb\n").as_str(), last_error("").as_str()), ("b", ""));
    }

    #[test]
    fn reads_what_the_user_enters() {
        for (s, want) in [("hooks.example.com", "https://hooks.example.com"), (" https://Hooks.Example.com/ ", "https://hooks.example.com"), ("https://h.example.com/hook", "https://h.example.com")] {
            assert_eq!(public_url(s).as_deref(), Ok(want));
            assert!(WebhookConfig { enabled: true, public_url: want.into() }.validate().is_ok());
        }
        for s in ["", "localhost", "http://a.example.com", "https://a.example.com/x", "a.example.com:8080", "a.example.com?x=1", "u@a.example.com", "a..b", "-a.b", "a b.c", "https://"] {
            assert!(public_url(s).is_err(), "{s}");
        }
        assert!(WebhookConfig { enabled: true, public_url: "hooks.example.com".into() }.validate().is_err());

        let t = format!("eyJ{}==", "aB3-_+/".repeat(20));
        for s in [t.clone(), format!("cloudflared.exe service install {t}"), format!("docker run cloudflare/cloudflared:latest tunnel --no-autoupdate run --token {t}\n"), format!("TUNNEL_TOKEN='{t}'").replace('\'', ""), format!("--token=\"{t}\"")] {
            assert_eq!(tunnel_token(&s).as_deref(), Ok(t.as_str()), "{s}");
        }
        for s in ["", "eyJshort", "abc", &format!("eyJ{};rm", "a".repeat(50))] {
            assert!(tunnel_token(s).is_err(), "{s}");
        }
    }

    #[test]
    fn the_token_is_in_no_command_line() {
        let token = "eyJsecretsecret";
        let place = Place { listen: "127.0.0.1:1".parse().unwrap(), service: "http://runner-manager-hook:8081".into(), network: Some(NETWORK) };
        let saved = Saved { id: "1".into(), secret: "topsecret".into(), ..Default::default() };
        let (a, b) = (setup_hash(&place, Some(token), &saved), setup_hash(&place, None, &saved));
        assert_ne!(a, b);
        let args = run_args(&place, true, &a).join(" ");
        assert!(args.ends_with(" -e TUNNEL_TOKEN cloudflare/cloudflared:latest tunnel --no-autoupdate run"), "{args}");
        assert!(args.contains(&format!(" --network {NETWORK} ")) && !args.contains(token) && !args.contains("topsecret"));
        // the manager's own list goes by another label
        assert!(!args.contains("runner-manager=1"));
        assert!(run_args(&place, false, &b).join(" ").ends_with(" cloudflare/cloudflared:latest tunnel --no-autoupdate --url http://runner-manager-hook:8081"));
        // and what cloudflared says is cleaned
        let said = redact::clean(&format!("run --token {token} secret topsecret TUNNEL_TOKEN=other"), &[token.into(), "topsecret".into()]);
        assert!(!said.contains(token) && !said.contains("topsecret") && !said.contains("other"), "{said}");
    }

    #[test]
    fn finds_its_own_container() {
        let id = "0123456789abcdef".repeat(4);
        let info = format!("612 598 0:50 / / rw - overlay overlay rw,lowerdir=/x\n620 612 8:1 /volume1/@docker/containers/{id}/resolv.conf /etc/resolv.conf rw - ext4 /dev/sda1 rw\n");
        assert_eq!(container_of(&info), Some(id.clone()));
        // some other container's files, mounted by hand
        assert_eq!(container_of(&format!("1 2 8:1 /docker/containers/{id}/x /logs rw\n")), None);
        assert_eq!(container_of("1 2 8:1 /etc/hosts /etc/hosts rw\n"), None);
    }

    /// A GitHub with these webhooks; notes every change.
    struct Fake {
        hooks: RefCell<Vec<Value>>,
        calls: RefCell<Vec<String>>,
        error: RefCell<Option<&'static str>>,
    }

    impl Fake {
        fn api(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
            if let Some(e) = *self.error.borrow() {
                return Err(e.into());
            }
            let mut hooks = self.hooks.borrow_mut();
            if method != "GET" {
                self.calls.borrow_mut().push(format!("{method} {path}"));
            }
            let id = path.rsplit('/').next().unwrap().parse::<u64>().ok();
            let at = hooks.iter().position(|h| h["id"].as_u64() == id);
            Ok(match method {
                "GET" => json!(*hooks),
                "POST" => {
                    let mut h = body.unwrap().clone();
                    assert_eq!((&h["name"], h["config"]["secret"].as_str()), (&json!("web"), Some("s3cret")));
                    h["id"] = json!(100 + hooks.len());
                    h["config"]["secret"] = json!("********");
                    hooks.push(h.clone());
                    h
                }
                "PATCH" => {
                    let h = &mut hooks[at.unwrap()];
                    for k in ["active", "events", "config"] {
                        h[k] = body.unwrap()[k].clone();
                    }
                    assert_eq!(h["config"]["secret"], "s3cret");
                    h.clone()
                }
                "DELETE" => match at {
                    Some(i) => hooks.remove(i),
                    None => return Err("gh: Not Found (HTTP 404)".into()),
                },
                _ => unreachable!(),
            })
        }
        fn calls(&self) -> Vec<String> {
            std::mem::take(&mut self.calls.borrow_mut())
        }
    }

    #[test]
    fn keeps_exactly_one_webhook_per_target() {
        let other = json!({ "id": 7, "active": true, "events": ["push"], "config": { "url": "https://ci.example.com/hook?rm=other" } });
        let gh = Fake { hooks: RefCell::new(vec![other.clone()]), calls: Default::default(), error: Default::default() };
        let api = |m: &str, p: &str, b: Option<&Value>| gh.api(m, p, b);
        let app = [Scope::repo("O/App")];
        let mut s = Saved { id: "abc".into(), secret: "s3cret".into(), ..Default::default() };

        let t = sync_all(&api, &app, &mut s, "https://one.trycloudflare.com");
        assert!(t.len() == 1 && t[0].ok && t[0].delivery == Delivery::None);
        assert_eq!(gh.calls(), ["POST repos/O/App/hooks"]);
        let h = gh.hooks.borrow()[1].clone();
        assert_eq!((h["config"]["url"].as_str(), &h["events"], h["config"]["content_type"].as_str()), (Some("https://one.trycloudflare.com/hook?rm=abc"), &json!(["workflow_job"]), Some("json")));

        // again: nothing to do, only what GitHub got is read
        gh.hooks.borrow_mut()[1]["last_response"] = json!({ "code": 202, "status": "active" });
        assert_eq!(sync_all(&api, &app, &mut s, "https://one.trycloudflare.com")[0].delivery, Delivery::Ok);
        assert!(gh.calls().is_empty());

        // the address changed, somebody switched it off, or it is not in our list any more
        sync_all(&api, &app, &mut s, "https://two.trycloudflare.com");
        assert_eq!(gh.calls(), ["PATCH repos/O/App/hooks/101"]);
        gh.hooks.borrow_mut()[1]["active"] = json!(false);
        sync_all(&api, &app, &mut s, "https://two.trycloudflare.com");
        assert_eq!(gh.calls(), ["PATCH repos/O/App/hooks/101"]);
        s.hooks.clear();
        sync_all(&api, &app, &mut s, "https://two.trycloudflare.com");
        assert_eq!((gh.calls(), s.hooks[0].id), (vec!["PATCH repos/O/App/hooks/101".to_string()], 101));

        // two of ours: one goes; deleted by hand: made again
        let mut twin = gh.hooks.borrow()[1].clone();
        twin["id"] = json!(55);
        gh.hooks.borrow_mut().push(twin);
        sync_all(&api, &app, &mut s, "https://two.trycloudflare.com");
        assert_eq!(gh.calls(), ["DELETE repos/O/App/hooks/55"]);
        gh.hooks.borrow_mut().truncate(1);
        sync_all(&api, &app, &mut s, "https://two.trycloudflare.com");
        assert_eq!((gh.calls(), s.hooks.len()), (vec!["POST repos/O/App/hooks".to_string()], 1));

        // not wanted any more; the one of somebody else stays
        *gh.error.borrow_mut() = Some("gh: Server Error (HTTP 502)");
        assert_eq!(sync_all(&api, &[], &mut s, "").len(), 1);
        assert_eq!(s.hooks.len(), 1);
        *gh.error.borrow_mut() = None;
        assert!(sync_all(&api, &[], &mut s, "").is_empty() && s.hooks.is_empty());
        assert_eq!(*gh.hooks.borrow(), [other]);
    }

    #[test]
    fn reads_how_the_last_delivery_went() {
        let d = |v: Value| Delivery::of(&v);
        assert_eq!(d(json!({ "code": null, "status": "unused", "message": null })), Delivery::None);
        assert_eq!(d(Value::Null), Delivery::None);
        assert_eq!((d(json!({ "code": 202, "status": "active" })), d(json!({ "code": 530, "status": "failed" }))), (Delivery::Ok, Delivery::Failed(530)));
        assert_eq!((d(json!({ "code": null, "status": "timeout" })), d(json!({ "code": 0, "status": "failed" }))), (Delivery::Failed(0), Delivery::Failed(0)));
        assert_eq!(json!([Delivery::None, Delivery::Ok, Delivery::Failed(530)]), json!(["none", "ok", { "failed": 530 }]));
    }

    #[test]
    fn gives_githubs_own_words() {
        assert_eq!(answer_of(&json!({ "code": 502, "status": "failed to connect to host", "message": null })), "failed to connect to host");
        assert_eq!(answer_of(&json!({ "code": 502, "status": "active", "message": "Bad\nGateway" })), "BadGateway");
        assert_eq!(answer_of(&Value::Null), "");
    }

    #[test]
    fn sees_whether_cloudflared_can_find_it() {
        let ip = |s: &str| Some(s.parse::<IpAddr>().unwrap());
        assert_eq!(joined("172.20.0.2 runner-manager-hook 1f2e3d4c5b6a"), (ip("172.20.0.2"), true));
        assert_eq!(joined("172.20.0.2 1f2e3d4c5b6a"), (ip("172.20.0.2"), false));
        assert_eq!((joined(""), joined("172.20.0.2")), ((None, false), (ip("172.20.0.2"), false)));

        let log = "INF Registered tunnel connection\n2026-12-29T10:00:00Z ERR  error=\"Unable to reach the origin service. The service may be down or it may not be responding to traffic from cloudflared: dial tcp 172.20.0.2:8081: connect: connection refused\" connIndex=1 event=1\n";
        assert_eq!(origin_error(log), "dial tcp 172.20.0.2:8081: connect: connection refused");
        assert_eq!(origin_error("INF Registered tunnel connection\n"), "");
    }

    #[test]
    fn says_which_rights_are_missing() {
        let gh = Fake { hooks: Default::default(), calls: Default::default(), error: RefCell::new(Some("gh: Not Found (HTTP 404)")) };
        let api = |m: &str, p: &str, b: Option<&Value>| gh.api(m, p, b);
        let mut s = Saved { id: "abc".into(), ..Default::default() };
        let t = sync_all(&api, &[Scope::repo("O/App"), Scope::org("acme")], &mut s, "https://x.trycloudflare.com");
        assert!(t.iter().all(|t| !t.ok) && t[0].error.contains("Admin dieses Repositorys") && t[1].error.contains("admin:org_hook"), "{t:?}");
        *gh.error.borrow_mut() = Some("gh: API rate limit exceeded (HTTP 403)");
        assert_eq!(sync_all(&api, &[Scope::repo("O/App")], &mut s, "https://x.trycloudflare.com")[0].error, "gh: API rate limit exceeded (HTTP 403)");
    }

    #[test]
    fn waits_longer_after_every_failure() {
        let mut w = Worker::default();
        let mut waits = Vec::new();
        for _ in 0..7 {
            w.failed("x".into());
            waits.push(w.next_start.unwrap().saturating_duration_since(Instant::now()).as_secs_f64().round() as u64);
        }
        assert_eq!(waits, [10, 20, 40, 80, 160, 300, 300]);
    }
}
