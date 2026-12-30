//! Server mode: says what would otherwise only look like "nothing happens": the manager's own loop hangs, a
//! runner cannot reach the internet, or a job has been silent for long.

use crate::autoscale::{docker, event, last_lines, now};
use crate::{redact, sys};
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

// ---- the manager's own loop --------------------------------------------------------------

/// A step of the loop is told about after this time.
const SLOW: Duration = Duration::from_secs(60);

struct Step {
    what: String,
    since: Instant,
    said: bool,
}

static STEP: Mutex<Option<Step>> = Mutex::new(None);

fn step<T>(f: impl FnOnce(&mut Option<Step>) -> T) -> T {
    f(&mut STEP.lock().unwrap_or_else(|e| e.into_inner()))
}

/// What the loop does from now on; "" = it waits for its next look.
pub fn doing(what: impl Into<String>) {
    let what = what.into();
    step(|s| *s = (!what.is_empty()).then(|| Step { what, since: Instant::now(), said: false }));
}

/// What the loop hangs at, if it does: no target gets a runner in that time.
pub fn stuck() -> Option<String> {
    step(|s| s.as_ref().filter(|s| s.since.elapsed() >= SLOW).map(text))
}

fn text(s: &Step) -> String {
    let secs = s.since.elapsed().as_secs();
    format!("wartet seit {secs} s auf: {0}. So lange startet kein Runner / has been waiting for {secs} s: {0}. No runner starts meanwhile", s.what)
}

/// Tells it once per step as an event.
pub fn start() {
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_secs(5));
        let late = step(|s| {
            s.as_mut().filter(|s| !s.said && s.since.elapsed() >= SLOW).map(|s| {
                s.said = true;
                text(s)
            })
        });
        if let Some(t) = late {
            event("warn", format!("Manager: {t}"));
        }
    });
}

// ---- the network of a runner -------------------------------------------------------------

/// What nearly every job needs.
const HOSTS: [&str; 3] = ["github.com", "api.github.com", "registry.npmjs.org"];
/// Asks them all at once with IPv4 and IPv6, at most 10 s: "<4|6> <host> <curl's exit code> <seconds>".
const ASK: &str = r#"command -v curl >/dev/null || exit 0
for h in "$@"; do for v in 4 6; do
{ t=$(curl -$v -s -o /dev/null --connect-timeout 5 -m 10 -w '%{time_total}' "https://$h/"); echo "$v $h $? $t"; } &
done; done; wait"#;
/// An answer that takes longer is worth a word.
const SLOW_ANSWER: f64 = 5.0;
/// Seconds a problem is shown at the target after it was seen last.
const SHOWN: u64 = 1800;

/// Per target: when, and what.
static TROUBLE: Mutex<BTreeMap<String, (u64, String)>> = Mutex::new(BTreeMap::new());

#[derive(Debug, Default, PartialEq)]
struct Network {
    /// Not reachable at all, or very slow.
    bad: Vec<String>,
    /// IPv6 is there but leads nowhere, while IPv4 works.
    broken_v6: Vec<String>,
}

fn read_network(out: &str) -> Network {
    let mut by: BTreeMap<&str, [Option<(i32, f64)>; 2]> = BTreeMap::new();
    for l in out.lines() {
        let w: Vec<&str> = l.split(' ').collect();
        let [v @ ("4" | "6"), host, code, time] = w[..] else { continue };
        if let Ok(code) = code.parse() {
            by.entry(host).or_default()[usize::from(v == "6")] = Some((code, time.replace(',', ".").parse().unwrap_or(0.0)));
        }
    }
    let mut n = Network::default();
    for (host, [v4, v6]) in by {
        let ok = [v4, v6].into_iter().flatten().filter(|r| r.0 == 0).map(|r| r.1).reduce(f64::min);
        match (ok, v4.or(v6)) {
            (None, Some((code, _))) => n.bad.push(format!("{host}: {}", why(code))),
            (Some(t), _) if t > SLOW_ANSWER => n.bad.push(format!("{host}: antwortet erst nach / answers only after {t:.0} s")),
            _ => {}
        }
        // no address (6) or no way there (7) is just "no IPv6"
        if matches!((v4, v6), (Some((0, _)), Some((28 | 35 | 56, _)))) {
            n.broken_v6.push(host.into());
        }
    }
    n
}

/// curl's exit codes.
fn why(code: i32) -> String {
    match code {
        6 => "Name nicht auflösbar (DNS) / cannot resolve the name (DNS)".into(),
        7 => "keine Verbindung / cannot connect".into(),
        28 => "keine Antwort / no answer (timeout)".into(),
        35 | 60 => format!("TLS-Fehler / TLS error ({code})"),
        c => format!("curl {c}"),
    }
}

fn ask_network(name: &str) -> Option<Network> {
    let mut c = docker();
    c.args(["exec", name, "sh", "-c", ASK, "sh"]).args(HOSTS);
    let o = sys::run_within(c, None, Duration::from_secs(20)).ok().filter(|o| o.ok)?;
    Some(read_network(&o.stdout))
}

/// Looks once, in the background, whether a runner that was just started reaches what jobs need. A second look
/// decides, so that one lost packet is no alarm.
pub fn check_network(name: &str, scope: &str) {
    let (name, scope) = (name.to_string(), scope.to_string());
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        // ended already, or no curl in it: nothing is known
        let Some(mut n) = ask_network(&name) else { return };
        if n != Network::default() {
            std::thread::sleep(Duration::from_secs(5));
            let Some(again) = ask_network(&name) else { return };
            n = again;
        }
        let mut all = TROUBLE.lock().unwrap_or_else(|e| e.into_inner());
        if n.bad.is_empty() {
            all.remove(&scope);
        } else {
            let t = format!("Netzwerk im Runner / network of the runner: {}", n.bad.join("; "));
            all.insert(scope, (now(), t.clone()));
            drop(all);
            event("warn", format!("{name}: {t}"));
        }
        static SAID_V6: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !n.broken_v6.is_empty() && !SAID_V6.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let hosts = n.broken_v6.join(", ");
            event("warn", format!("{name}: IPv6 des Hosts führt ins Leere ({hosts}), IPv4 geht. Programme, die IPv6 zuerst nehmen, hängen: IPv6 am NAS oder im Router reparieren oder abschalten / the host's IPv6 leads nowhere ({hosts}), IPv4 works. Programs that try IPv6 first hang: repair it or switch it off on the NAS or in the router"));
        }
    });
}

/// The trouble with the network of a target's runners, while it is news.
pub fn network_trouble() -> Vec<(String, String)> {
    let mut all = TROUBLE.lock().unwrap_or_else(|e| e.into_inner());
    all.retain(|_, (at, _)| now().saturating_sub(*at) < SHOWN);
    all.iter().map(|(s, (_, t))| (s.clone(), t.clone())).collect()
}

// ---- a silent job ------------------------------------------------------------------------

/// Told as an event after this time without a new line.
const SILENT: u64 = 600;
/// Between two questions to one container.
const AGAIN: Duration = Duration::from_secs(60);
/// Seconds since the runner last wrote something of the job into its files, then the end of the newest one.
const LAST_OUTPUT: &str = r#"cd /actions-runner/_diag 2>/dev/null || exit 0
m=0; l=; n=0
for f in pages blocks pages/* blocks/*; do t=$(stat -c %Y "$f" 2>/dev/null) || continue
[ "$t" -gt "$m" ] && m=$t
[ -f "$f" ] && [ "$t" -ge "$n" ] && { n=$t; l=$f; }
done
[ "$m" -gt 0 ] || exit 0
echo $(($(date +%s)-m)); [ -n "$l" ] && tail -c 2000 "$l" | tail -n 3; true"#;

/// How long the job of one runner has been silent.
#[derive(Default)]
pub struct Quiet {
    /// Seconds without a new line, as of the last question.
    pub secs: Option<u64>,
    asked: Option<Instant>,
    said: bool,
}

impl Quiet {
    /// For a runner with a job; asks its container now and then.
    pub fn look(&mut self, name: &str, job: Option<&str>, secrets: impl FnOnce() -> Vec<String>) {
        if self.asked.is_some_and(|t| t.elapsed() < AGAIN) {
            return;
        }
        self.asked = Some(Instant::now());
        let mut c = docker();
        c.args(["exec", name, "sh", "-c", LAST_OUTPUT]);
        let Some(o) = sys::run_within(c, None, Duration::from_secs(10)).ok().filter(|o| o.ok) else { return };
        if let Some((min, rest)) = self.note(&o.stdout) {
            let lines = last_lines(&redact::clean(rest, &secrets()));
            let job = job.map(|j| format!(" „{j}“")).unwrap_or_default();
            let end = if lines.is_empty() { String::new() } else { format!(". Zuletzt / last:\n{}", lines.join("\n")) };
            event("warn", format!("{name}: Job{job} seit {min} min ohne neue Ausgabe, er läuft weiter / no new output for {min} min, it goes on{end}"));
        }
    }

    /// Takes the answer; Some((minutes, last lines)) = it is time to tell it, once per silence.
    fn note<'a>(&mut self, out: &'a str) -> Option<(u64, &'a str)> {
        let (first, rest) = out.split_once('\n').unwrap_or((out, ""));
        self.secs = first.trim().parse().ok();
        let silent = self.secs.filter(|s| *s >= SILENT);
        let new = silent.is_some() && !self.said;
        self.said = silent.is_some();
        silent.filter(|_| new).map(|s| (s / 60, rest))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_network_of_a_runner_is_judged() {
        let ok = "4 github.com 0 0.1\n6 github.com 6 0.0\n4 registry.npmjs.org 0 0.2\n6 registry.npmjs.org 7 0.0\n";
        assert_eq!(read_network(ok), Network::default());
        assert_eq!(read_network(""), Network::default());
        // IPv6 only
        assert_eq!(read_network("4 a.b 7 0\n6 a.b 0 0.3\n"), Network::default());
        let n = read_network("4 github.com 6 0.0\n6 github.com 6 0.0\n4 slow.net 0 7.4\n6 slow.net 7 0\n4 npm.org 0 0.1\n6 npm.org 28 5.0\nnonsense\n");
        assert_eq!(n.broken_v6, ["npm.org"]);
        assert!(n.bad.len() == 2 && n.bad[0].contains("github.com") && n.bad[0].contains("DNS") && n.bad[1].contains("7 s"), "{n:?}");
        assert!(read_network("4 x 28 5\n6 x 28 5\n").bad[0].contains("timeout"));
    }

    #[test]
    fn a_step_that_takes_long_is_named() {
        doing("docker ps");
        assert_eq!(stuck(), None);
        step(|s| s.as_mut().unwrap().since = Instant::now().checked_sub(SLOW * 2).unwrap());
        assert!(stuck().unwrap().contains("docker ps"));
        doing("");
        assert_eq!(stuck(), None);
    }

    #[test]
    fn a_silence_is_told_once() {
        let mut q = Quiet::default();
        assert_eq!((q.note("30\nx\n"), q.secs), (None, Some(30)));
        assert_eq!(q.note("660\nProgress: resolved 3\n"), Some((11, "Progress: resolved 3\n")));
        assert_eq!((q.note("720\nx\n"), q.secs), (None, Some(720)));
        // it went on, and is silent again
        assert_eq!((q.note("5\n"), q.note("600\n")), (None, Some((10, ""))));
        // the runner has no such files
        assert_eq!((q.note(""), q.secs), (None, None));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn finds_the_last_output_of_a_job() {
        let d = std::env::temp_dir().join(format!("rm-quiet-{}", std::process::id()));
        let pages = d.join("pages");
        std::fs::create_dir_all(&pages).unwrap();
        for (f, text, age) in [("a_1.log", "old\n", 5000), ("b_1.log", "one\ntwo\nthree\nfour\n", 900)] {
            std::fs::write(pages.join(f), text).unwrap();
            std::fs::File::open(pages.join(f)).unwrap().set_modified(std::time::SystemTime::now() - Duration::from_secs(age)).unwrap();
        }
        std::fs::File::open(&pages).unwrap().set_modified(std::time::SystemTime::now() - Duration::from_secs(1000)).unwrap();
        let ask = |dir: &std::path::Path| {
            let mut c = std::process::Command::new("sh");
            c.args(["-c", &LAST_OUTPUT.replace("/actions-runner/_diag", dir.to_str().unwrap())]);
            sys::run(c, None).unwrap().stdout
        };
        let out = ask(&d);
        let mut l = out.lines();
        assert!((900..910).contains(&l.next().unwrap().parse::<u64>().unwrap()), "{out}");
        assert_eq!(l.collect::<Vec<_>>(), ["two", "three", "four"]);
        assert_eq!(ask(&d.join("none")), "");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
