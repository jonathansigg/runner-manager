//! Server mode: a fixed address for the webhook in the user's own domain, set up by itself. The user signs in at
//! Cloudflare in the browser (`cloudflared tunnel login` in a container of its own gives us the link and then the
//! certificate, which holds a token for Cloudflare's API) or pastes an API token. With that: a tunnel, its
//! only way in (POST /hook at the host name, to the listener of hook.rs) and the DNS record. The rest is tunnel.rs, as
//! with a tunnel made by hand.
//!
//! `<data dir>/cloudflare.json` (mode 600) holds the token and what was made with it, so that all of it can be
//! taken away again. The token goes into the header of a request and nowhere else.

use crate::autoscale::{config, data_dir, event, write_private};
use crate::profile_import::base64;
use crate::tunnel::{self, run_docker, IMAGE, LABEL_ROLE};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

const API: &str = "https://api.cloudflare.com/client/v4";
const LIMIT: Duration = Duration::from_secs(30);
const LOGIN: &str = "runner-manager-login";
/// Where `cloudflared` puts the certificate: the home of the image's user.
const CERT: &str = "/home/nonroot/.cloudflared/cert.pem";
/// It gives up by itself after some 10 minutes.
const LOGIN_TIME: Duration = Duration::from_secs(900);
/// A domain whose name servers are not changed yet, and what could not be removed, are looked at again.
const AGAIN: Duration = Duration::from_secs(300);
/// Marks our DNS records.
const COMMENT: &str = "runner-manager";

// ---- what is kept ------------------------------------------------------------------------

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    token: String,
    /// "login" | "token"
    kind: String,
    /// What the certificate says: the account and the zone the user chose in the browser.
    account: String,
    zone: String,
    /// The host name the user wants.
    host: String,
    /// What we made: the tunnel, and the DNS record with its zone and name.
    tunnel: String,
    dns_zone: String,
    dns: String,
    dns_host: String,
    /// The listener the tunnel leads to.
    service: String,
    /// Switched off: everything has to go.
    drop: bool,
}

fn path() -> PathBuf {
    data_dir().join("cloudflare.json")
}

impl Saved {
    fn load() -> Option<Saved> {
        serde_json::from_str::<Saved>(&std::fs::read_to_string(path()).ok()?).ok().filter(|s| !s.token.is_empty())
    }

    fn save(&self) -> Result<(), String> {
        std::fs::create_dir_all(data_dir()).map_err(|e| e.to_string())?;
        let tmp = data_dir().join("cloudflare.json.tmp");
        write_private(&tmp, &serde_json::to_string(self).map_err(|e| e.to_string())?)?;
        std::fs::rename(&tmp, path()).map_err(|e| e.to_string())
    }
}

/// The certificate somewhere in this text (docker gives the file inside of a tar archive).
fn read_cert(text: &str) -> Option<Saved> {
    let body = text.split_once("-----BEGIN ARGO TUNNEL TOKEN-----")?.1.split_once("-----END")?.0;
    let v: Value = serde_json::from_slice(&base64(body)?).ok()?;
    let field = |k: &str| v[k].as_str().unwrap_or("").to_string();
    let s = Saved { token: field("apiToken"), kind: "login".into(), account: field("accountID"), zone: field("zoneID"), ..Default::default() };
    (!s.token.is_empty() && is_id(&s.account) && is_id(&s.zone)).then_some(s)
}

/// Ids go into the paths of requests.
fn is_id(s: &str) -> bool {
    (8..=64).contains(&s.len()) && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// The link in what `cloudflared tunnel login` says.
fn login_url(log: &str) -> Option<String> {
    let word = log.split_whitespace().find(|w| w.starts_with("https://dash.cloudflare.com/argotunnel?"))?;
    word.chars().all(|c| c.is_ascii_graphic() && !"<>\"'\\".contains(c)).then(|| word.to_string())
}

// ---- Cloudflare's API --------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct Failure {
    /// The HTTP status; 0 = no answer.
    status: u16,
    text: String,
}

impl Failure {
    fn denied(&self) -> bool {
        matches!(self.status, 401 | 403)
    }
}

type Api<'a> = &'a dyn Fn(&str, &str, Option<&Value>) -> Result<Value, Failure>;

/// Asks Cloudflare; gives back "result".
fn call(token: &str, method: &str, path: &str, body: Option<&Value>) -> Result<Value, Failure> {
    let base = std::env::var("RM_CLOUDFLARE_API").unwrap_or_else(|_| API.into());
    let r = ureq::AgentBuilder::new().timeout(LIMIT).redirects(0).build().request(method, &format!("{base}/{path}"));
    let r = r.set("Authorization", &format!("Bearer {token}")).set("User-Agent", "runner-manager");
    let answer = match body {
        Some(b) => r.set("Content-Type", "application/json").send_string(&b.to_string()),
        None => r.call(),
    };
    let (status, text) = match answer {
        Ok(a) | Err(ureq::Error::Status(_, a)) => (a.status(), a.into_string().unwrap_or_default()),
        Err(e) => return Err(Failure { status: 0, text: e.to_string().replace(token, "***") }),
    };
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if (200..300).contains(&status) && v["success"] != json!(false) {
        return Ok(v["result"].clone());
    }
    let said: Vec<String> = v["errors"].as_array().into_iter().flatten().map(|e| format!("{} ({})", e["message"].as_str().unwrap_or("?"), e["code"])).collect();
    let text = if said.is_empty() { format!("HTTP {status}") } else { format!("HTTP {status}: {}", said.join(", ")) };
    Err(Failure { status, text: text.replace(token, "***").chars().take(300).collect() })
}

/// A domain in the account.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
struct Zone {
    #[serde(skip)]
    id: String,
    #[serde(skip)]
    account: String,
    name: String,
    /// "active" | "pending" | "initializing" | "moved"
    status: String,
    name_servers: Vec<String>,
}

impl Zone {
    fn of(v: &Value) -> Option<Zone> {
        let text = |v: &Value| v.as_str().unwrap_or("").to_string();
        let z = Zone {
            id: text(&v["id"]),
            account: text(&v["account"]["id"]),
            name: text(&v["name"]).to_lowercase(),
            status: text(&v["status"]),
            name_servers: v["name_servers"].as_array().into_iter().flatten().map(text).collect(),
        };
        (is_id(&z.id) && !z.name.is_empty()).then_some(z)
    }

    fn has(&self, host: &str) -> bool {
        host == self.name || host.strip_suffix(&self.name).is_some_and(|h| h.ends_with('.'))
    }
}

/// The domains the token knows. A certificate may not be allowed to list them; then there is the one it is for.
fn zones(api: Api, s: &Saved) -> Result<Vec<Zone>, Failure> {
    let list = |v: &Value| v.as_array().into_iter().flatten().filter_map(Zone::of).collect::<Vec<_>>();
    let all = api("GET", "zones?per_page=50", None).map(|v| list(&v));
    if s.kind != "login" || all.as_ref().is_ok_and(|z| !z.is_empty()) {
        return all;
    }
    match api("GET", &format!("zones/{}", s.zone), None) {
        Ok(v) => Ok(Zone::of(&v).into_iter().collect()),
        // its name shows when the DNS record is made
        Err(e) if e.denied() => Ok(vec![Zone { id: s.zone.clone(), account: s.account.clone(), status: "active".into(), ..Default::default() }]),
        Err(e) => Err(e),
    }
}

/// What to do for the wanted host name.
#[derive(Debug, PartialEq)]
enum Next {
    Make(Zone),
    /// The user has to do something; the reason for the web UI.
    Ask(&'static str),
}

fn decide(zones: &[Zone], host: &str) -> Next {
    if zones.is_empty() {
        return Next::Ask("no_zone");
    }
    if host.is_empty() {
        return Next::Ask("choose");
    }
    // the closest one, should there be a.example.com and example.com
    let own = zones.iter().filter(|z| z.has(host)).max_by_key(|z| z.name.len());
    match own.or(zones.iter().find(|z| z.name.is_empty())) {
        None => Next::Ask("not_found"),
        Some(z) if z.status != "active" => Next::Ask("pending"),
        Some(z) => Next::Make(z.clone()),
    }
}

/// Makes the tunnel, unless there is ours already, and gives back its token.
fn make_tunnel(api: Api, s: &mut Saved, account: &str, save: &dyn Fn(&Saved) -> Result<(), String>) -> Result<String, String> {
    let text = |f: Failure| f.text;
    if !s.tunnel.is_empty() {
        match api("GET", &format!("accounts/{}/cfd_tunnel/{}/token", s.account, s.tunnel), None) {
            Ok(v) => return v.as_str().map(String::from).ok_or_else(|| "Cloudflare: no token".into()),
            // deleted by hand
            Err(e) if e.status == 404 => s.tunnel.clear(),
            Err(e) => return Err(e.text),
        }
    }
    let name = format!("runner-manager-{}", tunnel::random_hex(4)?);
    let made = api("POST", &format!("accounts/{account}/cfd_tunnel"), Some(&json!({ "name": name, "config_src": "cloudflare" }))).map_err(text)?;
    let id = made["id"].as_str().filter(|i| is_id(i)).ok_or("Cloudflare: tunnel without id")?;
    (s.tunnel, s.account) = (id.into(), account.into());
    save(s)?;
    match made["token"].as_str() {
        Some(t) => Ok(t.into()),
        None => api("GET", &format!("accounts/{account}/cfd_tunnel/{id}/token"), None).map_err(text)?.as_str().map(String::from).ok_or_else(|| "Cloudflare: no token".into()),
    }
}

/// The only thing the tunnel leads to.
fn make_way(api: Api, s: &Saved, host: &str, service: &str) -> Result<(), String> {
    let way = json!({ "config": { "ingress": [
        { "hostname": host, "path": "^/hook$", "service": service, "originRequest": {} },
        { "service": "http_status:404" },
    ] } });
    api("PUT", &format!("accounts/{}/cfd_tunnel/{}/configurations", s.account, s.tunnel), Some(&way)).map(|_| ()).map_err(|f| f.text)
}

/// Makes the DNS record. One of somebody else is never changed.
fn make_dns(api: Api, s: &mut Saved, zone: &Zone, host: &str) -> Result<(), String> {
    let target = format!("{}.cfargotunnel.com", s.tunnel);
    let base = format!("zones/{}/dns_records", zone.id);
    let record = json!({ "type": "CNAME", "name": host, "content": target, "proxied": true, "ttl": 1, "comment": COMMENT });
    let mut done = |id: &str| {
        (s.dns_zone, s.dns, s.dns_host) = (zone.id.clone(), id.into(), host.into());
        Ok(())
    };
    let made = api("GET", &format!("{base}?name={host}&per_page=100"), None).and_then(|all| {
        let there: Vec<&Value> = all.as_array().into_iter().flatten().filter(|r| r["name"] == host && matches!(r["type"].as_str(), Some("A" | "AAAA" | "CNAME"))).collect();
        match there[..] {
            [] => api("POST", &base, Some(&record)),
            [r] if r["type"] == "CNAME" && r["content"] == json!(target) => Ok(r.clone()),
            [r] if r["type"] == "CNAME" && r["comment"] == COMMENT && r["content"].as_str().is_some_and(|c| c.ends_with(".cfargotunnel.com")) => {
                api("PUT", &format!("{base}/{}", r["id"].as_str().unwrap_or("")), Some(&record))
            }
            _ => Err(Failure { status: 409, text: format!("Für {host} gibt es schon einen DNS-Eintrag, nimm einen anderen Namen / there is a DNS record for this name already, take another one") }),
        }
    });
    match made {
        Ok(r) => done(r["id"].as_str().filter(|i| is_id(i)).unwrap_or("")),
        // the certificate's own way, as `cloudflared tunnel route dns` does it
        Err(e) if e.denied() && s.kind == "login" => {
            let body = json!({ "type": "dns", "user_hostname": host, "overwrite_existing": false });
            let r = api("PUT", &format!("zones/{}/tunnels/{}/routes", zone.id, s.tunnel), Some(&body)).map_err(|f| f.text)?;
            let name = r["name"].as_str().unwrap_or(host).to_lowercase();
            if name != host {
                // Cloudflare puts a foreign name in front of its own domain
                return Err(format!("{host} gehört nicht zu der Domain, die du bei Cloudflare gewählt hast; dort gibt es jetzt den Eintrag {name}, bitte löschen / does not belong to the domain you chose at Cloudflare; there is a record {name} now, please delete it"));
            }
            (s.dns_zone, s.dns, s.dns_host) = (zone.id.clone(), String::new(), host.into());
            Ok(())
        }
        Err(e) => Err(e.text),
    }
}

/// Takes the DNS record away. Ok(false) = the token must not do that.
fn drop_dns(api: Api, s: &mut Saved) -> Result<bool, String> {
    if s.dns_host.is_empty() {
        return Ok(true);
    }
    let base = format!("zones/{}/dns_records", s.dns_zone);
    if s.dns.is_empty() {
        // made through the certificate's own way: its id is not known
        match api("GET", &format!("{base}?name={}&per_page=100", s.dns_host), None) {
            Ok(all) => {
                let target = format!("{}.cfargotunnel.com", s.tunnel);
                s.dns = all.as_array().into_iter().flatten().find(|r| r["name"] == json!(s.dns_host) && r["content"] == json!(target)).and_then(|r| r["id"].as_str()).filter(|i| is_id(i)).unwrap_or("").into();
            }
            Err(e) if e.denied() => return Ok(false),
            Err(e) => return Err(e.text),
        }
    }
    if !s.dns.is_empty() {
        match api("DELETE", &format!("{base}/{}", s.dns), None) {
            Ok(_) => {}
            Err(e) if e.status == 404 => {}
            Err(e) if e.denied() => return Ok(false),
            Err(e) => return Err(e.text),
        }
    }
    (s.dns, s.dns_zone, s.dns_host) = Default::default();
    Ok(true)
}

/// Takes the tunnel away; its container has to be gone. Ok(false) = the token must not do that.
fn drop_tunnel(api: Api, s: &mut Saved) -> Result<bool, String> {
    if s.tunnel.is_empty() {
        return Ok(true);
    }
    let base = format!("accounts/{}/cfd_tunnel/{}", s.account, s.tunnel);
    // connections of the container that has just ended would hold it
    let _ = api("DELETE", &format!("{base}/connections"), None);
    match api("DELETE", &base, None) {
        Ok(_) => {}
        Err(e) if e.status == 404 => {}
        Err(e) if e.denied() => return Ok(false),
        Err(e) => return Err(e.text),
    }
    s.tunnel.clear();
    Ok(true)
}

// ---- for the web UI ----------------------------------------------------------------------

#[derive(Default)]
struct State {
    /// Counts the starts: what an earlier one still finds out does not count any more.
    turn: u64,
    /// "off" | "login" | "ask" | "work" | "done" | "error"
    phase: &'static str,
    /// Why the user is asked: `Next::Ask`.
    code: &'static str,
    error: String,
    /// The link to sign in with.
    url: String,
    host: String,
    zones: Vec<Zone>,
    /// (what, "run" | "ok" | "bad")
    steps: Vec<(&'static str, &'static str)>,
    asked: Option<Instant>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// Held by whoever makes or removes something at Cloudflare.
static WORK: Mutex<()> = Mutex::new(());

fn state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    f(STATE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(|| State { phase: "off", ..Default::default() }))
}

fn working() -> MutexGuard<'static, ()> {
    WORK.lock().unwrap_or_else(|e| e.into_inner())
}

/// A new start: gives back its number.
fn begin(phase: &'static str, host: Option<&str>) -> u64 {
    state(|s| {
        let host = host.map_or_else(|| s.host.clone(), String::from);
        *s = State { turn: s.turn + 1, phase, host, zones: std::mem::take(&mut s.zones), ..Default::default() };
        s.turn
    })
}

/// Changes the state, unless there was another start.
fn now_at(turn: u64, f: impl FnOnce(&mut State)) -> bool {
    state(|s| {
        let mine = s.turn == turn;
        if mine {
            f(s);
        }
        mine
    })
}

/// Keeps it. Switched off meanwhile: with the mark that it has to go again.
fn keep(turn: u64, s: &Saved) -> Result<(), String> {
    state(|st| Saved { drop: s.drop || st.turn != turn && st.phase == "off", ..s.clone() }.save())
}

fn fail(turn: u64, e: String) {
    let new = now_at(turn, |s| {
        s.steps.iter_mut().filter(|(_, st)| *st == "run").for_each(|(_, st)| *st = "bad");
        (s.phase, s.error) = ("error", e.clone());
    });
    if new {
        event("error", format!("Cloudflare: {e}"));
    }
}

pub fn snapshot() -> Value {
    let saved = Saved::load().filter(|s| !s.drop);
    state(|s| {
        let made = saved.as_ref().is_some_and(|s| !s.tunnel.is_empty());
        json!({
            "phase": if s.phase == "off" && made { "done" } else { s.phase },
            "code": s.code,
            "error": s.error,
            "url": s.url,
            "host": if s.host.is_empty() { saved.as_ref().map_or("", |s| &s.host) } else { &s.host },
            "zones": s.zones,
            "steps": s.steps.iter().map(|(id, st)| json!({ "id": id, "state": st })).collect::<Vec<_>>(),
            "signed_in": saved.is_some(),
            "made": made,
        })
    })
}

// ---- signing in --------------------------------------------------------------------------

/// "hooks.example.com"; "" stays "".
fn host_name(s: &str) -> Result<String, String> {
    if s.trim().is_empty() {
        return Ok(String::new());
    }
    tunnel::public_url(s).map(|u| u.trim_start_matches("https://").to_string())
}

/// Starts the sign-in in the browser. Once it is done and the domain is clear, everything is set up by itself.
pub fn login(host: &str) -> Result<(), String> {
    let host = host_name(host)?;
    let turn = begin("login", Some(&host));
    std::thread::spawn(move || {
        let r = sign_in(turn);
        let _ = run_docker(&["rm", "-f", LOGIN], None);
        match r {
            Ok(Some(s)) => connect(turn, Saved { host, ..s }),
            Ok(None) => {}
            Err(e) => fail(turn, e),
        }
    });
    Ok(())
}

/// Ok(None) = somebody started something else meanwhile.
fn sign_in(turn: u64) -> Result<Option<Saved>, String> {
    clear_login_container();
    // without the internet the one that is there does it, or `run` says why not
    let _ = run_docker(&["pull", IMAGE], None);
    if !now_at(turn, |_| ()) {
        return Ok(None);
    }
    let role = format!("{LABEL_ROLE}=login");
    run_docker(&["run", "-d", "--name", LOGIN, "--restart", "no", "--cap-drop", "ALL", "--security-opt", "no-new-privileges", "--label", &role, IMAGE, "tunnel", "login"], None)?;
    let start = Instant::now();
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let mut c = crate::autoscale::docker();
        c.args(["logs", "--tail", "200", LOGIN]);
        let log = crate::sys::run(c, None)?.text();
        let url = login_url(&log);
        if !now_at(turn, |s| s.url = url.clone().unwrap_or_default()) {
            return Ok(None);
        }
        let running = run_docker(&["container", "inspect", "--format", "{{.State.Running}}", LOGIN], None)?;
        if running != "true" {
            let file = run_docker(&["cp", &format!("{LOGIN}:{CERT}"), "-"], None).ok();
            return match file.as_deref().and_then(read_cert) {
                Some(s) => Ok(Some(s)),
                None => Err("Die Anmeldung wurde nicht abgeschlossen, bitte neu starten / the sign-in was not completed, please start again".into()),
            };
        }
        if start.elapsed() > LOGIN_TIME {
            return Err("Die Anmeldung hat zu lange gedauert / the sign-in took too long".into());
        }
    }
}

fn clear_login_container() {
    if run_docker(&["container", "inspect", "--format", "{{.Id}}", LOGIN], None).is_ok_and(|id| !id.is_empty()) {
        let _ = run_docker(&["rm", "-f", LOGIN], None);
    }
}

/// At the start of the program: a sign-in that was under way is over, and one that waits for the domain goes on.
pub fn clear_login() {
    clear_login_container();
    if Saved::load().is_some_and(|s| s.tunnel.is_empty() && !s.drop) {
        let _ = check();
    }
}

/// With an API token instead.
pub fn use_token(token: &str, host: &str) -> Result<(), String> {
    let (token, host) = (token.trim().to_string(), host_name(host)?);
    if !(20..=400).contains(&token.len()) || !token.chars().all(|c| c.is_ascii_alphanumeric() || "_-".contains(c)) {
        return Err("Kein gültiges API-Token / not a valid API token".into());
    }
    let turn = begin("work", Some(&host));
    std::thread::spawn(move || connect(turn, Saved { token, kind: "token".into(), host, ..Default::default() }));
    Ok(())
}

/// Signed in: goes on with the new token.
fn connect(turn: u64, new: Saved) {
    let _work = working();
    match Saved::load().filter(|old| !old.tunnel.is_empty()) {
        // what was made before is taken over
        Some(old) => go_on(turn, Saved { token: new.token, kind: new.kind, host: new.host, zone: if new.zone.is_empty() { old.zone.clone() } else { new.zone }, ..old }),
        None => go_on(turn, new),
    }
}

/// Goes on with the token we have, perhaps with another host name.
fn resume(host: Option<String>) -> Result<(), String> {
    let s = Saved::load().filter(|s| !s.drop).ok_or("Nicht bei Cloudflare angemeldet / not signed in at Cloudflare")?;
    let turn = begin("work", Some(host.as_ref().unwrap_or(&s.host)));
    std::thread::spawn(move || {
        let _work = working();
        // what an earlier one was still doing is done now
        if let Some(s) = Saved::load().filter(|s| !s.drop) {
            go_on(turn, Saved { host: host.unwrap_or_else(|| s.host.clone()), ..s });
        }
    });
    Ok(())
}

/// Looks at the domains again: one was added, or its name servers have changed.
pub fn check() -> Result<(), String> {
    resume(None)
}

/// Another host name, once signed in.
pub fn choose(host: &str) -> Result<(), String> {
    match host_name(host)? {
        h if h.is_empty() => Err("Hostname fehlt / host name missing".into()),
        h => resume(Some(h)),
    }
}

/// Stops the sign-in, and forgets it when nothing was made with it.
pub fn cancel() {
    if state(|s| s.phase == "work") {
        return;
    }
    halt();
    state(|_| {
        if Saved::load().is_some_and(|s| s.tunnel.is_empty()) {
            let _ = std::fs::remove_file(path());
        }
    });
}

/// What is under way does not count any more.
pub fn halt() {
    begin("off", Some(""));
    state(|s| s.zones.clear());
}

/// A domain that waits for its name servers is looked at now and then.
pub fn tick() {
    if state(|s| s.phase == "ask" && s.code == "pending" && s.asked.is_some_and(|t| t.elapsed() > AGAIN)) {
        let _ = check();
    }
}

// ---- setting up --------------------------------------------------------------------------

fn go_on(turn: u64, mut s: Saved) {
    if let Err(e) = try_go_on(turn, &mut s) {
        fail(turn, e);
    }
}

fn try_go_on(turn: u64, s: &mut Saved) -> Result<(), String> {
    let token = s.token.clone();
    let api = |m: &str, p: &str, b: Option<&Value>| call(&token, m, p, b);
    now_at(turn, |st| (st.phase, st.url) = ("work", String::new()));
    if s.drop {
        // switched off a moment ago: first that has to be done
        remove(&api, s)?;
    }
    let zones = zones(&api, s).map_err(|e| {
        if e.denied() { format!("Cloudflare nimmt das Token nicht an / Cloudflare does not accept the token ({})", e.text) } else { e.text }
    })?;
    // the token works; a cancelled sign-in is not kept
    if !now_at(turn, |st| st.zones = zones.clone()) {
        return Ok(());
    }
    keep(turn, s)?;
    let zone = match decide(&zones, &s.host) {
        Next::Make(z) => z,
        Next::Ask(code) => {
            now_at(turn, |st| (st.phase, st.code, st.asked) = ("ask", code, Some(Instant::now())));
            return Ok(());
        }
    };
    now_at(turn, |st| st.steps = vec![("tunnel", "run"), ("dns", "wait")]);
    let host = s.host.clone();
    let account = if zone.account.is_empty() { s.account.clone() } else { zone.account.clone() };
    if !is_id(&account) {
        return Err("Cloudflare: Konto unbekannt / account unknown".into());
    }
    if !s.tunnel.is_empty() && s.account != account {
        remove(&api, s)?;
    }
    let service = tunnel::service()?;
    let tunnel_token = make_tunnel(&api, s, &account, &|s| keep(turn, s))?;
    make_way(&api, s, &host, &service)?;
    s.service = service;
    keep(turn, s)?;
    now_at(turn, |st| st.steps = vec![("tunnel", "ok"), ("dns", "run")]);
    if !s.dns_host.is_empty() && s.dns_host != host {
        drop_dns(&api, s)?;
        keep(turn, s)?;
    }
    make_dns(&api, s, &zone, &host)?;
    keep(turn, s)?;
    // all at once: either it was switched off before this, or it is switched off after it
    let mut r = Ok(());
    let mine = now_at(turn, |st| {
        r = tunnel::setup(&tunnel_token, &host);
        if r.is_ok() {
            (st.phase, st.steps) = ("done", vec![("tunnel", "ok"), ("dns", "ok")]);
        }
    });
    r?;
    if !mine {
        tunnel::wake();
        return Ok(());
    }
    event("info", format!("Cloudflare: Tunnel und DNS-Eintrag für {host} eingerichtet / tunnel and DNS record set up"));
    Ok(())
}

/// The listener has another address than when the tunnel was made.
pub fn lead_to(service: &str) {
    let _work = working();
    let Some(mut s) = Saved::load().filter(|s| !s.drop && !s.tunnel.is_empty() && !s.service.is_empty() && s.service != service) else { return };
    if config().webhook.public_url != format!("https://{}", s.dns_host) {
        return;
    }
    let token = s.token.clone();
    let api = |m: &str, p: &str, b: Option<&Value>| call(&token, m, p, b);
    let r = make_way(&api, &s, &s.dns_host, service).and_then(|_| {
        s.service = service.into();
        s.save()
    });
    if let Err(e) = r {
        event("error", format!("Cloudflare: {e}"));
    }
}

// ---- removing ----------------------------------------------------------------------------

/// Switched off, or another tunnel is used now: what was made goes with the next look of tunnel.rs, once the
/// tunnel's container is gone.
pub fn drop_it() -> Result<(), String> {
    halt();
    *later() = None;
    // see `keep`
    state(|_| Saved::load().map_or(Ok(()), |s| Saved { drop: true, ..s }.save()))
}

/// The last try to remove everything, if it failed.
fn later() -> MutexGuard<'static, Option<(Instant, String)>> {
    static LATER: Mutex<Option<(Instant, String)>> = Mutex::new(None);
    LATER.lock().unwrap_or_else(|e| e.into_inner())
}

/// Removes what `drop_it` marked. Err = it is still there; the next try comes later.
pub fn remove_dropped() -> Result<(), String> {
    let marked = || Saved::load().filter(|s| s.drop);
    if marked().is_none() {
        return Ok(());
    }
    if let Some((_, e)) = later().as_ref().filter(|(t, _)| t.elapsed() < AGAIN) {
        return Err(e.clone());
    }
    let _work = working();
    // a new sign-in may have done it
    let Some(mut s) = marked() else { return Ok(()) };
    let token = s.token.clone();
    if let Err(e) = remove(&|m, p, b| call(&token, m, p, b), &mut s) {
        let e = format!("Tunnel oder DNS-Eintrag bei Cloudflare sind noch da, neuer Versuch in 5 Minuten / tunnel or DNS record at Cloudflare are still there, next try in 5 minutes: {e}");
        event("error", &e);
        *later() = Some((Instant::now(), e.clone()));
        return Err(e);
    }
    *later() = None;
    std::fs::remove_file(path()).map_err(|e| e.to_string())?;
    event("info", "Cloudflare: Tunnel, DNS-Eintrag und Anmeldung entfernt / tunnel, DNS record and sign-in removed");
    Ok(())
}

/// DNS record and tunnel. What the token must not remove (any more) is told and left to the user.
fn remove(api: Api, s: &mut Saved) -> Result<(), String> {
    let (host, id) = (s.dns_host.clone(), s.tunnel.clone());
    let dns = drop_dns(api, s);
    let tunnel = drop_tunnel(api, s);
    let _ = s.save();
    let mut left = Vec::new();
    if !dns? {
        left.push(format!("DNS {host}"));
    }
    if !tunnel? {
        left.push(format!("Tunnel {id}"));
    }
    if !left.is_empty() {
        event("warn", format!("Cloudflare: Keine Rechte, bitte selbst löschen / no permission, please delete yourself: {}. https://dash.cloudflare.com/", left.join(", ")));
    }
    (s.dns, s.dns_zone, s.dns_host, s.tunnel, s.service, s.drop) = Default::default();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const ACCOUNT: &str = "699d98642c564d2e855e9661899b7252";
    const ZONE: &str = "023e105f4ecef8ad9ca31a8372d0c353";
    const TUNNEL: &str = "c1744f8b-faa1-48a4-9e5c-02ac921467fa";

    #[test]
    fn reads_the_certificate_out_of_the_archive() {
        // {"zoneID":"023e105f4ecef8ad9ca31a8372d0c353","accountID":"699d98642c564d2e855e9661899b7252","apiToken":"v1.0-abcdefghijklmnop"}
        let body = "eyJ6b25lSUQiOiIwMjNlMTA1ZjRlY2VmOGFkOWNhMzFhODM3MmQwYzM1MyIsImFj\nY291bnRJRCI6IjY5OWQ5ODY0MmM1NjRkMmU4NTVlOTY2MTg5OWI3MjUyIiwiYXBp\nVG9rZW4iOiJ2MS4wLWFiY2RlZmdoaWprbG1ub3AifQ==";
        let tar = format!("cert.pem\0\0\0000600\0-----BEGIN ARGO TUNNEL TOKEN-----\n{body}\n-----END ARGO TUNNEL TOKEN-----\n\0\0\0");
        let s = read_cert(&tar).unwrap();
        assert_eq!((s.token.as_str(), s.kind.as_str(), s.account.as_str(), s.zone.as_str()), ("v1.0-abcdefghijklmnop", "login", ACCOUNT, ZONE));
        assert!(read_cert("").is_none() && read_cert("-----BEGIN ARGO TUNNEL TOKEN-----\nYQ==\n-----END ARGO TUNNEL TOKEN-----").is_none());
    }

    #[test]
    fn finds_the_link_to_sign_in() {
        let log = "Please open the following URL and log in with your Cloudflare account:\n\nhttps://dash.cloudflare.com/argotunnel?aud=&callback=https%3A%2F%2Flogin.cloudflareaccess.org%2Fabc%3D\n\nLeave cloudflared running to download the cert automatically.\n";
        assert_eq!(login_url(log).unwrap(), "https://dash.cloudflare.com/argotunnel?aud=&callback=https%3A%2F%2Flogin.cloudflareaccess.org%2Fabc%3D");
        for no in ["", "https://evil.com/argotunnel?x", "https://dash.cloudflare.com/argotunnel?\"><script>"] {
            assert_eq!(login_url(no), None);
        }
    }

    fn zone(name: &str, status: &str) -> Zone {
        Zone { id: ZONE.into(), account: ACCOUNT.into(), name: name.into(), status: status.into(), name_servers: vec!["a.ns.cloudflare.com".into()] }
    }

    #[test]
    fn says_what_is_missing_at_the_domain() {
        let z = [zone("example.com", "active"), zone("sub.example.com", "active"), zone("new.cloud", "pending")];
        assert_eq!(decide(&[], "hooks.example.com"), Next::Ask("no_zone"));
        assert_eq!(decide(&z, ""), Next::Ask("choose"));
        assert_eq!(decide(&z, "hooks.other.com"), Next::Ask("not_found"));
        assert_eq!(decide(&z, "hooks.notexample.com"), Next::Ask("not_found"));
        assert_eq!(decide(&z, "hooks.new.cloud"), Next::Ask("pending"));
        assert_eq!(decide(&z, "hooks.example.com"), Next::Make(z[0].clone()));
        assert_eq!(decide(&z, "hooks.sub.example.com"), Next::Make(z[1].clone()));
        // a certificate that may not read the name of its domain
        assert!(matches!(decide(&[zone("", "active")], "hooks.example.com"), Next::Make(_)));
    }

    /// A Cloudflare with these DNS records; notes every change.
    #[derive(Default)]
    struct Fake {
        records: RefCell<Vec<Value>>,
        calls: RefCell<Vec<String>>,
        /// Requests whose path has this in it are refused with this status.
        refuse: RefCell<Option<(&'static str, u16)>>,
    }

    impl Fake {
        fn api(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, Failure> {
            if let Some((p, status)) = *self.refuse.borrow() {
                if path.contains(p) {
                    return Err(Failure { status, text: format!("HTTP {status}") });
                }
            }
            if method != "GET" {
                self.calls.borrow_mut().push(format!("{method} {path}").replace(ACCOUNT, "A").replace(ZONE, "Z").replace(TUNNEL, "T"));
            }
            let mut all = self.records.borrow_mut();
            Ok(match (method, path) {
                ("POST", p) if p.ends_with("/cfd_tunnel") => json!({ "id": TUNNEL, "token": "eyJtoken" }),
                ("GET", p) if p.ends_with("/token") => json!("eyJtoken"),
                ("GET", p) if p.contains("/dns_records?") => json!(*all),
                ("POST", p) if p.ends_with("/dns_records") => {
                    let mut r = body.unwrap().clone();
                    r["id"] = json!("record0001");
                    all.push(r.clone());
                    r
                }
                ("PUT", p) if p.contains("/dns_records/") => {
                    let id = p.rsplit('/').next().unwrap();
                    let r = all.iter_mut().find(|r| r["id"] == id).unwrap();
                    r["content"] = body.unwrap()["content"].clone();
                    r.clone()
                }
                ("DELETE", p) if p.contains("/dns_records/") => {
                    let id = p.rsplit('/').next().unwrap();
                    all.retain(|r| r["id"] != id);
                    json!({ "id": id })
                }
                ("PUT", p) if p.ends_with("/routes") => json!({ "cname": "new", "name": if body.unwrap()["user_hostname"] == "hooks.example.com" { "hooks.example.com" } else { "x.example.com" } }),
                _ => Value::Null,
            })
        }

        fn calls(&self) -> Vec<String> {
            std::mem::take(&mut self.calls.borrow_mut())
        }
    }

    #[test]
    fn makes_everything_and_takes_it_away() {
        let cf = Fake::default();
        let api = |m: &str, p: &str, b: Option<&Value>| cf.api(m, p, b);
        let other = json!({ "id": "other00001", "type": "A", "name": "www.example.com", "content": "192.0.2.1" });
        cf.records.borrow_mut().push(other.clone());
        let mut s = Saved { token: "t".into(), kind: "token".into(), ..Default::default() };
        let z = zone("example.com", "active");
        let saves = RefCell::new(0);
        let save = |_: &Saved| { *saves.borrow_mut() += 1; Ok(()) };

        assert_eq!(make_tunnel(&api, &mut s, ACCOUNT, &save).unwrap(), "eyJtoken");
        // known at once: it can be removed even if the next step fails
        assert_eq!((s.tunnel.as_str(), *saves.borrow()), (TUNNEL, 1));
        make_way(&api, &s, "hooks.example.com", "http://runner-manager-hook:8081").unwrap();
        make_dns(&api, &mut s, &z, "hooks.example.com").unwrap();
        assert_eq!(cf.calls(), ["POST accounts/A/cfd_tunnel", "PUT accounts/A/cfd_tunnel/T/configurations", "POST zones/Z/dns_records"]);
        let r = cf.records.borrow()[1].clone();
        assert_eq!((&r["type"], &r["proxied"], r["content"].as_str()), (&json!("CNAME"), &json!(true), Some(format!("{TUNNEL}.cfargotunnel.com").as_str())));
        assert_eq!((s.dns.as_str(), s.dns_host.as_str()), ("record0001", "hooks.example.com"));

        // again: nothing new
        make_tunnel(&api, &mut s, ACCOUNT, &save).unwrap();
        make_dns(&api, &mut s, &z, "hooks.example.com").unwrap();
        assert!(cf.calls().is_empty());
        // one of ours that was left behind leads to the new tunnel, one of somebody else is not touched
        cf.records.borrow_mut()[1]["content"] = json!("old.cfargotunnel.com");
        make_dns(&api, &mut s, &z, "hooks.example.com").unwrap();
        assert_eq!(cf.calls(), ["PUT zones/Z/dns_records/record0001"]);
        assert!(make_dns(&api, &mut s, &z, "www.example.com").unwrap_err().contains("already"));
        assert!(cf.calls().is_empty() && s.dns_host == "hooks.example.com");

        // Cloudflare does not answer: it stays known, for the next try
        *cf.refuse.borrow_mut() = Some(("cfd_tunnel", 500));
        assert_eq!((drop_dns(&api, &mut s), drop_tunnel(&api, &mut s)), (Ok(true), Err("HTTP 500".into())));
        assert_eq!((s.dns.as_str(), s.tunnel.as_str()), ("", TUNNEL));
        *cf.refuse.borrow_mut() = None;
        cf.calls();
        assert_eq!((drop_dns(&api, &mut s), drop_tunnel(&api, &mut s)), (Ok(true), Ok(true)));
        assert_eq!(cf.calls(), ["DELETE accounts/A/cfd_tunnel/T/connections", "DELETE accounts/A/cfd_tunnel/T"]);
        assert_eq!(*cf.records.borrow(), [other]);
        // gone already, or the token is
        s.tunnel = TUNNEL.into();
        *cf.refuse.borrow_mut() = Some(("cfd_tunnel", 404));
        assert_eq!(drop_tunnel(&api, &mut s), Ok(true));
        s.tunnel = TUNNEL.into();
        *cf.refuse.borrow_mut() = Some(("cfd_tunnel", 403));
        assert_eq!(drop_tunnel(&api, &mut s), Ok(false));
    }

    #[test]
    fn a_certificate_may_do_less_than_a_token() {
        let cf = Fake { refuse: RefCell::new(Some(("dns_records", 403))), ..Default::default() };
        let api = |m: &str, p: &str, b: Option<&Value>| cf.api(m, p, b);
        let mut s = Saved { token: "t".into(), kind: "login".into(), account: ACCOUNT.into(), zone: ZONE.into(), tunnel: TUNNEL.into(), ..Default::default() };
        let z = zone("example.com", "active");
        make_dns(&api, &mut s, &z, "hooks.example.com").unwrap();
        assert_eq!((cf.calls(), s.dns.as_str(), s.dns_host.as_str()), (vec!["PUT zones/Z/tunnels/T/routes".to_string()], "", "hooks.example.com"));
        assert_eq!(drop_dns(&api, &mut s), Ok(false));
        // the name of another domain
        assert!(make_dns(&api, &mut s, &z, "hooks.other.com").unwrap_err().contains("x.example.com"));
        // a pasted token without the right says so
        s.kind = "token".into();
        assert_eq!(make_dns(&api, &mut s, &z, "hooks.example.com"), Err("HTTP 403".into()));

        // and it may not list the domains
        *cf.refuse.borrow_mut() = Some(("zones", 403));
        assert!(zones(&api, &s).is_err());
        s.kind = "login".into();
        assert_eq!(zones(&api, &s).unwrap(), [Zone { id: ZONE.into(), account: ACCOUNT.into(), status: "active".into(), ..Default::default() }]);
    }
}
