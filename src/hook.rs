//! Server mode: the listener for GitHub's webhook, so that a waiting job gets its runner at once.
//!
//! This is the only thing of the manager that can be reached from the internet (through the tunnel,
//! tunnel.rs). It is a listener of its own, apart from the web UI, and knows one request: `POST /hook` with
//! GitHub's signature. What it learns goes to the autoscaler: the job of the event for the queue, and a nudge
//! to look now. The regular look stays; an event that gets lost only costs time.

use crate::autoscale::{self, now};
use crate::gh::Scope;
use crate::server::{read_body, read_head, respond};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use std::collections::{HashSet, VecDeque};
use std::io::{BufReader, Read};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const PATH: &str = "/hook";
/// GitHub sends at most 25 MB, but a `workflow_job` event has some 20 KB.
const MAX_BODY: usize = 1024 * 1024;
/// For one request from its first to its last byte. GitHub itself gives up after 10 seconds.
const DEADLINE: Duration = Duration::from_secs(10);
const MAX_CONNECTIONS: usize = 24;
/// Requests at once, and how many more every second.
const RATE: (f64, f64) = (300.0, 10.0);
/// Jobs of events that wait for a runner.
const MAX_JOBS: usize = 500;
/// A job that is not in GitHub's lists is asked about after this time: the event that somebody took it may
/// have got lost. So many per look, and none is kept longer than GitHub lets a job wait.
const RECHECK: Duration = Duration::from_secs(60);
const RECHECKS: usize = 5;
const MAX_WAIT: Duration = Duration::from_secs(86_400);
/// Finished or running jobs to remember: their "queued" may come late.
const MAX_GONE: usize = 1000;

type HmacSha256 = Hmac<Sha256>;

// ---- what came in ------------------------------------------------------------------------

struct Job {
    id: u64,
    repo: String,
    /// `workflow_job` of the event: the same as in the answers of GitHub's API.
    job: Value,
    since: Instant,
    checked: Instant,
}

#[derive(Default)]
struct Inbox {
    jobs: Vec<Job>,
    gone: VecDeque<u64>,
    /// Who took which job: the runner's name, and the job.
    taken: VecDeque<(String, crate::history::Job)>,
    /// Signed events, the last one and when.
    count: u64,
    last: Option<(u64, String)>,
    /// Requests without a valid signature.
    refused: u64,
    last_refused: Option<u64>,
    /// The words of our own pings that came in through the tunnel (probe.rs).
    probes: VecDeque<String>,
}

static INBOX: Mutex<Option<Inbox>> = Mutex::new(None);

fn inbox<T>(f: impl FnOnce(&mut Inbox) -> T) -> T {
    f(INBOX.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Inbox::default))
}

impl Inbox {
    /// A signed event. Returns whether the autoscaler should look now.
    fn event(&mut self, name: &str, v: &Value) -> bool {
        if let Some(word) = v["rm_probe"].as_str() {
            self.probes.push_front(word.to_string());
            self.probes.truncate(20);
            return false;
        }
        self.count += 1;
        let action = v["action"].as_str().unwrap_or("");
        self.last = Some((now(), if action.is_empty() { name.to_string() } else { format!("{name} {action}") }));
        if name != "workflow_job" {
            return false;
        }
        let (Some(id), Some(repo)) = (v["workflow_job"]["id"].as_u64(), v["repository"]["full_name"].as_str().filter(|r| Scope::repo(r).valid())) else { return false };
        match action {
            "queued" => {
                if self.gone.contains(&id) || self.jobs.iter().any(|j| j.id == id) {
                    return false;
                }
                if self.jobs.len() >= MAX_JOBS {
                    self.jobs.remove(0);
                }
                self.jobs.push(Job { id, repo: repo.into(), job: v["workflow_job"].clone(), since: Instant::now(), checked: Instant::now() });
                true
            }
            "in_progress" | "completed" => {
                let text = |k: &str| v["workflow_job"][k].as_str().unwrap_or("").to_string();
                let runner = text("runner_name");
                if !runner.is_empty() && !self.taken.iter().any(|(r, _)| *r == runner) {
                    self.taken.push_front((runner, crate::history::Job { name: text("name"), repo: repo.into(), url: text("html_url"), workflow: text("workflow_name") }));
                    self.taken.truncate(MAX_GONE);
                }
                self.jobs.retain(|j| j.id != id);
                if !self.gone.contains(&id) {
                    self.gone.push_front(id);
                    self.gone.truncate(MAX_GONE);
                }
                action == "completed"
            }
            // "waiting": for an approval, no runner can take it yet
            _ => false,
        }
    }
}

/// The jobs GitHub has told us about that nobody has taken yet: (repository, job). `seen` are the addresses
/// of those in GitHub's lists right now; `status` asks for the state of one, `None` = no answer.
pub fn jobs(seen: &HashSet<String>, status: impl Fn(&str, u64) -> Option<String>) -> Vec<(String, Value)> {
    let mut old: Vec<(Instant, u64, String)> = inbox(|i| {
        i.jobs.retain(|j| j.since.elapsed() < MAX_WAIT);
        for j in i.jobs.iter_mut().filter(|j| j.job["html_url"].as_str().is_some_and(|u| seen.contains(u))) {
            j.checked = Instant::now();
        }
        i.jobs.iter().filter(|j| j.checked.elapsed() >= RECHECK).map(|j| (j.checked, j.id, j.repo.clone())).collect()
    });
    old.sort();
    for (_, id, repo) in old.into_iter().take(RECHECKS) {
        let s = status(&repo, id);
        inbox(|i| match s.as_deref() {
            Some("queued") | None => i.jobs.iter_mut().filter(|j| j.id == id).for_each(|j| j.checked = Instant::now()),
            _ => i.jobs.retain(|j| j.id != id),
        });
    }
    inbox(|i| i.jobs.iter().map(|j| (j.repo.clone(), j.job.clone())).collect())
}

/// The job of a runner, if GitHub has told us.
pub fn job_of(runner: &str) -> Option<crate::history::Job> {
    inbox(|i| i.taken.iter().find(|(r, _)| r == runner).map(|(_, j)| j.clone()))
}

/// Whether our own ping with this word has come in.
pub fn probe_arrived(word: &str) -> bool {
    inbox(|i| i.probes.iter().any(|w| w == word))
}

/// So many of the refused requests were our own test.
pub fn forgive(n: u64) {
    inbox(|i| {
        i.refused = i.refused.saturating_sub(n);
        i.last_refused = i.last_refused.filter(|_| i.refused > 0);
    });
}

/// For the web UI.
pub fn snapshot() -> Value {
    inbox(|i| {
        json!({
            "count": i.count,
            "last": i.last.as_ref().map(|(t, _)| t),
            "last_event": i.last.as_ref().map(|(_, e)| e),
            "refused": i.refused,
            "last_refused": i.last_refused,
        })
    })
}

/// The feature is switched off: nothing of it is left.
pub fn forget() {
    inbox(|i| *i = Inbox::default());
}

// ---- one request -------------------------------------------------------------------------

/// `X-Hub-Signature-256` for a body.
pub fn sign(secret: &str, body: &[u8]) -> String {
    let mut m = HmacSha256::new_from_slice(secret.as_bytes()).expect("any length");
    m.update(body);
    m.finalize().into_bytes().iter().fold("sha256=".into(), |s, b| format!("{s}{b:02x}"))
}

/// GitHub's `X-Hub-Signature-256` for this body: "sha256=" and the HMAC in hex. The comparison takes the
/// same time wherever the difference is.
fn signed(secret: &str, body: &[u8], header: Option<&str>) -> bool {
    let Some(hex) = header.and_then(|h| h.strip_prefix("sha256=")).filter(|h| h.len() == 64 && h.is_ascii()) else { return false };
    let given: Option<Vec<u8>> = (0..32).map(|i| u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok()).collect();
    // an empty secret would be one everybody knows
    let (Some(given), false, Ok(mut mac)) = (given, secret.is_empty(), HmacSha256::new_from_slice(secret.as_bytes())) else { return false };
    mac.update(body);
    mac.verify_slice(&given).is_ok()
}

/// How many requests are let through: a full bucket, which fills again slowly.
struct Bucket {
    left: f64,
    at: Instant,
}

impl Bucket {
    fn take(&mut self, t: Instant) -> bool {
        self.left = (self.left + t.saturating_duration_since(self.at).as_secs_f64() * RATE.1).min(RATE.0);
        self.at = t;
        let ok = self.left >= 1.0;
        if ok {
            self.left -= 1.0;
        }
        ok
    }
}

/// A stream that ends at a point in time, however slowly the other side sends.
struct Timed {
    stream: TcpStream,
    until: Instant,
}

impl Read for Timed {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(buf)
    }
}

/// The status for a request; an accepted event goes to `on_event`. The body is read only for `POST /hook`.
fn answer(r: &mut impl std::io::BufRead, secret: &str, allowed: bool, on_event: impl FnOnce(&str, &Value)) -> u16 {
    let Some(mut req) = read_head(r) else { return 400 };
    if req.method != "POST" || req.path.split('?').next() != Some(PATH) {
        return 404;
    }
    if !allowed {
        return 429;
    }
    if let Err(status) = read_body(r, &mut req, MAX_BODY) {
        return status;
    }
    if !signed(secret, &req.body, req.header("x-hub-signature-256")) {
        return 401;
    }
    let name = req.header("x-github-event").unwrap_or("");
    if !matches!(name, "workflow_job" | "ping") {
        return 202;
    }
    match serde_json::from_slice::<Value>(&req.body) {
        Ok(v) => {
            on_event(name, &v);
            202
        }
        Err(_) => 400,
    }
}

fn handle(mut stream: TcpStream, secret: &str, bucket: &Mutex<Bucket>) -> std::io::Result<()> {
    stream.set_write_timeout(Some(DEADLINE))?;
    let mut r = BufReader::new(Timed { stream: stream.try_clone()?, until: Instant::now() + DEADLINE });
    let allowed = bucket.lock().unwrap_or_else(|e| e.into_inner()).take(Instant::now());
    let status = answer(&mut r, secret, allowed, |name, v| {
        if inbox(|i| i.event(name, v)) {
            autoscale::kick_for_event();
        }
    });
    if status == 401 {
        inbox(|i| {
            i.refused += 1;
            i.last_refused = Some(now());
        });
    }
    respond(&mut stream, status, "text/plain", b"", &[])?;
    // closed with something unread, the connection breaks off, and cloudflared makes a 502 of our answer
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut rest = r.into_inner();
    rest.until = Instant::now() + Duration::from_secs(2);
    std::io::copy(&mut rest.take(MAX_BODY as u64), &mut std::io::sink()).map(|_| ())
}

// ---- the listener ------------------------------------------------------------------------

/// The open port; closed when dropped.
pub struct Listener {
    pub addr: SocketAddr,
    stop: Arc<AtomicBool>,
}

impl Listener {
    pub fn open(addr: SocketAddr, secret: String) -> Result<Listener, String> {
        let l = TcpListener::bind(addr).map_err(|e| format!("Webhook-Port {addr}: {e}"))?;
        let addr = l.local_addr().map_err(|e| e.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let (stopped, secret) = (stop.clone(), Arc::new(secret));
        std::thread::spawn(move || {
            let bucket = Arc::new(Mutex::new(Bucket { left: RATE.0, at: Instant::now() }));
            let open = Arc::new(AtomicUsize::new(0));
            for stream in l.incoming() {
                if stopped.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = stream else {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                };
                if open.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                    let _ = respond(&mut stream, 503, "text/plain", b"", &[]);
                    open.fetch_sub(1, Ordering::SeqCst);
                    continue;
                }
                let (secret, bucket, open) = (secret.clone(), bucket.clone(), open.clone());
                std::thread::spawn(move || {
                    let _ = handle(stream, &secret, &bucket);
                    open.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        Ok(Listener { addr, stop })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // wakes the thread, which waits for a connection
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::cell::RefCell;

    const SECRET: &str = "It's a Secret to Everybody";
    /// The example of GitHub's documentation.
    const SIGNATURE: &str = "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";

    #[test]
    fn only_githubs_signature_counts() {
        let body = b"Hello, World!";
        assert!(signed(SECRET, body, Some(SIGNATURE)));
        assert_eq!(sign(SECRET, body), SIGNATURE);
        assert!(signed(SECRET, body, Some(&format!("sha256={}", SIGNATURE[7..].to_uppercase()))));
        assert!(!signed(SECRET, b"Hello, World?", Some(SIGNATURE)) && !signed("other", body, Some(SIGNATURE)));
        // the first and the last digit count alike
        for i in [7, SIGNATURE.len() - 1] {
            let mut s = SIGNATURE.to_string();
            s.replace_range(i..=i, "0");
            assert!(!signed(SECRET, body, Some(&s)));
        }
        for h in [None, Some(""), Some("sha256="), Some(&SIGNATURE[7..]), Some(&SIGNATURE[..70]), Some("sha1=757107ea"), Some(&format!("sha256={}", "é".repeat(32))), Some(&format!("sha256={}", "+7".repeat(32)))] {
            assert!(!signed(SECRET, body, h), "{h:?}");
        }
        assert!(!signed("", body, Some(&sign("", body))));
    }

    /// (status, the events that got through)
    fn send(raw: &[u8]) -> (u16, Vec<String>) {
        let got = RefCell::new(Vec::new());
        let status = answer(&mut std::io::BufReader::new(raw), SECRET, true, |n, v| got.borrow_mut().push(format!("{n} {}", v["action"].as_str().unwrap_or("-"))));
        (status, got.into_inner())
    }

    fn post(path: &str, event: &str, body: &str) -> Vec<u8> {
        format!("POST {path} HTTP/1.1\r\nHost: x\r\nX-GitHub-Event: {event}\r\nX-Hub-Signature-256: {}\r\nContent-Length: {}\r\n\r\n{body}", sign(SECRET, body.as_bytes()), body.len()).into_bytes()
    }

    #[test]
    fn serves_one_path_and_two_events() {
        let body = r#"{"action":"queued"}"#;
        assert_eq!(send(&post("/hook", "workflow_job", body)), (202, vec!["workflow_job queued".into()]));
        assert_eq!(send(&post("/hook?rm=1", "ping", "{}")), (202, vec!["ping -".into()]));
        assert_eq!(send(&post("/hook", "push", body)), (202, vec![]));
        assert_eq!(send(&post("/hook", "workflow_job", "no json")), (400, vec![]));
        for path in ["/", "/hook/", "/hooks", "/HOOK", "//hook", "/hook/../api/state", "/api/state", "/api/config", "/api/refresh", "/%68ook", "http://x/hook"] {
            assert_eq!(send(&post(path, "workflow_job", body)), (404, vec![]), "{path}");
        }
        for m in ["GET", "HEAD", "PUT", "OPTIONS", "post"] {
            let r = String::from_utf8(post("/hook", "workflow_job", body)).unwrap().replacen("POST", m, 1);
            assert_eq!(send(r.as_bytes()).0, 404, "{m}");
        }
        let unsigned = String::from_utf8(post("/hook", "workflow_job", body)).unwrap().replace("X-Hub-Signature-256", "X-Hub-Signature");
        assert_eq!(send(unsigned.as_bytes()), (401, vec![]));
        let changed = String::from_utf8(post("/hook", "workflow_job", body)).unwrap().replace("queued", "Queued");
        assert_eq!(send(changed.as_bytes()), (401, vec![]));
        assert_eq!(send(b"").0, 400);
    }

    #[test]
    fn the_body_has_a_limit() {
        let body = format!("{{\"action\":\"queued\",\"x\":\"{}\"}}", "a".repeat(MAX_BODY));
        // refused by its length, not read
        assert_eq!(send(&post("/hook", "workflow_job", &body)[..300]).0, 413);
        let fits = &format!("{{\"action\":\"queued\",\"x\":\"{}\"}}", "a".repeat(MAX_BODY - 100));
        assert_eq!(send(&post("/hook", "workflow_job", fits)).0, 202);
        // shorter than said
        let cut = post("/hook", "workflow_job", r#"{"action":"queued"}"#);
        assert_eq!(send(&cut[..cut.len() - 1]).0, 400);
        for len in ["-1", "x", "99999999999999999999999"] {
            assert_eq!(send(format!("POST /hook HTTP/1.1\r\nContent-Length: {len}\r\n\r\n").as_bytes()).0, 400, "{len}");
        }

        // in chunks, as a proxy may send it
        let body = r#"{"action":"completed"}"#;
        let chunked = |parts: &[&str], end: &str| {
            let head = format!("POST /hook HTTP/1.1\r\nX-GitHub-Event: workflow_job\r\nX-Hub-Signature-256: {}\r\nTransfer-Encoding: chunked\r\n\r\n", sign(SECRET, body.as_bytes()));
            head + &parts.iter().map(|p| format!("{:x}\r\n{p}\r\n", p.len())).collect::<String>() + end
        };
        assert_eq!(send(chunked(&[&body[..5], &body[5..]], "0\r\n\r\n").as_bytes()), (202, vec!["workflow_job completed".into()]));
        assert_eq!(send(chunked(&[body], "").as_bytes()).0, 400);
        assert_eq!(send(chunked(&[], "ffffffffffffffff\r\n").as_bytes()).0, 413);
        assert_eq!(send(chunked(&[], "110000\r\n").as_bytes()).0, 413);
    }

    #[test]
    fn too_many_requests_are_refused() {
        let t = Instant::now();
        let mut b = Bucket { left: RATE.0, at: t };
        assert_eq!((0..1000).filter(|_| b.take(t)).count(), RATE.0 as usize);
        assert_eq!((0..1000).filter(|_| b.take(t + Duration::from_secs(2))).count(), 2 * RATE.1 as usize);
        let raw = post("/hook", "ping", "{}");
        assert_eq!(answer(&mut std::io::BufReader::new(&raw[..]), SECRET, false, |_, _| panic!()), 429);
        // somebody who looks around does not learn that
        assert_eq!(answer(&mut std::io::BufReader::new(&b"GET / HTTP/1.1\r\n\r\n"[..]), SECRET, false, |_, _| panic!()), 404);
    }

    #[test]
    fn a_job_waits_from_its_event_until_somebody_takes_it() {
        let ev = |action: &str, id: u64| json!({ "action": action, "workflow_job": { "id": id, "labels": ["self-hosted"] }, "repository": { "full_name": "o/a" } });
        let mut i = Inbox::default();
        let ids = |i: &Inbox| i.jobs.iter().map(|j| j.id).collect::<Vec<_>>();
        assert!(i.event("workflow_job", &ev("queued", 1)) && i.event("workflow_job", &ev("queued", 2)));
        assert!(!i.event("workflow_job", &ev("queued", 2)), "sent again");
        assert_eq!(ids(&i), [1, 2]);
        assert!(!i.event("workflow_job", &ev("in_progress", 1)) && i.event("workflow_job", &ev("completed", 2)));
        // the order of events is not certain
        assert!(i.event("workflow_job", &ev("completed", 3)) && !i.event("workflow_job", &ev("queued", 3)));
        assert!(ids(&i).is_empty());
        assert!(!i.event("workflow_job", &ev("waiting", 4)) && !i.event("workflow_job", &json!({ "action": "queued" })) && !i.event("ping", &json!({})));
        assert_eq!((i.count, i.last.as_ref().unwrap().1.as_str()), (10, "ping"));
        for n in 0..2 * MAX_JOBS as u64 {
            i.event("workflow_job", &ev("queued", 100 + n));
        }
        assert_eq!(i.jobs.len(), MAX_JOBS);
    }

    #[test]
    fn a_lost_event_does_not_keep_a_job() {
        let past = Instant::now().checked_sub(RECHECK).unwrap();
        let add = |id: u64| {
            let job = json!({ "html_url": format!("u{id}") });
            inbox(|i| i.jobs.push(Job { id, repo: "o/a".into(), job, since: Instant::now(), checked: past }));
        };
        (1..=3).for_each(add);
        inbox(|i| i.jobs[2].checked = Instant::now());
        let asked = RefCell::new(Vec::new());
        let status = |s: &'static str| {
            let asked = &asked;
            move |_: &str, id: u64| {
                asked.borrow_mut().push(id);
                Some(s.to_string())
            }
        };
        let urls = |v: Vec<(String, Value)>| v.iter().map(|(_, j)| j["html_url"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        // 1 is in GitHub's list, 3 is new: only 2 is asked about
        assert_eq!(urls(jobs(&HashSet::from(["u1".into()]), status("in_progress"))), ["u1", "u3"]);
        assert_eq!(asked.take(), [2]);
        assert_eq!(jobs(&HashSet::new(), status("x")).len(), 2);
        assert!(asked.take().is_empty());
        // no answer: it stays; and never more than a few questions
        inbox(|i| i.jobs[0].checked = past);
        assert_eq!(jobs(&HashSet::new(), |_, _| None).len(), 2);
        (10..30).for_each(add);
        assert_eq!((jobs(&HashSet::new(), status("queued")).len(), asked.take().len()), (22, RECHECKS));
        forget();
        assert!(jobs(&HashSet::new(), status("queued")).is_empty());
    }

    #[test]
    fn the_listener_closes_its_port() {
        let l = Listener::open("127.0.0.1:0".parse().unwrap(), SECRET.into()).unwrap();
        let addr = l.addr;
        let ask = |raw: &[u8]| {
            let mut s = TcpStream::connect(addr).unwrap();
            s.write_all(raw).unwrap();
            let mut t = String::new();
            s.read_to_string(&mut t).unwrap();
            t.split(' ').nth(1).unwrap().to_string()
        };
        assert_eq!((ask(b"GET / HTTP/1.1\r\n\r\n"), ask(&post("/hook", "push", "{}"))), ("404".into(), "202".into()));
        drop(l);
        let t = Instant::now();
        while TcpListener::bind(addr).is_err() {
            assert!(t.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
