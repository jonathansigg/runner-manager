//! Server mode: sign in to GitHub without a token, through gh's device flow (`gh auth login --web`).
//!
//! gh prints a one-time code and an address, then waits until the code is confirmed in any browser.
//! One gh at a time; it keeps its login itself, in GH_CONFIG_DIR.

use crate::gh;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long gh may take to show the code.
const CODE_TIMEOUT: Duration = Duration::from_secs(20);

struct Login {
    /// "none" | "waiting" | "ok" | "failed"
    state: &'static str,
    code: String,
    url: String,
    error: String,
    /// gh's last output line, the error when it fails.
    last: String,
    child: Option<Child>,
    /// Counts the attempts: threads of an older one change nothing.
    attempt: u64,
}

static LOGIN: Mutex<Login> = Mutex::new(Login {
    state: "none",
    code: String::new(),
    url: String::new(),
    error: String::new(),
    last: String::new(),
    child: None,
    attempt: 0,
});

fn login() -> MutexGuard<'static, Login> {
    LOGIN.lock().unwrap_or_else(|e| e.into_inner())
}

impl Login {
    /// Ends the attempt: kills gh if it still runs, forgets the code.
    fn end(&mut self, state: &'static str, error: String) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        self.state = state;
        self.error = error;
        self.code.clear();
        self.url.clear();
        self.last.clear();
    }

    fn read_line(&mut self, line: &str) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        if let (true, Some(c)) = (self.code.is_empty(), find_code(line)) {
            self.code = c;
        }
        if let (true, Some(u)) = (self.url.is_empty(), find_url(line)) {
            self.url = u;
        }
        self.last = mask(line);
    }
}

/// The one-time code: a word like `AB12-CD34`.
fn find_code(line: &str) -> Option<String> {
    let part = |s: &str| s.len() == 4 && s.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
    line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .find(|w| w.split_once('-').is_some_and(|(a, b)| part(a) && part(b)))
        .map(String::from)
}

/// The first https address of a line.
fn find_url(line: &str) -> Option<String> {
    let rest = &line[line.find("https://")?..];
    let end = rest.find(|c: char| c.is_whitespace() || c.is_control() || "\"'<>".contains(c)).unwrap_or(rest.len());
    Some(rest[..end].trim_end_matches(['.', ',', ')']).to_string())
}

/// gh prints no token; if one ever shows up, it stays out of the UI.
fn mask(line: &str) -> String {
    let secret = |w: &str| ["gho_", "ghp_", "ghu_", "ghs_", "ghr_", "github_pat_"].iter().any(|p| w.contains(p));
    line.split_whitespace().map(|w| if secret(w) { "***" } else { w }).collect::<Vec<_>>().join(" ")
}

pub fn state() -> Value {
    let l = login();
    json!({ "state": l.state, "code": l.code, "url": l.url, "error": l.error })
}

pub fn cancel() {
    login().end("none", String::new());
}

/// Starts gh's device flow, or joins the running one: (code, url). `on_ok` runs once it is confirmed.
pub fn start(on_ok: fn()) -> Result<(String, String), String> {
    let mut c = gh::hosts_command();
    c.args(["auth", "login", "--hostname", "github.com", "--git-protocol", "https", "--web", "--insecure-storage"]);
    c.args(["--scopes", "repo,read:org,admin:org,admin:org_hook"]);
    start_command(c, on_ok, CODE_TIMEOUT)
}

fn start_command(mut cmd: Command, on_ok: fn(), timeout: Duration) -> Result<(String, String), String> {
    let attempt = {
        let mut l = login();
        if l.state != "waiting" {
            cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(_) => {
                    let e = crate::i18n::tr("gh.missing");
                    l.end("failed", e.clone());
                    return Err(e);
                }
            };
            l.end("waiting", String::new());
            l.attempt += 1;
            let n = l.attempt;
            let mut readers = Vec::new();
            if let Some(o) = child.stdout.take() {
                readers.push(read_lines(o, n));
            }
            if let Some(e) = child.stderr.take() {
                readers.push(read_lines(e, n));
            }
            l.child = Some(child);
            std::thread::spawn(move || watch(n, readers, on_ok));
        }
        l.attempt
    };
    let t = Instant::now();
    loop {
        {
            let mut l = login();
            if l.attempt != attempt || l.state == "none" {
                return Err("Abgebrochen / cancelled".into());
            }
            if l.state == "failed" {
                return Err(l.error.clone());
            }
            if l.state == "ok" || !(l.code.is_empty() || l.url.is_empty()) {
                return Ok((l.code.clone(), l.url.clone()));
            }
            if t.elapsed() > timeout {
                let e = "gh zeigt keinen Code / gh shows no code".to_string();
                l.end("failed", e.clone());
                return Err(e);
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn read_lines(from: impl Read + Send + 'static, attempt: u64) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut r = BufReader::new(from);
        let mut buf = Vec::new();
        while r.read_until(b'\n', &mut buf).is_ok_and(|n| n > 0) {
            let line = crate::sys::decode(&buf);
            buf.clear();
            let mut l = login();
            if l.attempt == attempt && l.state == "waiting" {
                l.read_line(&line);
            }
        }
    })
}

/// Waits for gh to exit and sets the result.
fn watch(attempt: u64, readers: Vec<std::thread::JoinHandle<()>>, on_ok: fn()) {
    let ok = loop {
        {
            let mut l = login();
            if l.attempt != attempt || l.state != "waiting" {
                return;
            }
            match l.child.as_mut().map(|c| c.try_wait()) {
                Some(Ok(Some(s))) => break s.success(),
                Some(Ok(None)) => {}
                _ => break false,
            }
        }
        std::thread::sleep(Duration::from_millis(300));
    };
    // last lines may still be in the pipe; a leftover grandchild must not block us
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(1) && !readers.iter().all(|r| r.is_finished()) {
        std::thread::sleep(Duration::from_millis(20));
    }
    {
        let mut l = login();
        if l.attempt != attempt || l.state != "waiting" {
            return;
        }
        if ok {
            l.end("ok", String::new());
        } else {
            let e = if l.last.is_empty() { "gh auth login: Fehler / failed".to_string() } else { l.last.clone() };
            l.end("failed", e);
        }
    }
    if ok {
        on_ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_gh_output() {
        assert_eq!(find_code("! First copy your one-time code: AB12-CD34").as_deref(), Some("AB12-CD34"));
        assert_eq!(find_code("\u{1b}[1mAB12-CD34\u{1b}[0m"), None); // NO_COLOR is set, so gh sends none
        assert_eq!(find_code("one-time code: abcd-1234, ABCDE-1234"), None);
        assert_eq!(find_url("Open this URL to continue in your web browser: https://github.com/login/device").as_deref(), Some("https://github.com/login/device"));
        assert_eq!(find_url("no address"), None);
        assert_eq!(mask("token gho_abc123 bad"), "token *** bad");
    }

    /// One test for the whole flow: the state is global.
    #[cfg(unix)]
    #[test]
    fn device_flow_with_a_fake_gh() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static OKS: AtomicU32 = AtomicU32::new(0);
        let sh = |script: &str| {
            let mut c = Command::new("sh");
            c.args(["-c", script]);
            c
        };
        let run = |script: &str| start_command(sh(script), || drop(OKS.fetch_add(1, Ordering::SeqCst)), Duration::from_secs(2));
        let until = |want: &str| {
            for _ in 0..100 {
                if state()["state"] == want {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            panic!("not {want}: {}", state());
        };
        const HEAD: &str = "echo '! First copy your one-time code: AB12-CD34' >&2; echo 'Open this URL: https://github.com/login/device' >&2;";
        let answer = Ok(("AB12-CD34".to_string(), "https://github.com/login/device".to_string()));

        // waiting; the second start joins and does not run its command
        assert_eq!(run(&format!("{HEAD} exec sleep 30")), answer);
        assert_eq!(run("exit 1"), answer);
        assert_eq!(state()["state"], "waiting");
        cancel();
        assert_eq!(state(), json!({ "state": "none", "code": "", "url": "", "error": "" }));

        // confirmed
        assert_eq!(run(&format!("{HEAD} sleep 0.5")), answer);
        until("ok");
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(OKS.load(Ordering::SeqCst), 1);

        // refused after the code, before the code, and no code at all
        assert_eq!(run(&format!("{HEAD} sleep 0.5; echo 'error: expired gho_x' >&2; exit 1")), answer);
        until("failed");
        assert_eq!(state(), json!({ "state": "failed", "code": "", "url": "", "error": "error: expired ***" }));
        assert_eq!(run("echo boom >&2; exit 1"), Err("boom".to_string()));
        assert!(run("exec sleep 30").is_err());
        assert_eq!(state()["state"], "failed");
        assert_eq!(OKS.load(Ordering::SeqCst), 1);
        cancel();
    }
}
