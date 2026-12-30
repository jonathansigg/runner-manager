//! Server mode (`--serve`): the web UI and its JSON API on a plain std::net HTTP server, plus the
//! Docker autoscaler (autoscale.rs). Meant for a NAS or a small server: one container, the
//! browser as the window.
//!
//! Settings from the environment: RM_BIND (default 0.0.0.0:8080), RM_PASSWORD (HTTP Basic
//! password, user name RM_USER or "admin"; empty = no login, for a trusted LAN).

use crate::autoscale::{self, Config};
use crate::gh;
use crate::gh_login;
use crate::history;
use crate::{caches, cleanup, cloudflare, joblog, profile_import, profiles, tunnel};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::OnceLock;
use std::time::Duration;

const INDEX: &str = include_str!("web/index.html");
const ICON: &[u8] = include_bytes!("../icons/icon.png");
const ICON_192: &[u8] = include_bytes!("../icons/icon-192.png");
const MANIFEST: &str = r##"{"name":"Runner Manager","short_name":"Runners","start_url":"/","display":"standalone","background_color":"#0b1122","theme_color":"#14224a","icons":[{"src":"/icon-192.png","sizes":"192x192","type":"image/png"},{"src":"/icon.png","sizes":"512x512","type":"image/png"}]}"##;
/// Room for the settings with all profiles.
const MAX_BODY: usize = 512 * 1024;

struct Auth {
    /// The expected `Authorization` header value, or `None` for open access.
    header: Option<String>,
}

pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

pub fn main() -> Result<(), String> {
    let bind = std::env::var("RM_BIND").ok().filter(|b| !b.trim().is_empty()).unwrap_or_else(|| "0.0.0.0:8080".into());
    let user = std::env::var("RM_USER").ok().filter(|u| !u.is_empty()).unwrap_or_else(|| "admin".into());
    let auth = match std::env::var("RM_PASSWORD").ok().filter(|p| !p.is_empty()) {
        Some(p) => Auth { header: Some(format!("Basic {}", base64(format!("{user}:{p}").as_bytes()))) },
        None => {
            eprintln!("WARNING: RM_PASSWORD is empty, the web UI is open to everyone who can reach {bind}.");
            Auth { header: None }
        }
    };
    // gh keeps its login (device flow) next to our settings; set before any thread starts
    if std::env::var_os("GH_CONFIG_DIR").is_none_or(|d| d.is_empty()) {
        std::env::set_var("GH_CONFIG_DIR", autoscale::data_dir().join("gh"));
    }
    let listener = TcpListener::bind(&bind).map_err(|e| format!("{bind}: {e}"))?;
    eprintln!("Runner Manager server on http://{bind} (data: {})", autoscale::data_dir().display());
    autoscale::load_token();
    autoscale::start();
    caches::start();
    cleanup::start();
    tunnel::start();
    let auth: &'static Auth = Box::leak(Box::new(auth));
    for stream in listener.incoming().flatten() {
        std::thread::spawn(move || {
            let _ = handle(stream, auth);
        });
    }
    Ok(())
}

fn handle(mut stream: TcpStream, auth: &Auth) -> std::io::Result<()> {
    if tunnel::is_tunnel_side(stream.local_addr()?.ip()) {
        // the tunnel's container: it gets the webhook's port and nothing else
        return Ok(());
    }
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
    let req = match read_request(&mut stream) {
        Some(r) => r,
        None => return respond(&mut stream, 400, "text/plain", b"bad request", &[]),
    };
    if let Some(expected) = &auth.header {
        let given = req.header("authorization").unwrap_or("");
        if !constant_eq(given.as_bytes(), expected.as_bytes()) {
            return respond(&mut stream, 401, "text/plain", b"login required", &[("WWW-Authenticate", "Basic realm=\"Runner Manager\"")]);
        }
    }
    let (status, ctype, body) = route(&req);
    let (status, body, extra) = shrink(&req, status, ctype, body);
    let extra: Vec<(&str, &str)> = extra.iter().map(|(k, v)| (*k, v.as_str())).collect();
    respond(&mut stream, status, ctype, &body, &extra)
}

type Headers = Vec<(&'static str, String)>;

/// Saves the phone's radio and battery: a state the page has already is answered with 304, the rest goes compressed.
fn shrink(req: &Request, status: u16, ctype: &str, body: Vec<u8>) -> (u16, Vec<u8>, Headers) {
    let mut extra = Headers::new();
    let path = req.path.split('?').next().unwrap_or("");
    if status == 200 && req.method == "GET" && path == "/api/state" {
        if let Some((tag, now)) = state_tag(&body) {
            let known = req.header("if-none-match") == Some(tag.as_str());
            // the page counts its durations from the manager's clock, which does not belong to the tag
            extra.extend([("ETag", tag), ("X-Now", now)]);
            if known {
                return (304, Vec::new(), extra);
            }
        }
    }
    let text = ctype.starts_with("text/") || ctype.starts_with("application/");
    if !text || body.len() < 1024 {
        return (status, body, extra);
    }
    extra.push(("Vary", "Accept-Encoding".into()));
    if !accepts_gzip(req.header("accept-encoding").unwrap_or("")) {
        return (status, body, extra);
    }
    static PAGE: OnceLock<Vec<u8>> = OnceLock::new();
    let small = if path == "/" { PAGE.get_or_init(|| gzip(&body, 9)).clone() } else { gzip(&body, 1) };
    extra.push(("Content-Encoding", "gzip".into()));
    (status, small, extra)
}

/// The tag of a state (everything but the time) and its time.
fn state_tag(body: &[u8]) -> Option<(String, String)> {
    let mut v: Value = serde_json::from_slice(body).ok()?;
    let now = v.as_object_mut()?.remove("now")?.to_string();
    let hash = Sha256::digest(v.to_string().as_bytes());
    Some((format!("\"{}\"", hash[..12].iter().map(|b| format!("{b:02x}")).collect::<String>()), now))
}

/// `gzip;q=0` says no.
fn accepts_gzip(list: &str) -> bool {
    list.split(',').any(|e| {
        let mut parts = e.split(';').map(str::trim);
        parts.next().is_some_and(|n| n.eq_ignore_ascii_case("gzip"))
            && !parts.any(|p| p.strip_prefix("q=").is_some_and(|q| q.trim().parse() == Ok(0.0)))
    })
}

fn gzip(body: &[u8], level: u32) -> Vec<u8> {
    let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(level));
    // writing to a Vec cannot fail
    z.write_all(body).and_then(|_| z.finish()).unwrap_or_default()
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut r = BufReader::new(stream.try_clone().ok()?);
    let mut req = read_head(&mut r)?;
    read_body(&mut r, &mut req, MAX_BODY).ok()?;
    Some(req)
}

/// The request line and the headers; the body is still empty.
pub(crate) fn read_head(r: &mut impl BufRead) -> Option<Request> {
    let mut line = String::new();
    r.by_ref().take(8192).read_line(&mut line).ok()?;
    let mut it = line.split_whitespace();
    let method = it.next()?.to_string();
    let path = it.next()?.to_string();
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        r.by_ref().take(8192).read_line(&mut h).ok()?;
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if headers.len() > 64 {
            return None;
        }
        let (k, v) = h.split_once(':')?;
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }
    Some(Request { method, path, headers, body: Vec::new() })
}

/// Reads the body, at most `max` bytes; the error is the status to answer with.
pub(crate) fn read_body(r: &mut impl BufRead, req: &mut Request, max: usize) -> Result<(), u16> {
    if req.header("transfer-encoding").is_some_and(|t| t.eq_ignore_ascii_case("chunked")) {
        let mut body = Vec::new();
        loop {
            let mut line = String::new();
            r.by_ref().take(256).read_line(&mut line).map_err(|_| 400u16)?;
            let size = line.split(';').next().unwrap_or("").trim();
            let len = usize::from_str_radix(size, 16).map_err(|_| 400u16)?;
            if len > max - body.len() {
                return Err(413);
            }
            if len == 0 {
                req.body = body;
                return Ok(());
            }
            let start = body.len();
            // and the end of the line
            body.resize(start + len + 2, 0);
            r.read_exact(&mut body[start..]).map_err(|_| 400u16)?;
            body.truncate(start + len);
        }
    }
    let len: usize = req.header("content-length").map_or(Ok(0), |v| v.parse()).map_err(|_| 400u16)?;
    if len > max {
        return Err(413);
    }
    req.body = vec![0; len];
    r.read_exact(&mut req.body).map_err(|_| 400u16)
}

pub(crate) fn respond(stream: &mut TcpStream, status: u16, ctype: &str, body: &[u8], extra: &[(&str, &str)]) -> std::io::Result<()> {
    let text = match status {
        200 => "OK",
        202 => "Accepted",
        204 => "No Content",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Content Too Large",
        429 => "Too Many Requests",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let mut head = format!(
        "HTTP/1.1 {status} {text}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

const JSON: &str = "application/json; charset=utf-8";

fn json_reply(v: Value) -> (u16, &'static str, Vec<u8>) {
    (200, JSON, v.to_string().into_bytes())
}

fn error_reply(status: u16, e: impl std::fmt::Display) -> (u16, &'static str, Vec<u8>) {
    (status, JSON, json!({ "error": e.to_string() }).to_string().into_bytes())
}

/// `%41` and `+` decoded; a broken escape stays as it is.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |i: usize| b.get(i).and_then(|c| (*c as char).to_digit(16));
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match (b[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 2;
            }
            (b'+', ..) => out.push(b' '),
            (c, ..) => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The part of the address after `?`, decoded.
struct Query(Vec<(String, String)>);

impl Query {
    fn parse(s: &str) -> Query {
        let pair = |p: &str| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (percent_decode(k), percent_decode(v))
        };
        Query(s.split('&').filter(|p| !p.is_empty()).map(pair).collect())
    }

    /// The first value of this name, "" without one.
    fn get(&self, name: &str) -> &str {
        self.0.iter().find(|(k, _)| k == name).map_or("", |(_, v)| v)
    }

    /// A count: `default` when missing or not a number, never outside 1..=max.
    fn count(&self, name: &str, default: usize, max: usize) -> usize {
        self.get(name).trim().parse().unwrap_or(default).clamp(1, max)
    }
}

/// Pure routing, so it can be tested without a socket.
pub fn route(req: &Request) -> (u16, &'static str, Vec<u8>) {
    let (path, query) = req.path.split_once('?').unwrap_or((&req.path, ""));
    let query = Query::parse(query);
    match (req.method.as_str(), path) {
        ("GET", "/") => (200, "text/html; charset=utf-8", INDEX.as_bytes().to_vec()),
        ("GET", "/icon.png") | ("GET", "/apple-touch-icon.png") | ("GET", "/favicon.ico") => (200, "image/png", ICON.to_vec()),
        ("GET", "/icon-192.png") => (200, "image/png", ICON_192.to_vec()),
        ("GET", "/manifest.webmanifest") => (200, "application/manifest+json", MANIFEST.as_bytes().to_vec()),
        ("GET", "/api/state") => {
            let mut v = autoscale::snapshot();
            let st = gh::recent_status();
            v["gh"] = json!({ "installed": st.installed, "signed_in": st.signed_in, "login": st.login });
            v["gh_login"] = gh_login::state();
            if query.get("logs") == "0" {
                // the output of the image builds: only two windows of the page show it
                if let Some(all) = v["profiles"]["status"].as_object_mut() {
                    all.values_mut().filter_map(Value::as_object_mut).for_each(|s| drop(s.remove("log")));
                }
            }
            json_reply(v)
        }
        ("GET", "/api/repos") => {
            let list = gh::repo_list_with_visibility();
            let public: Vec<&String> = list.iter().filter(|(_, p)| *p).map(|(n, _)| n).collect();
            json_reply(json!({ "repos": list.iter().map(|(n, _)| n).collect::<Vec<_>>(), "public": public, "orgs": gh::org_list() }))
        },
        ("GET", "/api/logs") => match autoscale::logs(query.get("name"), query.count("tail", 300, 2000)) {
            Ok(v) => json_reply(v),
            Err((status, e)) => error_reply(status, e),
        },
        ("GET", "/api/joblog") => match joblog::get(query.get("name"), query.get("rev").parse().unwrap_or(0), query.get("from").parse().unwrap_or(0)) {
            Ok(v) => json_reply(v),
            Err((status, e)) => error_reply(status, e),
        },
        ("GET", "/api/history") => {
            json_reply(history::store().query(query.get("q"), query.get("result"), query.count("limit", 200, history::MAX_ENTRIES)))
        }
        ("GET", "/api/profiles/detail") => match profiles::detail(&autoscale::config(), query.get("id")) {
            Some(v) => json_reply(v),
            None => error_reply(404, "Unbekanntes Profil / unknown profile"),
        },
        ("GET", "/api/profiles/search") => json_reply(profile_import::search(query.get("q"))),
        ("GET", "/api/profiles/preview") => match profile_import::preview(query.get("repo"), query.get("path")) {
            Ok(v) => json_reply(v),
            Err((status, e)) => error_reply(status, e),
        },
        ("POST", _) if path.starts_with("/api/") => {
            // a custom header cannot be sent cross-site without a CORS preflight, which is never
            // answered: the browser's saved password cannot be abused by another web page
            if req.header("x-requested-with") != Some("runner-manager") {
                return error_reply(403, "missing X-Requested-With");
            }
            let body: Value = if req.body.is_empty() { Value::Null } else { serde_json::from_slice(&req.body).unwrap_or(Value::Null) };
            match path {
                "/api/config" => match serde_json::from_value::<Config>(body) {
                    Ok(mut c) => match {
                        // has its own buttons: a page that is still open from before must not switch it off
                        c.webhook = autoscale::config().webhook;
                        autoscale::set_config(c)
                    } {
                        Ok(()) => json_reply(json!({ "ok": true })),
                        Err(e) => error_reply(400, e),
                    },
                    Err(e) => error_reply(400, e),
                },
                "/api/pause" => {
                    let mut c = autoscale::config();
                    c.paused = body["paused"].as_bool().unwrap_or(!c.paused);
                    match autoscale::set_config(c) {
                        Ok(()) => json_reply(json!({ "ok": true })),
                        Err(e) => error_reply(400, e),
                    }
                }
                "/api/cleanup" => {
                    let r = cleanup::run();
                    json_reply(json!({ "ok": r.errors.is_empty(), "removed": r }))
                }
                "/api/stop" => match body["name"].as_str() {
                    Some(n) => match autoscale::stop_runner(n) {
                        Ok(()) => json_reply(json!({ "ok": true })),
                        Err(e) => error_reply(400, e),
                    },
                    None => error_reply(400, "name missing"),
                },
                "/api/login" => match body["token"].as_str() {
                    Some(t) => match autoscale::login(t) {
                        Ok(login) => json_reply(json!({ "ok": true, "login": login })),
                        Err(e) => error_reply(400, e),
                    },
                    None => error_reply(400, "token missing"),
                },
                "/api/gh/login/start" => match gh_login::start(autoscale::device_login_done) {
                    Ok((code, url)) => json_reply(json!({ "code": code, "url": url })),
                    Err(e) => error_reply(400, e),
                },
                "/api/gh/login/cancel" => {
                    gh_login::cancel();
                    json_reply(json!({ "ok": true }))
                }
                "/api/logout" => {
                    autoscale::logout();
                    json_reply(json!({ "ok": true }))
                }
                "/api/profile/build" => match body["id"].as_str() {
                    Some(id) => match autoscale::approve_profile(id).and_then(|_| profiles::rebuild(&autoscale::config(), id)) {
                        Ok(()) => json_reply(json!({ "ok": true })),
                        Err(e) => error_reply(400, e),
                    },
                    None => error_reply(400, "id missing"),
                },
                "/api/profiles/import" => {
                    let text = |k: &str| body[k].as_str().unwrap_or("");
                    match profile_import::import(text("repo"), text("path"), text("sha256")) {
                        Ok(id) => json_reply(json!({ "ok": true, "id": id })),
                        Err((status, e)) => error_reply(status, e),
                    }
                }
                "/api/cache/clear" => match body["scope"].as_str() {
                    Some(s) => match caches::clear(s) {
                        Ok(()) => json_reply(json!({ "ok": true })),
                        Err(e) => error_reply(400, e),
                    },
                    None => error_reply(400, "scope missing"),
                },
                "/api/cache/clean" => {
                    caches::clean_now();
                    json_reply(json!({ "ok": true }))
                }
                "/api/webhook/setup" => match tunnel::setup_by_hand(body["token"].as_str().unwrap_or(""), body["public_url"].as_str().unwrap_or("")) {
                    Ok(()) => json_reply(json!({ "ok": true })),
                    Err(e) => error_reply(400, e),
                },
                "/api/webhook/stop" => match tunnel::stop() {
                    Ok(()) => json_reply(json!({ "ok": true })),
                    Err(e) => error_reply(400, e),
                },
                "/api/webhook/test" => match tunnel::start_test() {
                    Ok(()) => json_reply(json!({ "ok": true })),
                    Err(e) => error_reply(400, e),
                },
                "/api/cloudflare/login" | "/api/cloudflare/token" | "/api/cloudflare/setup" | "/api/cloudflare/check" | "/api/cloudflare/cancel" => {
                    let text = |k: &str| body[k].as_str().unwrap_or("");
                    let r = match path.rsplit('/').next().unwrap_or("") {
                        "login" => cloudflare::login(text("host")),
                        "token" => cloudflare::use_token(text("token"), text("host")),
                        "setup" => cloudflare::choose(text("host")),
                        "check" => cloudflare::check(),
                        _ => {
                            cloudflare::cancel();
                            Ok(())
                        }
                    };
                    match r {
                        Ok(()) => json_reply(json!({ "ok": true })),
                        Err(e) => error_reply(400, e),
                    }
                }
                "/api/webhook/check" => {
                    tunnel::check();
                    json_reply(json!({ "ok": true }))
                }
                "/api/refresh" => {
                    autoscale::kick();
                    json_reply(json!({ "ok": true }))
                }
                _ => error_reply(404, "not found"),
            }
        }
        _ => error_reply(404, "not found"),
    }
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        diff |= (a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0)) as usize;
    }
    diff == 0
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(base64(b"admin:secret"), "YWRtaW46c2VjcmV0");
        assert_eq!(base64(b"a"), "YQ==");
        assert_eq!(base64(b"ab"), "YWI=");
    }

    #[test]
    fn constant_time_compare() {
        assert!(constant_eq(b"abc", b"abc"));
        assert!(!constant_eq(b"abc", b"abd"));
        assert!(!constant_eq(b"abc", b"abcd"));
    }

    #[test]
    fn queries_are_decoded() {
        let q = Query::parse("q=a%2Fb+c%C3%A4&name=x&name=y&empty=&flag&bad=%zz%4&a%3Db=1&&tail=7");
        assert_eq!(q.get("q"), "a/b cä");
        assert_eq!(q.get("name"), "x");
        assert_eq!((q.get("empty"), q.get("flag"), q.get("none")), ("", "", ""));
        assert_eq!(q.get("bad"), "%zz%4");
        assert_eq!(q.get("a=b"), "1");
        assert_eq!(percent_decode("%"), "%");
        assert_eq!(percent_decode("%ff"), "\u{fffd}");
        assert_eq!(q.count("tail", 300, 2000), 7);
        let n = |s: &str| Query::parse(s).count("tail", 300, 2000);
        assert_eq!((n(""), n("tail=x"), n("tail=0"), n("tail=9999"), n("tail=-1")), (300, 300, 1, 2000, 300));
    }

    #[test]
    fn an_unchanged_state_is_not_sent_again() {
        let state = |now: u64, busy: u64| json!({ "now": now, "busy": busy }).to_string().into_bytes();
        let ask = |tag: &str, path: &str, body: Vec<u8>| shrink(&req("GET", path, &[("If-None-Match", tag)], ""), 200, JSON, body);
        let get = |h: &Headers, k: &str| h.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
        let (s, b, h) = ask("", "/api/state", state(100, 1));
        assert_eq!((s, b, get(&h, "X-Now").as_deref()), (200, state(100, 1), Some("100")));
        let tag = get(&h, "ETag").unwrap();
        // only the time has moved on
        let (s, b, h) = ask(&tag, "/api/state?logs=0", state(104, 1));
        assert_eq!((s, b.len(), get(&h, "X-Now").as_deref(), get(&h, "ETag")), (304, 0, Some("104"), Some(tag.clone())));
        let (s, _, h) = ask(&tag, "/api/state", state(104, 2));
        assert!(s == 200 && get(&h, "ETag").unwrap() != tag);
        // the other answers carry no tag
        assert_eq!(ask(&tag, "/api/history", state(104, 1)).2, Headers::new());
    }

    #[test]
    fn big_answers_are_compressed_for_those_who_ask() {
        let big = json!({ "items": vec!["runner"; 500] }).to_string().into_bytes();
        let ask = |accept: &str, path: &str, ctype: &str, body: &[u8]| shrink(&req("GET", path, &[("Accept-Encoding", accept)], ""), 200, ctype, body.to_vec());
        let unzip = |b: &[u8]| {
            let mut out = Vec::new();
            flate2::read::GzDecoder::new(b).read_to_end(&mut out).unwrap();
            out
        };
        let zipped = |h: &Headers| h.contains(&("Content-Encoding", "gzip".into()));
        let (_, b, h) = ask("gzip, deflate, br", "/api/history", JSON, &big);
        assert!(zipped(&h) && h.contains(&("Vary", "Accept-Encoding".into())) && b.len() < big.len() / 10);
        assert_eq!(unzip(&b), big);
        for _ in 0..2 {
            let (_, b, h) = ask("gzip", "/", "text/html; charset=utf-8", INDEX.as_bytes());
            assert!(zipped(&h) && unzip(&b) == INDEX.as_bytes());
        }
        for (accept, ctype, body) in [("", JSON, &big[..]), ("br, gzip;q=0", JSON, &big[..]), ("gzip", "image/png", ICON), ("gzip", JSON, &b"{}"[..])] {
            let (_, b, h) = ask(accept, "/x", ctype, body);
            assert!(!zipped(&h) && b == body, "{accept} {ctype}");
        }
    }

    #[test]
    fn shows_what_a_profile_holds() {
        let (s, _, b) = route(&req("GET", "/api/profiles/detail?id=go", &[], ""));
        let v: Value = serde_json::from_slice(&b).unwrap();
        assert_eq!((s, v["profile"]["label"].as_str()), (200, Some("Go")));
        assert!(v["dockerfile"].as_str().unwrap().starts_with("FROM ") && v["profile"]["setup"].as_str().unwrap().contains("go.dev"));
        assert_eq!(route(&req("GET", "/api/profiles/detail?id=../x", &[], "")).0, 404);
        // refused before anything is fetched
        for q in ["", "?repo=o/r", "?repo=o/r&path=a.txt", "?repo=../..&path=a.json", "?repo=o/r&path=a/../../b.json"] {
            assert_eq!(route(&req("GET", &format!("/api/profiles/preview{q}"), &[], "")).0, 400, "{q}");
        }
    }

    #[test]
    fn logs_need_a_proper_name() {
        for n in ["", "?name=", "?name=..%2Fautoscale", "?name=--help", "?name=a%00b"] {
            assert_eq!(route(&req("GET", &format!("/api/logs{n}"), &[], "")).0, 400, "{n}");
            assert_eq!(route(&req("GET", &format!("/api/joblog{n}"), &[], "")).0, 400, "{n}");
        }
    }

    #[test]
    fn serves_the_page_and_guards_posts() {
        let (s, t, b) = route(&req("GET", "/", &[], ""));
        assert_eq!((s, t.starts_with("text/html")), (200, true));
        assert!(String::from_utf8(b).unwrap().contains("<title>"));
        assert_eq!(route(&req("POST", "/api/refresh", &[], "")).0, 403);
        assert_eq!(route(&req("POST", "/api/refresh", &[("X-Requested-With", "runner-manager")], "")).0, 200);
        assert_eq!(route(&req("GET", "/icon.png", &[], "")).0, 200);
        assert!(serde_json::from_str::<Value>(MANIFEST).is_ok());
        assert_eq!(route(&req("GET", "/nope", &[], "")).0, 404);
        assert_eq!(route(&req("POST", "/api/config", &[("X-Requested-With", "runner-manager")], "{\"max_runners\":0}")).0, 400);
        for (path, body) in [
            ("/api/profile/build", "{}"),
            ("/api/profile/build", "{\"id\":\"base\"}"),
            ("/api/profile/build", "{\"id\":\"../x\"}"),
            ("/api/profiles/import", "{}"),
            ("/api/profiles/import", "{\"repo\":\"o/r\",\"path\":\"../user\",\"sha256\":\"x\"}"),
            ("/api/cache/clear", "{}"),
            ("/api/cache/clear", "{\"scope\":\"a b\"}"),
        ] {
            assert_eq!(route(&req("POST", path, &[], body)).0, 403);
            assert_eq!(route(&req("POST", path, &[("X-Requested-With", "runner-manager")], body)).0, 400, "{path} {body}");
        }
    }
}
