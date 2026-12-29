//! Server mode: profiles other people share on GitHub, as a file `runner-manager-profile.json` (format in
//! the README).
//!
//! Such a file holds shell commands that run as root while the image is built. So nothing is taken over
//! unseen: the preview shows the whole file, the import carries the checksum of what was shown and fails
//! when the file is another one by now, and the first build needs a click (`Source::approved`).

use crate::autoscale::{self, Config};
use crate::gh::{self, Scope};
use crate::profiles::{self, Profile, Source};
use crate::redact;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};

const FILE_NAME: &str = "runner-manager-profile.json";
const MAX_FILE: usize = 64 * 1024;
const MAX_QUERY: usize = 200;
/// The curated list: read from GitHub, so it can grow without an update of the manager; else the one built in.
const INDEX_REPO: &str = "jonathansigg/runner-manager";
const INDEX_PATH: &str = "profiles/index.json";
const INDEX: &str = include_str!("../profiles/index.json");

/// HTTP status and message.
type Error = (u16, String);

fn bad(e: impl Into<String>) -> Error {
    (400, e.into())
}

// ---- the file ----------------------------------------------------------------------------

/// The file as it is written; a field nobody knows is an error, not a surprise.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    apt: Vec<String>,
    #[serde(default)]
    setup: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    verify: Option<String>,
}

/// Characters that make a text look different from what a shell gets: control characters, invisible ones
/// and those that turn the direction of writing.
fn hidden_char(c: char) -> bool {
    (c.is_control() && c != '\n' && c != '\t')
        || matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{3164}' | '\u{ffa0}')
        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{fff0}'..='\u{fffb}' | '\u{e0000}'..='\u{e0fff}')
}

/// The profile in a file, strictly checked. No access to anything.
fn parse(content: &[u8]) -> Result<Profile, String> {
    if content.len() > MAX_FILE {
        return Err(format!("Datei zu groß / file too large: max. {} KB", MAX_FILE / 1024));
    }
    let f: File = serde_json::from_slice(content).map_err(|e| format!("Keine gültige Profil-Datei / not a valid profile file: {e}"))?;
    let name = f.name.trim();
    if name.is_empty() {
        return Err("name: fehlt / missing".into());
    }
    let env = f.env.iter().flat_map(|(k, v)| [k, v]);
    let texts = [&f.name, &f.description].into_iter().chain(&f.base).chain(&f.apt).chain(&f.setup).chain(env).chain(&f.verify);
    if let Some(c) = texts.flat_map(|t| t.chars()).find(|c| hidden_char(*c)) {
        return Err(format!("Unsichtbares Zeichen / invisible character: U+{:04X}", c as u32));
    }
    let p = Profile {
        label: name.into(),
        description: f.description.trim().into(),
        base: f.base,
        apt: f.apt,
        setup: f.setup.join("\n"),
        env: f.env,
        verify: f.verify.unwrap_or_default(),
        ..Default::default()
    };
    p.validate()?;
    Ok(p)
}

fn sha256(content: &[u8]) -> String {
    Sha256::digest(content).iter().map(|b| format!("{b:02x}")).collect()
}

/// Repository and path must be usable in an address: nothing that leads to another part of GitHub's API.
pub fn check_place(repo: &str, path: &str) -> Result<(), String> {
    let plain = |s: &str| !s.is_empty() && s != "." && s != "..";
    if !Scope::repo(repo).valid() || Scope::repo(repo).path != repo || repo.len() > 200 || !repo.split('/').all(plain) {
        return Err(format!("Ungültiges Repository / invalid repository: {repo:?}"));
    }
    if path.len() > 500 || !path.ends_with(".json") || !path.split('/').all(plain) || path.chars().any(|c| hidden_char(c) || "\n\t\\".contains(c)) {
        return Err(format!("Ungültiger Pfad / invalid path: {path:?}"));
    }
    Ok(())
}

/// A path for an address; `/` stays.
fn encode(path: &str) -> String {
    let keep = |b: u8| b.is_ascii_alphanumeric() || b"-_.~/".contains(&b);
    path.bytes().map(|b| if keep(b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn page(repo: &str, path: &str) -> String {
    format!("https://github.com/{repo}/blob/HEAD/{}", encode(path))
}

/// Standard base64 as GitHub sends it, with line breaks.
pub(crate) fn base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut n) = (0u32, 0);
    let mut it = text.bytes().filter(|b| !b.is_ascii_whitespace());
    for b in it.by_ref() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        bits = bits << 6 | v as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
            bits &= (1 << n) - 1;
        }
    }
    it.all(|b| b == b'=').then_some(out)
}

/// The bytes in GitHub's answer about a file.
fn content_of(v: &Value) -> Result<Vec<u8>, String> {
    if v["type"].as_str() != Some("file") {
        return Err("Keine Datei / not a file".into());
    }
    // before decoding: GitHub sends up to 1 MB
    if v["size"].as_u64().is_none_or(|s| s > MAX_FILE as u64) {
        return Err(format!("Datei zu groß / file too large: max. {} KB", MAX_FILE / 1024));
    }
    let text = v["content"].as_str().filter(|_| v["encoding"].as_str() == Some("base64"));
    text.and_then(base64).ok_or_else(|| "GitHub: content".into())
}

fn fetch(repo: &str, path: &str, git_ref: Option<&str>) -> Result<Vec<u8>, Error> {
    check_place(repo, path).map_err(bad)?;
    let q = git_ref.map(|r| format!("?ref={r}")).unwrap_or_default();
    let v = gh::get(&format!("repos/{repo}/contents/{}{q}", encode(path))).map_err(|e| bad(redact::clean(&e, &[])))?;
    content_of(&v).map_err(bad)
}

// ---- search ------------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct Index {
    profiles: Vec<IndexEntry>,
}

/// Either a preset of the manager or a file on GitHub.
#[derive(Debug, Deserialize)]
struct IndexEntry {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    preset: Option<String>,
    #[serde(default)]
    repo: String,
    #[serde(default)]
    path: String,
}

impl IndexEntry {
    fn usable(&self) -> bool {
        match &self.preset {
            Some(p) => profiles::preset(p).is_some(),
            None => check_place(&self.repo, &self.path).is_ok(),
        }
    }

    /// Whether every word of the search is in it.
    fn matches(&self, q: &str) -> bool {
        let all = format!("{} {} {} {} {}", self.name, self.description, self.preset.as_deref().unwrap_or(""), self.repo, self.path).to_lowercase();
        q.to_lowercase().split_whitespace().all(|w| all.contains(w))
    }

    fn json(&self) -> Value {
        match &self.preset {
            Some(p) => json!({ "from": "preset", "preset": p, "name": self.name, "description": self.description }),
            None => json!({ "from": "index", "repo": self.repo, "path": self.path, "name": self.name, "description": self.description, "url": page(&self.repo, &self.path) }),
        }
    }
}

fn parse_index(text: &[u8]) -> Result<Vec<IndexEntry>, String> {
    let i: Index = serde_json::from_slice(text).map_err(|e| e.to_string())?;
    // an entry for a newer version of the manager is no reason to drop the others
    Ok(i.profiles.into_iter().filter(IndexEntry::usable).collect())
}

/// The files in GitHub's answer to a code search.
fn parse_hits(v: &Value) -> Vec<Value> {
    let hit = |i: &Value| {
        let (repo, path) = (i["repository"]["full_name"].as_str()?, i["path"].as_str()?);
        if path.rsplit('/').next() != Some(FILE_NAME) || check_place(repo, path).is_err() {
            return None;
        }
        let about = i["repository"]["description"].as_str().unwrap_or("");
        Some(json!({ "from": "github", "repo": repo, "path": path, "name": repo, "description": about, "url": page(repo, path) }))
    };
    v["items"].as_array().into_iter().flatten().filter_map(hit).collect()
}

/// The curated list first, then what GitHub finds. `error` = GitHub's search did not work.
pub fn search(q: &str) -> Value {
    let q: String = q.chars().filter(|c| !hidden_char(*c)).take(MAX_QUERY).collect();
    let q = q.split_whitespace().collect::<Vec<_>>().join(" ");
    let online = fetch(INDEX_REPO, INDEX_PATH, Some("master")).ok().and_then(|t| parse_index(&t).ok());
    let index = online.unwrap_or_else(|| parse_index(INDEX.as_bytes()).unwrap_or_default());
    let mut results: Vec<Value> = index.iter().filter(|e| e.matches(&q)).map(IndexEntry::json).collect();
    let mut error = String::new();
    match gh::search_code(format!("filename:{FILE_NAME} {q}").trim()) {
        Ok(v) => results.extend(parse_hits(&v)),
        Err(e) => error = redact::clean(&e, &[]),
    }
    let mut seen = HashSet::new();
    results.retain(|r| r["repo"].is_null() || seen.insert((r["repo"].clone(), r["path"].clone())));
    json!({ "results": results, "error": error })
}

// ---- preview and import ------------------------------------------------------------------

/// Everything in the file, as it would be built. Changes nothing.
pub fn preview(repo: &str, path: &str) -> Result<Value, Error> {
    let content = fetch(repo, path, None)?;
    let p = parse(&content).map_err(bad)?;
    Ok(json!({
        "repo": repo,
        "path": path,
        "url": page(repo, path),
        "sha256": sha256(&content),
        "content": String::from_utf8_lossy(&content),
        "dockerfile": profiles::draft_dockerfile(&p, &autoscale::config().image),
        "profile": p,
    }))
}

/// Adds the profile in `content` to the settings, under a free id. `shown` is the checksum of what the
/// preview showed.
fn add(cfg: &mut Config, repo: &str, path: &str, content: &[u8], shown: &str) -> Result<String, Error> {
    let sha = sha256(content);
    if sha != shown {
        return Err((409, "Die Datei wurde seit der Vorschau geändert, bitte neu ansehen / the file changed since the preview, please look at it again".into()));
    }
    let mut p = parse(content).map_err(bad)?;
    p.source = Some(Source { repo: repo.into(), path: path.into(), sha256: sha, edited: false, approved: false });
    let id = profiles::free_id(&cfg.profiles, &p.label);
    cfg.profiles.insert(id.clone(), p);
    Ok(id)
}

/// Takes over the file the preview showed; returns the new profile's id. Builds nothing.
pub fn import(repo: &str, path: &str, shown: &str) -> Result<String, Error> {
    if shown.is_empty() {
        return Err(bad("sha256 missing"));
    }
    let content = fetch(repo, path, None)?;
    let mut cfg = autoscale::config();
    let id = add(&mut cfg, repo, path, &content, shown)?;
    autoscale::set_config(cfg).map_err(bad)?;
    autoscale::event("info", format!("Profil {id} importiert aus {repo} / profile {id} imported from {repo}"));
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"{"name":" Bun ","description":"JS","base":"me/r:1","apt":["unzip"],"setup":["a b","c\nd"],"env":{"A":"1"},"verify":"bun -v"}"#;

    #[test]
    fn reads_the_format() {
        let p = parse(GOOD.as_bytes()).unwrap();
        assert_eq!((p.label.as_str(), p.description.as_str(), p.base.as_deref()), ("Bun", "JS", Some("me/r:1")));
        assert_eq!((p.setup.as_str(), p.verify.as_str(), p.env["A"].as_str(), p.apt.len()), ("a b\nc\nd", "bun -v", "1", 1));
        assert_eq!(p.source, None);
        assert_eq!(parse(br#"{"name":"x"}"#).unwrap(), Profile { label: "x".into(), ..Default::default() });
        // all of it is in the Dockerfile the preview shows
        let d = profiles::draft_dockerfile(&p, "usual");
        assert!(d.starts_with("FROM me/r:1\n") && d.contains("unzip") && d.contains("a b\\nc\\nd") && d.contains("ENV A=\"1\"") && d.trim_end().ends_with("\"bun -v\"]"), "{d}");
    }

    #[test]
    fn refuses_everything_else() {
        for t in [
            "", "x", "[]", "{}", r#"{"name":""}"#, r#"{"name":"  "}"#, r#"{"name":1}"#,
            // unknown, doubled, of another type
            r#"{"name":"x","extra":1}"#, r#"{"name":"x","approved":true}"#, r#"{"name":"x","name":"y"}"#, r#"{"name":"x","setup":"a"}"#, r#"{"name":"x"} x"#,
            // the rules for own profiles
            r#"{"name":"x","apt":["-oA=b"]}"#, r#"{"name":"x","apt":["a; b"]}"#, r#"{"name":"x","base":"--privileged"}"#, r#"{"name":"x","env":{"A-B":"1"}}"#,
            r#"{"name":"x","env":{"PATH":"/evil"}}"#, r#"{"name":"x\ny"}"#,
            // looks like something else
            r#"{"name":"x","setup":["a\rb"]}"#, r#"{"name":"x","setup":["a\u202eb"]}"#, r#"{"name":"x","verify":"a\u200bb"}"#, r#"{"name":"x","setup":["a\u001b[8mb"]}"#,
            r#"{"name":"x","env":{"A":"\udb40\udc41"}}"#,
        ] {
            assert!(parse(t.as_bytes()).is_err(), "{t}");
        }
        assert!(parse(b"{\"name\":\"\xff\"}").is_err());
        assert!(parse(json!({ "name": "x", "setup": ["a".repeat(8193)] }).to_string().as_bytes()).is_err());
        assert!(parse(json!({ "name": "x", "setup": ["a".repeat(5000), "b".repeat(5000)] }).to_string().as_bytes()).is_err());
        let padded = |n: usize| format!("{GOOD}{}", " ".repeat(n - GOOD.len()));
        assert!(parse(padded(MAX_FILE).as_bytes()).is_ok() && parse(padded(MAX_FILE + 1).as_bytes()).unwrap_err().contains("64 KB"));
    }

    #[test]
    fn takes_only_what_was_shown() {
        let (repo, path, mut cfg) = ("o/r", "runner-manager-profile.json", Config::default());
        let sha = sha256(GOOD.as_bytes());
        assert_eq!(sha.len(), 64);
        let changed = GOOD.replace("a b", "a c");
        for (content, shown) in [(changed.as_str(), sha.as_str()), (GOOD, ""), (GOOD, &sha.to_uppercase()), (GOOD, &sha[..63])] {
            assert_eq!(add(&mut cfg, repo, path, content.as_bytes(), shown).unwrap_err().0, 409, "{shown}");
        }
        // shown or not, it must be valid
        assert_eq!(add(&mut cfg, repo, path, b"{}", &sha256(b"{}")).unwrap_err().0, 400);
        assert!(cfg.profiles.is_empty());

        assert_eq!(add(&mut cfg, repo, path, GOOD.as_bytes(), &sha).unwrap(), "bun");
        assert_eq!(add(&mut cfg, repo, path, GOOD.as_bytes(), &sha).unwrap(), "bun-2");
        let p = &cfg.profiles["bun"];
        assert_eq!(p.source, Some(Source { repo: repo.into(), path: path.into(), sha256: sha, edited: false, approved: false }));
        assert!(p.awaits_approval() && cfg.validate().is_ok());
    }

    #[test]
    fn places_stay_inside_the_repository() {
        for (r, p) in [("o/r", "a.json"), ("o-1/r.x", "a b/ü#?%.json")] {
            assert_eq!(check_place(r, p), Ok(()));
        }
        for (r, p) in [
            ("o", "a.json"), ("o/r/x", "a.json"), ("../..", "a.json"), ("o/..", "a.json"), (" o/r", "a.json"), ("o/r?", "a.json"), ("", "a.json"), ("o/r", ""),
            ("o/r", "a.txt"), ("o/r", "/a.json"), ("o/r", "a//b.json"), ("o/r", "../a.json"), ("o/r", "a/./b.json"), ("o/r", "a\n.json"), ("o/r", "a\\b.json"),
        ] {
            assert!(check_place(r, p).is_err(), "{r} {p}");
        }
        assert_eq!(encode("a b/ü#?%{x}.json"), "a%20b/%C3%BC%23%3F%25%7Bx%7D.json");
    }

    #[test]
    fn decodes_githubs_answer() {
        assert_eq!(base64("YWRt\naW46c2Vj\ncmV0\n").unwrap(), b"admin:secret");
        assert_eq!((base64("YQ=="), base64("YWI="), base64("")), (Some(b"a".to_vec()), Some(b"ab".to_vec()), Some(vec![])));
        assert!(base64("a*b").is_none() && base64("YQ==YQ==").is_none());
        let v = |size: u64| json!({ "type": "file", "size": size, "encoding": "base64", "content": "YQ==" });
        assert_eq!(content_of(&v(1)).unwrap(), b"a");
        assert!(content_of(&v(MAX_FILE as u64 + 1)).unwrap_err().contains("64 KB"));
        assert!(content_of(&json!([])).is_err() && content_of(&json!({ "type": "symlink", "size": 1 })).is_err());
        assert!(content_of(&json!({ "type": "file", "size": 1, "encoding": "none", "content": "" })).is_err());
    }

    #[test]
    fn finds_files_on_github() {
        let item = |repo: &str, path: &str| json!({ "path": path, "repository": { "full_name": repo, "description": null }, "html_url": "javascript:x" });
        let hits = parse_hits(&json!({ "items": [
            item("o/r", "x/runner-manager-profile.json"), item("o/r", "my-runner-manager-profile.json"), item("../x", "runner-manager-profile.json"), {}
        ] }));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["url"], "https://github.com/o/r/blob/HEAD/x/runner-manager-profile.json");
        assert!(parse_hits(&json!({})).is_empty());
    }

    /// The curated list and the examples of this repository.
    #[test]
    fn the_index_is_valid() {
        let all: Index = serde_json::from_str(INDEX).unwrap();
        let usable = parse_index(INDEX.as_bytes()).unwrap();
        assert!(usable.len() == all.profiles.len() && usable.len() >= 3);
        for e in usable.iter().filter(|e| e.preset.is_none() && e.repo == INDEX_REPO) {
            let text = std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(&e.path)).unwrap();
            assert_eq!(parse(&text).unwrap().label, e.name, "{}", e.path);
        }
        // and the example in the documentation
        let readme = include_str!("../README.md").replace("\r\n", "\n");
        let example = readme.split("```json\n").nth(1).unwrap().split("```").next().unwrap();
        assert_eq!(parse(example.as_bytes()).unwrap().label, "Bun");
        let find = |q: &str| usable.iter().filter(|e| e.matches(q)).count();
        assert!(find("") == usable.len() && find("BUN") == 1 && find("bun nothing") == 0);
        assert!(parse_index(br#"{"profiles":[{"name":"x","preset":"gone"},{"name":"y","repo":"o/r","path":"../a.json"}]}"#).unwrap().is_empty());
    }
}
