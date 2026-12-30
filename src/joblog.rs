//! Server mode: the log of a job as GitHub's Actions page shows it: steps with their state and time, and
//! their lines with colours and groups.
//!
//! GitHub's API tells the steps. The lines come from two places. While the job runs: from the runner itself,
//! which writes everything the job says into a file in its container before it goes to GitHub (`_diag/pages`; its
//! console only says which job runs). It writes in blocks, so the last lines may come a moment late. When the
//! job is over: GitHub's own log, which is then kept with the history. Neither marks where a step begins; that
//! follows from the times and from the line every step starts with (`split`).
//!
//! Everything is made ready here, the page only draws it: no secrets, no control codes, colours as names.

use crate::autoscale::{self, docker, event, unix_time};
use crate::history::{self, store, Job};
use crate::{gh, hook, redact};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// More lines are cut at the beginning.
const MAX_LINES: usize = 50_000;
const MAX_LINE: usize = 10_000;
/// The size of a kept log; at most history::MAX_LOGS of them.
const MAX_KEPT: usize = 4_000_000;
/// The most that is read from a container at once.
const CHUNK: usize = 4_000_000;
/// Between two questions, however many pages are open: to the container, and to GitHub.
const READ_AGAIN: Duration = Duration::from_millis(1500);
const ASK_AGAIN: Duration = Duration::from_secs(5);
/// Nobody looks any more.
const FORGET: Duration = Duration::from_secs(600);
/// When GitHub is asked for the log of an ended job: it takes a moment until it is there.
const TRIES: [u64; 5] = [3, 10, 30, 60, 180];

// ---- lines -------------------------------------------------------------------------------

/// A piece of a line and its look: "b" bold, "d" dim, "i" italic, "u" underlined, "f0".."f15" and "g0".."g15" text
/// and background colour, "f#rrggbb" and "g#rrggbb" any other.
type Span = (String, String);

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Line {
    /// Unix milliseconds.
    t: u64,
    /// "" | "group" | "endgroup" | "error" | "warning" | "notice" | "debug" | "command"
    #[serde(default, skip_serializing_if = "String::is_empty")]
    k: String,
    s: Vec<Span>,
}

impl Line {
    fn text(&self) -> String {
        self.s.iter().map(|(_, t)| t.as_str()).collect()
    }
}

/// The look that `ESC [ ... m` sets.
#[derive(Default, Clone)]
struct Look {
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    inverse: bool,
    fg: Option<String>,
    bg: Option<String>,
}

impl Look {
    fn name(&self) -> String {
        let (fg, bg) = if self.inverse { (self.bg.clone().or(Some("0".into())), self.fg.clone().or(Some("7".into()))) } else { (self.fg.clone(), self.bg.clone()) };
        let mut v: Vec<String> = [(self.bold, "b"), (self.dim, "d"), (self.italic, "i"), (self.underline, "u")].iter().filter(|(on, _)| *on).map(|(_, n)| n.to_string()).collect();
        v.extend(fg.map(|c| format!("f{c}")));
        v.extend(bg.map(|c| format!("g{c}")));
        v.join(" ")
    }

    fn set(&mut self, codes: &str) {
        let n: Vec<u32> = codes.split([';', ':']).map(|c| c.parse().unwrap_or(0)).collect();
        let mut i = 0;
        while i < n.len() {
            match n[i] {
                0 => *self = Look::default(),
                1 => self.bold = true,
                2 => self.dim = true,
                3 => self.italic = true,
                4 => self.underline = true,
                7 => self.inverse = true,
                22 => (self.bold, self.dim) = (false, false),
                23 => self.italic = false,
                24 => self.underline = false,
                27 => self.inverse = false,
                c @ 30..=37 => self.fg = Some((c - 30).to_string()),
                c @ 90..=97 => self.fg = Some((c - 82).to_string()),
                39 => self.fg = None,
                c @ 40..=47 => self.bg = Some((c - 40).to_string()),
                c @ 100..=107 => self.bg = Some((c - 92).to_string()),
                49 => self.bg = None,
                c @ (38 | 48) => {
                    let color = match n.get(i + 1) {
                        Some(5) => {
                            i += 2;
                            n.get(i).and_then(|c| indexed(*c))
                        }
                        Some(2) => {
                            i += 4;
                            n.get(i - 2..=i).filter(|v| v.iter().all(|x| *x < 256)).map(|v| format!("#{:02x}{:02x}{:02x}", v[0], v[1], v[2]))
                        }
                        _ => None,
                    };
                    if color.is_some() {
                        *(if c == 38 { &mut self.fg } else { &mut self.bg }) = color;
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }
}

/// A colour of the table of 256: the first 16 are the named ones.
fn indexed(c: u32) -> Option<String> {
    let step = |v: u32| if v == 0 { 0 } else { 55 + 40 * v };
    match c {
        0..=15 => Some(c.to_string()),
        16..=231 => {
            let c = c - 16;
            Some(format!("#{:02x}{:02x}{:02x}", step(c / 36), step(c / 6 % 6), step(c % 6)))
        }
        232..=255 => Some(format!("#{0:02x}{0:02x}{0:02x}", 8 + 10 * (c - 232))),
        _ => None,
    }
}

/// A line in pieces of one look each. All other control codes are left out.
fn spans(s: &str) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    let mut look = Look::default();
    let mut name = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\u{1b}' => match it.next() {
                Some('[') => {
                    let mut codes = String::new();
                    let mut end = ' ';
                    for c in it.by_ref() {
                        if ('@'..='~').contains(&c) {
                            end = c;
                            break;
                        }
                        codes.push(c);
                    }
                    if end == 'm' && codes.chars().all(|c| c.is_ascii_digit() || c == ';' || c == ':') {
                        look.set(&codes);
                        name = look.name();
                    }
                }
                Some(']') => {
                    // a title or link: ends with BEL or ESC \
                    while let Some(c) = it.next() {
                        if c == '\u{7}' || (c == '\u{1b}' && it.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            c if c.is_control() && c != '\t' => {}
            c => match out.last_mut() {
                Some((n, t)) if *n == name => t.push(c),
                _ => out.push((name.clone(), c.to_string())),
            },
        }
    }
    out
}

/// The time at the beginning of a line, in milliseconds, and the rest.
fn stamp(raw: &str) -> Option<(u64, &str)> {
    let (t, rest) = raw.split_once(' ').unwrap_or((raw, ""));
    if !(20..=35).contains(&t.len()) || !t.as_bytes()[0].is_ascii_digit() {
        return None;
    }
    Some((chrono::DateTime::parse_from_rfc3339(t).ok()?.timestamp_millis().try_into().ok()?, rest))
}

fn parse_line(raw: &str, before: u64, secrets: &[String]) -> Line {
    let raw = raw.trim_start_matches('\u{feff}').trim_end_matches('\r');
    // a text of several lines has only one time
    let (t, rest) = stamp(raw).unwrap_or((before, raw));
    // drawn again and again on the same line: the last one counts
    let rest = rest.rsplit('\r').next().unwrap_or("");
    let mut cut = rest.len().min(MAX_LINE);
    while !rest.is_char_boundary(cut) {
        cut -= 1;
    }
    let (kind, rest) = ["group", "endgroup", "error", "warning", "notice", "debug", "command"]
        .iter()
        .find_map(|k| Some((*k, rest[..cut].strip_prefix("##[")?.strip_prefix(k)?.strip_prefix(']')?)))
        .or_else(|| rest[..cut].strip_prefix("[command]").map(|r| ("command", r)))
        .unwrap_or(("", &rest[..cut]));
    let mut s = spans(rest);
    let plain: String = s.iter().map(|(_, t)| t.as_str()).collect();
    let clean = redact::clean(&plain, secrets);
    if clean != plain {
        s = vec![(String::new(), clean)];
    }
    Line { t, k: kind.into(), s }
}

/// Adds the lines of `text` to `lines`.
fn parse(text: &str, lines: &mut Vec<Line>, secrets: &[String]) {
    for raw in text.lines() {
        let before = lines.last().map_or(0, |l| l.t);
        lines.push(parse_line(raw, before, secrets));
    }
}

// ---- steps -------------------------------------------------------------------------------

/// A step as GitHub's API tells it. Times in unix seconds.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Step {
    name: String,
    /// "queued" | "pending" | "in_progress" | "completed"
    status: String,
    /// "success" | "failure" | "skipped" | "cancelled" | "" while it is not over.
    conclusion: String,
    started: Option<u64>,
    completed: Option<u64>,
    /// Its lines: from here up to the next one's.
    from: usize,
    to: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Info {
    name: String,
    repo: String,
    url: String,
    workflow: String,
    status: String,
    conclusion: String,
    started: Option<u64>,
    completed: Option<u64>,
}

fn read_job(repo: &str, v: &Value) -> (Info, Vec<Step>) {
    let text = |v: &Value, k: &str| v[k].as_str().unwrap_or("").to_string();
    let info = Info {
        name: text(v, "name"),
        repo: repo.into(),
        url: text(v, "html_url"),
        workflow: text(v, "workflow_name"),
        status: text(v, "status"),
        conclusion: text(v, "conclusion"),
        started: unix_time(&v["started_at"]),
        completed: unix_time(&v["completed_at"]),
    };
    let step = |s: &Value| Step {
        name: text(s, "name"),
        status: text(s, "status"),
        conclusion: text(s, "conclusion"),
        started: unix_time(&s["started_at"]),
        completed: unix_time(&s["completed_at"]),
        ..Default::default()
    };
    (info, v["steps"].as_array().into_iter().flatten().map(step).collect())
}

/// Whether a step may begin with this line.
fn begins(l: &Line) -> bool {
    let first = l.s.first().map_or("", |(_, t)| t.as_str());
    match l.k.as_str() {
        "group" => first.starts_with("Run "),
        "" => first == "Post job cleanup." || first.starts_with("Cleaning up orphan processes"),
        _ => false,
    }
}

/// Gives every step its lines. GitHub's times are whole seconds, and short steps share one: there the line
/// steps begin with decides, best the one with the step's own name.
fn split(steps: &mut [Step], lines: &[Line]) {
    let ran: Vec<usize> = (0..steps.len()).filter(|i| steps[*i].started.is_some() && steps[*i].conclusion != "skipped").collect();
    steps.iter_mut().for_each(|s| (s.from, s.to) = (0, 0));
    let mut at = 0;
    for (n, &i) in ran.iter().enumerate() {
        let mut from = at;
        if n > 0 {
            let start = steps[i].started.unwrap_or(0) * 1000;
            let first = lines[at..].iter().position(|l| l.t >= start).map_or(lines.len(), |p| at + p);
            let near = lines[first..].iter().take_while(|l| l.t < start + 2000).count();
            let marks: Vec<usize> = (first..first + near).filter(|k| begins(&lines[*k])).collect();
            // else the first: they are in the order of the steps. No step begins with an error, the one before ends with it
            let quiet = first + lines[first..].iter().take_while(|l| l.k == "error" && l.t < start + 1000).count();
            from = marks.iter().find(|k| lines[**k].text() == steps[i].name).or(marks.first()).copied().unwrap_or(quiet);
        }
        if n > 0 {
            steps[ran[n - 1]].to = from;
        }
        steps[i].from = from;
        // the next one begins after its first line
        at = (from + 1).min(lines.len());
    }
    if let Some(&i) = ran.last() {
        steps[i].to = lines.len();
    }
}

// ---- the runner's own file ---------------------------------------------------------------

/// Lists `<timeline>_<record>_<page>.log`: size, name and how it begins.
const LIST: &str = r#"cd /actions-runner/_diag/pages 2>/dev/null || exit 0
for f in *.log; do [ -e "$f" ] && echo "$(stat -c %s "$f") $f $(head -c 31 "$f" | tr '\n' ' ')"; done; true"#;
const READ: &str = r#"tail -c "+$1" "/actions-runner/_diag/pages/$2" | head -c "$3""#;

#[derive(Debug, Clone, Default, PartialEq)]
struct Page {
    record: String,
    page: u32,
    size: u64,
    first: u64,
}

impl Page {
    fn file(&self) -> String {
        format!("{}_{}.log", self.record, self.page)
    }
}

fn pages(list: &str) -> Vec<Page> {
    list.lines()
        .filter_map(|l| {
            let mut w = l.splitn(3, ' ');
            let (size, file, begin) = (w.next()?.parse().ok()?, w.next()?, w.next().unwrap_or(""));
            let (record, page) = file.strip_suffix(".log")?.rsplit_once('_')?;
            let ok = record.chars().all(|c| c.is_ascii_hexdigit() || c == '-' || c == '_');
            let first = stamp(&format!("{} ", begin.trim_start_matches('\u{feff}').trim())).map(|(t, _)| t);
            // nothing in it yet
            Some(Page { record: record.into(), page: page.parse().ok()?, size, first: first? }).filter(|_| ok)
        })
        .collect()
}

/// The record that holds the whole job. Every step has one of its own, and each line goes first there and
/// then into the job's: so it begins with the first step, a trifle later.
fn whole_job(p: &[Page]) -> Option<&str> {
    let first = p.iter().map(|p| p.first).min()?;
    let mut same: Vec<&Page> = p.iter().filter(|p| p.first <= first + 100).collect();
    same.sort_by_key(|p| (p.first, p.size));
    same.last().map(|p| p.record.as_str())
}

/// Where we are in the runner's file.
#[derive(Debug, Clone, Default, PartialEq)]
struct Place {
    record: String,
    page: u32,
    offset: u64,
}

// ---- a log somebody looks at -------------------------------------------------------------

#[derive(Default)]
struct Session {
    info: Option<Info>,
    /// (repository, id at GitHub)
    id: Option<(String, u64)>,
    steps: Vec<Step>,
    lines: Vec<Line>,
    /// Counts up when the lines are other ones, not just more.
    rev: u32,
    /// "live" | "github" | ""
    source: &'static str,
    truncated: bool,
    place: Option<Place>,
    secrets: Option<Vec<String>>,
    read_at: Option<Instant>,
    asked_at: Option<Instant>,
    /// GitHub's log is here: nothing more will come.
    done: bool,
    running: bool,
    error: String,
}

impl Session {
    fn restart(&mut self) {
        self.lines.clear();
        self.rev += 1;
        self.truncated = false;
    }

    fn trim(&mut self) {
        if self.lines.len() > MAX_LINES {
            // some more, so that this does not happen with every line
            let extra = self.lines.len() - MAX_LINES * 4 / 5;
            self.lines.drain(..extra);
            self.rev += 1;
            self.truncated = true;
        }
    }

    /// GitHub's word on the job.
    fn ask(&mut self) {
        let Some((repo, id)) = self.id.clone() else { return };
        if self.done || self.asked_at.is_some_and(|t| t.elapsed() < ASK_AGAIN) {
            return;
        }
        self.asked_at = Some(Instant::now());
        match gh::get(&format!("repos/{repo}/actions/jobs/{id}")) {
            Ok(v) => {
                let (info, steps) = read_job(&repo, &v);
                (self.info, self.steps) = (Some(info), steps);
                self.error.clear();
            }
            Err(e) => {
                self.error = redact::clean(e.lines().next().unwrap_or(""), &[]);
                return;
            }
        }
        if self.info.as_ref().is_some_and(|i| i.status == "completed") {
            // not there at once: again next time, and until then what we have
            if let Ok(text) = gh::job_log(&repo, id) {
                self.restart();
                parse(&text, &mut self.lines, self.secrets.as_deref().unwrap_or_default());
                self.trim();
                (self.source, self.done) = ("github", true);
            }
        }
    }

    /// The new lines in the runner's own file.
    fn read(&mut self, name: &str) -> Option<()> {
        let list = pages(&String::from_utf8_lossy(&exec(name, LIST, &[])?));
        let known = self.place.as_ref().filter(|p| list.iter().any(|l| l.record == p.record && l.page >= p.page));
        let mut place = match known {
            Some(p) => p.clone(),
            None => {
                let record = whole_job(&list)?.to_string();
                let page = list.iter().filter(|p| p.record == record).map(|p| p.page).min()?;
                if self.place.is_some() {
                    self.restart();
                }
                Place { record, page, offset: 0 }
            }
        };
        let mut mine: Vec<&Page> = list.iter().filter(|p| p.record == place.record && p.page >= place.page).collect();
        mine.sort_by_key(|p| p.page);
        for (n, p) in mine.iter().enumerate() {
            if p.page != place.page {
                (place.page, place.offset) = (p.page, 0);
            }
            if p.size > place.offset {
                let new = exec(name, READ, &[&(place.offset + 1).to_string(), &p.file(), &CHUNK.to_string()])?;
                // whole lines only: the rest is being written
                let end = new.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
                parse(&String::from_utf8_lossy(&new[..end]), &mut self.lines, self.secrets.as_deref().unwrap_or_default());
                place.offset += end as u64;
                self.source = "live";
                if new.len() >= CHUNK && n + 1 < mine.len() {
                    break; // more of this one first
                }
            }
        }
        self.place = Some(place);
        self.trim();
        Some(())
    }

    fn json(&mut self, rev: u32, from: usize) -> Value {
        split(&mut self.steps, &self.lines);
        let from = if rev == self.rev { from.min(self.lines.len()) } else { 0 };
        json!({
            "job": self.info, "steps": self.steps, "lines": &self.lines[from..], "from": from, "rev": self.rev,
            "source": self.source, "truncated": self.truncated, "done": self.done, "running": self.running, "error": self.error,
        })
    }
}

/// A command in a container of ours; `None` = it failed, e.g. because the container has ended.
fn exec(name: &str, script: &str, args: &[&str]) -> Option<Vec<u8>> {
    let mut c = docker();
    c.args(["exec", name, "sh", "-c", script, "sh"]).args(args).stdin(std::process::Stdio::null());
    let o = c.output().ok()?;
    o.status.success().then_some(o.stdout)
}

type Sessions = HashMap<String, (Instant, Arc<Mutex<Session>>)>;
static SESSIONS: Mutex<Option<Sessions>> = Mutex::new(None);

fn sessions<T>(f: impl FnOnce(&mut Sessions) -> T) -> T {
    f(SESSIONS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new))
}

fn session(name: &str) -> Arc<Mutex<Session>> {
    sessions(|all| {
        all.retain(|_, (used, _)| used.elapsed() < FORGET);
        let s = all.entry(name.into()).or_insert_with(|| (Instant::now(), Default::default()));
        s.0 = Instant::now();
        s.1.clone()
    })
}

/// "https://github.com/o/r/actions/runs/1/job/2": the job's number.
fn id_of(job: &Job) -> Option<(String, u64)> {
    let id = job.url.split_once("/job/")?.1.split(['?', '#', '/']).next()?.parse().ok()?;
    gh::Scope::repo(&job.repo).valid().then(|| (job.repo.clone(), id))
}

/// The log of the job of a runner, for the web UI. `rev` and `from`: what the page has already.
pub fn get(name: &str, rev: u32, from: usize) -> Result<Value, (u16, String)> {
    if !history::valid_name(name) {
        return Err((400, "invalid name".into()));
    }
    if let Some(kept) = store().read_job(name).and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
        return Ok(kept);
    }
    // only our containers: the name alone opens no other one
    let Some(running) = autoscale::runs(name).map_err(|e| (503, e))? else {
        // it has just ended: the page asks again until the log is kept
        let last = sessions(|all| all.get(name).map(|(_, s)| s.clone()));
        let Some(s) = last else { return Ok(json!({ "job": null, "steps": [], "lines": [], "from": 0, "rev": 0, "source": "", "done": false, "running": false, "error": "" })) };
        let mut s = s.lock().unwrap_or_else(|e| e.into_inner());
        s.running = false;
        s.ask();
        return Ok(s.json(rev, from));
    };
    let s = session(name);
    // held while asking: the other pages get the same answer
    let mut s = s.lock().unwrap_or_else(|e| e.into_inner());
    s.running = running;
    if s.secrets.is_none() {
        s.secrets = Some(autoscale::secrets_of(name));
    }
    if s.id.is_none() {
        s.id = autoscale::job_of(name).or_else(|| hook::job_of(name)).and_then(|j| id_of(&j));
    }
    s.ask();
    if running && !s.done && s.read_at.is_none_or(|t| t.elapsed() >= READ_AGAIN) {
        s.read_at = Some(Instant::now());
        s.read(name);
    }
    Ok(s.json(rev, from))
}

// ---- kept with the history ---------------------------------------------------------------

/// The job of a runner that was too short to be seen at work, among the newest runs of its repository.
fn find_job(repo: &str, runner: &str) -> Option<Job> {
    let runs = gh::get(&format!("repos/{repo}/actions/runs?per_page=5")).ok()?;
    runs["workflow_runs"].as_array()?.iter().find_map(|r| {
        let jobs = gh::get(&format!("repos/{repo}/actions/runs/{}/jobs?per_page=100", r["id"].as_u64()?)).ok()?;
        let j = jobs["jobs"].as_array()?.iter().find(|j| j["runner_name"].as_str() == Some(runner))?;
        Some(Job { name: j["name"].as_str()?.into(), repo: repo.into(), url: j["html_url"].as_str()?.into(), workflow: j["workflow_name"].as_str().unwrap_or("").into() })
    })
}

/// As the page gets it, small enough to be kept.
fn kept(s: &mut Session) -> String {
    (s.done, s.running) = (true, false);
    s.error.clear();
    loop {
        let text = s.json(s.rev.wrapping_add(1), 0).to_string();
        if text.len() <= MAX_KEPT || s.lines.is_empty() {
            return text;
        }
        let half = s.lines.len().div_ceil(2);
        s.lines.drain(..half);
        s.truncated = true;
    }
}

/// The runner is gone: gets its job's log from GitHub and keeps it. In the background.
pub fn keep(name: &str, job: Job, secrets: Vec<String>) {
    let name = name.to_string();
    std::thread::spawn(move || {
        let s = session(&name);
        let mut id = id_of(&job);
        for wait in TRIES {
            std::thread::sleep(Duration::from_secs(wait));
            // six questions: not for ever
            id = id.or_else(|| (wait <= TRIES[1]).then(|| find_job(&job.repo, &name)).flatten().and_then(|j| id_of(&j)));
            let mut s = s.lock().unwrap_or_else(|e| e.into_inner());
            s.secrets.get_or_insert_with(|| secrets.clone());
            s.id = s.id.take().or_else(|| id.clone());
            s.asked_at = None;
            s.ask();
            if s.done {
                break;
            }
        }
        let mut s = s.lock().unwrap_or_else(|e| e.into_inner());
        // without GitHub's log: what somebody has seen, or nothing
        if !s.lines.is_empty() {
            s.source = if s.done { "github" } else { "live" };
            let text = kept(&mut s);
            if let Err(e) = store().save_job(&name, &text) {
                event("warn", format!("{name}: Log: {e}"));
            }
        }
        sessions(|all| all.remove(&name));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<Line> {
        let mut v = Vec::new();
        parse(text, &mut v, &[]);
        v
    }

    #[test]
    fn colours_become_names() {
        let s = |t: &str| spans(t).into_iter().map(|(n, t)| format!("{n}|{t}")).collect::<Vec<_>>();
        assert_eq!(s("plain"), ["|plain"]);
        assert_eq!(s("\u{1b}[1m\u{1b}[32m   Compiling\u{1b}[0m larp v0.8.0"), ["b f2|   Compiling", "| larp v0.8.0"]);
        assert_eq!(s("\u{1b}[1;91;44mx\u{1b}[22;39my\u{1b}[mz"), ["b f9 g4|x", "g4|y", "|z"]);
        assert_eq!(s("\u{1b}[38;5;208ma\u{1b}[38;5;2mb\u{1b}[48;2;1;2;255mc\u{1b}[38;5;244md"), ["f#ff8700|a", "f2|b", "f2 g#0102ff|c", "f#808080 g#0102ff|d"]);
        assert_eq!(s("\u{1b}[7mx\u{1b}[27;2;3;4my"), ["f0 g7|x", "d i u|y"]);
        // broken or not a colour: nothing of it is seen
        assert_eq!(s("a\u{1b}[2K\u{1b}[1Gb\u{1b}]0;title\u{7}c\u{1b}]8;;http://x\u{1b}\\d\u{0}\u{8}e\tf"), ["|abcde\tf"]);
        for t in ["\u{1b}", "\u{1b}[", "\u{1b}[38;5m", "\u{1b}[38;2;1m", "\u{1b}[38m", "\u{1b}[999m", "\u{1b}[38;5;999m", "\u{1b}]x", "\u{1b}[38;2;300;1;1m"] {
            assert_eq!(s(&format!("a{t}")), ["|a"], "{t:?}");
        }
        assert_eq!(s("\u{1b}[31;evilm<b>"), ["|vilm<b>"]);
    }

    #[test]
    fn lines_have_a_time_and_a_kind() {
        let v = lines(
            "\u{feff}2026-12-29T10:00:00.1234567Z ##[group]Run cargo build\n\
             2026-12-29T10:00:00.2234567Z \u{1b}[36;1mcargo build\u{1b}[0m\n\
             2026-12-29T10:00:00.3234567Z ##[endgroup]\n\
             2026-12-29T10:00:01.0000000Z ##[error]one\n\
             two\n\
             2026-12-29T10:00:02.0000000Z 10%\r20%\r\n\
             2026-12-29T10:00:03.0000000Z [command]/usr/bin/git version\n\
             2026-12-29T10:00:03.0000000Z ##[other]x\n\
             2026-12-29T10:00:04.0000000Z\n",
        );
        let got: Vec<(u64, &str, String)> = v.iter().map(|l| (l.t % 100_000, l.k.as_str(), l.text())).collect();
        let want = [(123, "group", "Run cargo build"), (223, "", "cargo build"), (323, "endgroup", ""), (1000, "error", "one"), (1000, "", "two"), (2000, "", "20%"), (3000, "command", "/usr/bin/git version"), (3000, "", "##[other]x"), (4000, "", "")];
        assert_eq!(got, want.map(|(t, k, x)| (t, k, x.to_string())));
        assert_eq!(serde_json::to_value(&v[1]).unwrap(), json!({ "t": v[1].t, "s": [["b f6", "cargo build"]] }));
        assert_eq!(lines(&"é".repeat(MAX_LINE))[0].text().len(), MAX_LINE);
    }

    #[test]
    fn secrets_are_hidden_also_between_colours() {
        let mut v = Vec::new();
        parse("a \u{1b}[31mghp_abcdefgh\u{1b}[0mijklmnop0123456789 b\nx my-se\u{1b}[1mcret-1 y\n\u{1b}[32mok", &mut v, &["my-secret-1".into()]);
        assert_eq!(v.iter().map(Line::text).collect::<Vec<_>>(), ["a *** b", "x *** y", "ok"]);
        assert_eq!(v[2].s[0].0, "f2");
    }

    fn step(name: &str, started: Option<u64>, conclusion: &str) -> Step {
        Step { name: name.into(), started, conclusion: conclusion.into(), ..Default::default() }
    }

    fn at(list: &[(f64, &str)]) -> Vec<Line> {
        list.iter().map(|(t, l)| parse_line(l, (*t * 1000.0) as u64, &[])).collect()
    }

    #[test]
    fn every_step_gets_its_lines() {
        let l = at(&[
            (10.1, "Current runner version"),
            (11.9, "Complete job name: build"),
            // three steps begin within the same second
            (12.1, "##[group]Run actions/checkout@v4"),
            (12.2, "##[endgroup]"),
            (12.5, "##[group]Run echo hi"),
            (12.6, "hi"),
            (12.8, "##[group]Run cargo test"),
            (19.0, "ok"),
            (20.3, "last of the test"),
            (20.4, "Post job cleanup."),
            (20.9, "Cleaning up orphan processes"),
        ]);
        let mut s = vec![
            step("Set up job", Some(10), "success"),
            step("Run actions/checkout@v4", Some(12), "success"),
            step("Say hi", Some(12), "success"),
            step("Not now", Some(12), "skipped"),
            step("Test", Some(12), "success"),
            step("Post Run actions/checkout@v4", Some(20), "success"),
            step("Complete job", Some(20), "success"),
            step("Later", None, ""),
        ];
        split(&mut s, &l);
        let got: Vec<(usize, usize)> = s.iter().map(|s| (s.from, s.to)).collect();
        assert_eq!(got, [(0, 2), (2, 4), (4, 6), (0, 0), (6, 9), (9, 10), (10, 11), (0, 0)]);

        // while it runs: GitHub does not know yet that the next one has begun
        let mut now = vec![step("Set up job", Some(10), "success"), step("Run actions/checkout@v4", Some(12), ""), step("Say hi", None, "")];
        split(&mut now, &l[..4]);
        assert_eq!((now[0].to, now[1].from, now[1].to), (2, 2, 4));
        // begun, but it has said nothing
        let mut quiet = vec![step("Set up job", Some(10), "success"), step("Sleep", Some(30), "")];
        split(&mut quiet, &l);
        assert_eq!((quiet[0].to, quiet[1].from, quiet[1].to), (11, 11, 11));
        // the groups of a composite action are no steps
        let l = at(&[(1.0, "a"), (5.1, "##[group]Run my/action@v1"), (5.2, "##[group]Run inner"), (6.0, "##[group]Run other/action@v1")]);
        let mut s = vec![step("Set up job", Some(1), ""), step("Run my/action@v1", Some(5), ""), step("Run other/action@v1", Some(5), "")];
        split(&mut s, &l);
        assert_eq!((s[1].from, s[1].to, s[2].from, s[2].to), (1, 3, 3, 4));
        split(&mut [], &l);
        split(&mut s, &[]);
        assert_eq!((s[1].from, s[2].to), (0, 0));
    }

    #[test]
    fn finds_the_file_of_the_whole_job() {
        let list = "4096 11-aa_22-bb_1.log \u{feff}2026-12-29T10:00:00.1000001Z\n\
            4096 11-aa_33-cc_1.log \u{feff}2026-12-29T10:00:00.1000001Z\n\
            0 11-aa_44-dd_1.log \n\
            9000 11-aa_55-ee_1.log \u{feff}2026-12-29T10:00:09.1000001Z\n\
            1 ../x_1.log 2026-12-29T10:00:00.1000001Z\nrubbish\n";
        let mut p = pages(list);
        assert_eq!(p.iter().map(Page::file).collect::<Vec<_>>(), ["11-aa_22-bb_1.log", "11-aa_33-cc_1.log", "11-aa_55-ee_1.log"]);
        p[1].first += 1;
        assert_eq!(whole_job(&p), Some("11-aa_33-cc"));
        // the first step is over: only the job's is that old
        p.remove(0);
        assert_eq!(whole_job(&p), Some("11-aa_33-cc"));
        assert_eq!(whole_job(&[]), None);
    }

    #[test]
    fn the_page_gets_what_is_new() {
        let mut s = Session { lines: lines("a\nb\nc"), rev: 3, ..Default::default() };
        let n = |v: Value| (v["from"].as_u64().unwrap(), v["lines"].as_array().unwrap().len());
        assert_eq!((n(s.json(3, 2)), n(s.json(2, 2)), n(s.json(3, 9))), ((2, 1), (0, 3), (3, 0)));
        s.lines = lines(&"x\n".repeat(MAX_LINES + 1));
        s.trim();
        assert_eq!((s.lines.len(), s.rev, s.truncated), (MAX_LINES * 4 / 5, 4, true));
        s.lines = lines(&format!("{}\n", "y".repeat(9000)).repeat(1000));
        let text = kept(&mut s);
        let v: Value = serde_json::from_str(&text).unwrap();
        assert!(text.len() <= MAX_KEPT && v["done"] == true && v["lines"].as_array().unwrap().len() == 250, "{}", text.len());
    }

    #[test]
    fn the_address_tells_the_job() {
        let j = |repo: &str, url: &str| id_of(&Job { name: "x".into(), repo: repo.into(), url: url.into(), ..Default::default() });
        assert_eq!(j("o/r", "https://github.com/o/r/actions/runs/1/job/22?pr=3"), Some(("o/r".into(), 22)));
        assert_eq!((j("o/r", "https://github.com/o/r/actions"), j("../x", "https://github.com/o/r/actions/runs/1/job/22")), (None, None));
    }
}
