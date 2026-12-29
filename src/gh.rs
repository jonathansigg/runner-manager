//! GitHub through the GitHub CLI (`gh`): its sign-in is reused, tokens never leave this process.

use crate::i18n::{tr, trf};
use crate::sys;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Where runners are registered: a repository (owner/repo) or an organization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Hash, PartialOrd, Ord)]
pub struct Scope {
    pub kind: String, // "repo" | "org"
    pub path: String, // "owner/repo" | "org"
}

impl Scope {
    pub fn repo(p: &str) -> Scope {
        Scope { kind: "repo".into(), path: p.trim().trim_matches('/').to_string() }
    }
    pub fn org(p: &str) -> Scope {
        Scope { kind: "org".into(), path: p.trim().trim_matches('/').to_string() }
    }

    /// From a runner's gitHubUrl (https://github.com/owner/repo or https://github.com/org).
    pub fn from_url(url: &str) -> Option<Scope> {
        let rest = url.trim().trim_end_matches('/');
        let rest = rest.strip_prefix("https://").or_else(|| rest.strip_prefix("http://")).unwrap_or(rest);
        let mut parts = rest.split('/');
        let _host = parts.next()?;
        let segs: Vec<&str> = parts.filter(|s| !s.is_empty()).collect();
        match segs.as_slice() {
            [org] if *org != "enterprises" => Some(Scope::org(org)),
            [owner, repo] if *owner != "enterprises" => Some(Scope::repo(&format!("{owner}/{repo}"))),
            _ => None,
        }
    }

    pub fn valid(&self) -> bool {
        let ok_chars = |s: &str| !matches!(s, "" | "." | "..") && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
        match self.kind.as_str() {
            "repo" => {
                let p: Vec<&str> = self.path.split('/').collect();
                p.len() == 2 && p.iter().all(|s| ok_chars(s))
            }
            "org" => ok_chars(&self.path),
            _ => false,
        }
    }

    pub fn api(&self) -> String {
        if self.kind == "org" {
            format!("orgs/{}", self.path)
        } else {
            format!("repos/{}", self.path)
        }
    }

    pub fn url(&self) -> String {
        format!("https://github.com/{}", self.path)
    }

    /// The scope part of the Windows service name config.cmd would give: owner-repo or org.
    pub fn service_part(&self) -> String {
        self.path.replace('/', "-")
    }
}

/// A token given at run time (server mode: the web UI's sign-in); `gh` then uses it as GH_TOKEN.
static TOKEN: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub fn set_token(t: Option<String>) {
    forget_status();
    *TOKEN.lock().unwrap_or_else(|e| e.into_inner()) = t;
}

fn gh() -> std::process::Command {
    let mut c = sys::hidden("gh");
    if let Some(t) = TOKEN.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        c.env("GH_TOKEN", t);
    }
    c.env("GH_PROMPT_DISABLED", "1").env("NO_COLOR", "1").env("GH_NO_UPDATE_NOTIFIER", "1");
    c
}

/// `gh` with its own stored login (hosts file) only: no token from us or the environment.
pub fn hosts_command() -> std::process::Command {
    let mut c = sys::hidden("gh");
    c.env_remove("GH_TOKEN").env_remove("GITHUB_TOKEN");
    c.env("NO_COLOR", "1").env("GH_NO_UPDATE_NOTIFIER", "1");
    c
}

/// Removes gh's stored login for github.com, all accounts. Errors do not matter: maybe there is none.
pub fn hosts_logout() {
    forget_status();
    let logout = |user: Option<&str>| {
        let mut c = hosts_command();
        c.env("GH_PROMPT_DISABLED", "1").args(["auth", "logout", "--hostname", "github.com"]);
        if let Some(u) = user {
            c.args(["--user", u]);
        }
        sys::run(c, None).is_ok_and(|o| o.ok)
    };
    if logout(None) {
        return;
    }
    // several accounts: gh wants a name
    let mut c = hosts_command();
    c.args(["auth", "status", "--hostname", "github.com"]);
    if let Ok(o) = sys::run(c, None) {
        for u in accounts(&o.text()) {
            logout(Some(&u));
        }
    }
}

/// The account names in `gh auth status`: "Logged in to github.com account NAME (...)".
fn accounts(status: &str) -> Vec<String> {
    status
        .lines()
        .filter_map(|l| l.split_once(" to github.com account ")?.1.split_whitespace().next().map(String::from))
        .collect()
}

fn gh_error(o: &sys::Output) -> String {
    let t = o.text();
    let t = t.trim();
    if t.to_lowercase().contains("rate limit") {
        // also a 403, but no matter of rights
        return t.to_string();
    }
    if t.contains("HTTP 403") || t.contains("Resource not accessible") {
        return format!("{t}\n({})", tr("gh.need_admin"));
    }
    if t.contains("HTTP 404") {
        return format!("{t}\n({})", tr("gh.not_found_hint"));
    }
    if t.is_empty() {
        trf("gh.failed", &[("code", &o.code)])
    } else {
        t.to_string()
    }
}

/// One answer of GitHub takes no longer; without a limit a dead connection would stop everything.
const LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// `gh api` with an optional JSON body. An empty answer (204) is `Value::Null`.
pub fn api(method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
    let mut c = gh();
    c.args(["api", "-X", method, path, "-H", "Accept: application/vnd.github+json"]);
    let data = body.map(|b| b.to_string().into_bytes());
    if data.is_some() {
        c.args(["--input", "-"]);
    }
    // sys::run fails only when gh cannot be started at all
    let o = sys::run_within(c, data.as_deref(), LIMIT).map_err(|_| tr("gh.missing"))?;
    if !o.ok {
        return Err(gh_error(&o));
    }
    let s = o.stdout.trim();
    if s.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(s).map_err(|e| trf("gh.bad_answer", &[("e", &e)]))
}

pub fn get(path: &str) -> Result<Value, String> {
    api("GET", path, None)
}

/// The log of an ended job, as text.
pub fn job_log(repo: &str, id: u64) -> Result<String, String> {
    let mut c = gh();
    c.args(["api", &format!("repos/{repo}/actions/jobs/{id}/logs")]);
    let o = sys::run_within(c, None, LIMIT).map_err(|_| tr("gh.missing"))?;
    if o.ok { Ok(o.stdout) } else { Err(gh_error(&o)) }
}

/// GitHub's code search. `-f` takes the text as it is, whatever it contains.
pub fn search_code(q: &str) -> Result<Value, String> {
    let mut c = gh();
    c.args(["api", "-X", "GET", "search/code", "-H", "Accept: application/vnd.github+json", "-f", &format!("q={q}"), "-f", "per_page=30"]);
    let o = sys::run(c, None).map_err(|_| tr("gh.missing"))?;
    if !o.ok {
        return Err(gh_error(&o));
    }
    serde_json::from_str(o.stdout.trim()).map_err(|e| trf("gh.bad_answer", &[("e", &e)]))
}

#[derive(Clone, Serialize, Default)]
pub struct GhStatus {
    pub installed: bool,
    pub signed_in: bool,
    pub login: String,
    pub detail: String,
}

/// The last answer of `status` and when.
static STATUS: std::sync::Mutex<Option<(std::time::Instant, GhStatus)>> = std::sync::Mutex::new(None);

fn forget_status() {
    *STATUS.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// `status` for the web UI, which asks every few seconds in every open tab: each answer costs questions at
/// GitHub, and they are limited to 5000 an hour, for the runners too.
pub fn recent_status() -> GhStatus {
    // held while asking: many tabs, one question
    let mut last = STATUS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, s)) = last.as_ref().filter(|(t, s)| t.elapsed().as_secs() < if s.signed_in { 300 } else { 5 }) {
        return s.clone();
    }
    let mut new = status();
    if let Some((_, old)) = last.as_ref().filter(|(_, o)| o.signed_in && !new.signed_in && new.detail.to_lowercase().contains("rate limit")) {
        new = old.clone();
    }
    *last = Some((std::time::Instant::now(), new.clone()));
    new
}

pub fn status() -> GhStatus {
    let mut st = GhStatus::default();
    let mut c = gh();
    c.args(["auth", "status"]);
    match sys::run(c, None) {
        Err(_) => {
            st.detail = tr("gh.missing");
        }
        Ok(o) => {
            st.installed = true;
            st.detail = o.text();
            if o.ok {
                match get("user") {
                    Ok(u) => {
                        st.signed_in = true;
                        st.login = u["login"].as_str().unwrap_or("").to_string();
                    }
                    Err(e) => st.detail = e,
                }
            }
        }
    }
    st
}

/// The runner registration or removal token for a scope; never shown or logged.
pub fn runner_token(scope: &Scope, kind: &str) -> Result<String, String> {
    let v = api("POST", &format!("{}/actions/runners/{kind}", scope.api()), None)?;
    v["token"].as_str().map(|s| s.to_string()).ok_or_else(|| tr("gh.no_token"))
}

/// Sets a secret: gh encrypts it with the repository's/organization's public key.
pub fn set_secret(scope: &Scope, name: &str, value: &str, visibility: &str) -> Result<(), String> {
    let mut c = gh();
    c.args(["secret", "set", name]);
    if scope.kind == "org" {
        c.args(["--org", &scope.path, "--visibility", if visibility.is_empty() { "all" } else { visibility }]);
    } else {
        c.args(["--repo", &scope.path]);
    }
    let o = sys::run(c, Some(value.as_bytes()))?;
    if o.ok {
        Ok(())
    } else {
        Err(gh_error(&o))
    }
}

/// Repositories the signed-in user can see (for suggestions), newest first, and whether each is public.
pub fn repo_list_with_visibility() -> Vec<(String, bool)> {
    let v = get("user/repos?per_page=100&sort=pushed&affiliation=owner,organization_member,collaborator").unwrap_or_default();
    v.as_array().into_iter().flatten().filter(|r| r["permissions"]["admin"].as_bool().unwrap_or(false)).filter_map(|r| Some((r["full_name"].as_str()?.to_string(), is_public(r) == Some(true)))).collect()
}

pub fn repo_list() -> Vec<String> {
    repo_list_with_visibility().into_iter().map(|(n, _)| n).collect()
}

/// Whether a repository of GitHub's answer is public; `None` = it does not say.
pub fn is_public(repo: &Value) -> Option<bool> {
    repo["private"].as_bool().map(|p| !p)
}

pub fn org_list() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(v) = get("user/orgs?per_page=100") {
        if let Some(a) = v.as_array() {
            for o in a {
                if let Some(n) = o["login"].as_str() {
                    out.push(n.to_string());
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_from_urls() {
        assert_eq!(Scope::from_url("https://github.com/jonathansigg/larp-launcher"), Some(Scope::repo("jonathansigg/larp-launcher")));
        assert_eq!(Scope::from_url("https://github.com/my-org/"), Some(Scope::org("my-org")));
        assert_eq!(Scope::from_url("https://github.com/enterprises/x"), None);
        assert_eq!(Scope::from_url("https://github.com"), None);
    }

    #[test]
    fn accounts_from_status() {
        let s = "github.com\n  ✓ Logged in to github.com account foo (/data/gh/hosts.yml)\n  - Active account: true\n  X Failed to log in to github.com account b-r (default)\n";
        assert_eq!(accounts(s), ["foo", "b-r"]);
    }

    #[test]
    fn scope_paths() {
        let r = Scope::repo("a/b");
        assert_eq!(r.api(), "repos/a/b");
        assert_eq!(r.service_part(), "a-b");
        assert!(r.valid());
        assert!(!Scope::repo("a/b/c").valid());
        assert!(!Scope::org("a b").valid());
        assert_eq!(Scope::org("o").api(), "orgs/o");
    }
}
