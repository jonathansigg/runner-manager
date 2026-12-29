//! Server mode from end to end with a fake `docker` and a fake `gh`: a waiting job builds the image of
//! its target's profile once, then runners start from it with the cache volume.
#![cfg(unix)]

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Keeps its images, volumes and containers in files under $S; every call goes into $S/calls.
const DOCKER: &str = r#"#!/bin/bash
cd "$S" || exit 1
printf '%s' "$*" | tr '\n' ' ' >> calls; echo >> calls
last="${@: -1}"
case "$*" in
  "ps "*) cat containers ;;
  "image ls "*) cat images ;;
  "image inspect --format {{.Config.User}} "*) [ -e pulled ] || { echo "No such image" >&2; exit 1; }; echo runner ;;
  "image inspect --format {{.Id}} "*) grep -q "^$last|" images && echo "sha256:1" ;;
  "image rm "*) grep -v "^$last|" images > i; mv i images ;;
  "pull ghcr.io/"*) [ -e prebuilt ] || { echo "denied" >&2; exit 1; }; echo "Pulling $last" ;;
  "pull "*) echo "Pulling $last"; touch pulled ;;
  "tag "*) echo "$last|2026-12-29 10:00:00 +0000 UTC" >> images ;;
  "build "*)
    cat > dockerfile
    echo "Step 1/3 : FROM x"
    echo "with GH_TOKEN=ghp_abcdefghijklmnop0123456789" >&2
    [ -e broken ] && { echo "E: Unable to locate package nope" >&2; exit 100; }
    sleep 1
    grep -q "^$3|" images || echo "$3|2026-12-29 10:00:00 +0000 UTC" >> images ;;
  "volume create "*) touch "vol/$last"; echo "$last" ;;
  "volume inspect "*) [ -e "vol/$last" ] ;;
  "volume rm "*) rm "vol/$last" ;;
  "volume ls "*) for v in vol/*; do [ -e "$v" ] && echo "${v#vol/}|O/App"; done; true ;;
  "run -d "*)
    [ -n "$RUNNER_TOKEN" ] || exit 1
    [[ "$*" =~ runner-manager.profile=([^ ]+) ]] && profile="${BASH_REMATCH[1]}"
    [[ "$*" =~ runner-manager.setup=([^ ]+) ]] && setup="${BASH_REMATCH[1]}"
    [[ "$*" =~ runner-manager.slot=([^ ]+) ]] && slot="${BASH_REMATCH[1]}"
    echo "$4|running|O/App|2026-12-29 10:00:00 +0000 UTC|Up 1 second|$profile|$setup|$slot" >> containers ;;
  "run --rm --pull never "*) printf '%s\t/c/0\n' "$(cat size)" ;;
  "run --rm "*) echo 100 ;;
  "rm -f "*) grep -v "^$last|" containers > c; mv c containers ;;
esac
"#;

const GH: &str = r#"#!/bin/bash
case "$*" in
  *"/actions/runs?status=queued"*) if [ -e "$S/no-jobs" ]; then echo '{"workflow_runs":[]}'; else echo '{"workflow_runs":[{"id":1,"created_at":"2026-12-29T10:00:00Z"}]}'; fi ;;
  *"/runs/1/jobs"*) echo '{"jobs":[{"name":"build","status":"queued","html_url":"https://github.com/O/App/1","labels":['"$(cat "$S/labels" 2>/dev/null || echo '"self-hosted"')"']}]}' ;;
  *"/actions/runs?status=in_progress"*) echo '{"workflow_runs":[]}' ;;
  *"registration-token"*) echo '{"token":"SECRETREGISTRATION"}' ;;
  *"/actions/runners?"*) cat "$S/runners" 2>/dev/null || echo '{"runners":[]}' ;;
  *DELETE*"/actions/runners/"*) echo "gh $*" >> "$S/calls" ;;
  "api -X GET search/code "*) printf '%s\n' "$*" > "$S/search"
    [ -e "$S/limit" ] && { echo "HTTP 429 with ghp_abcdefghijklmnop0123456789" >&2; exit 1; }
    echo '{"items":[{"path":"ci/runner-manager-profile.json","repository":{"full_name":"some/one","description":"<b>x</b>"}}]}' ;;
  "api -X GET repos/some/one/contents/ci/runner-manager-profile.json "*)
    echo "{\"type\":\"file\",\"size\":$(stat -c %s "$S/shared"),\"encoding\":\"base64\",\"content\":\"$(base64 -w0 "$S/shared")\"}" ;;
  *"/contents/"*) echo "HTTP 404" >&2; exit 1 ;;
  *) echo '{}' ;;
esac
"#;

struct Server {
    dir: PathBuf,
    port: u16,
    child: Child,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn script(p: &Path, text: &str) {
    std::fs::write(p, text).unwrap();
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

impl Server {
    fn start(config: Value) -> Server {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let dir = std::env::temp_dir().join(format!("rm-e2e-{}-{port}", std::process::id()));
        for d in ["bin", "s/vol", "data"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        for f in ["calls", "containers", "images"] {
            std::fs::write(dir.join("s").join(f), "").unwrap();
        }
        std::fs::write(dir.join("s/size"), "1024").unwrap();
        std::fs::write(dir.join("data/autoscale.json"), config.to_string()).unwrap();
        script(&dir.join("bin/docker"), DOCKER);
        script(&dir.join("bin/gh"), GH);
        let path = format!("{}:{}", dir.join("bin").display(), std::env::var("PATH").unwrap());
        let child = Command::new(env!("CARGO_BIN_EXE_runner-manager"))
            .arg("--serve")
            .env("PATH", path)
            .env("S", dir.join("s"))
            .env("RM_DATA", dir.join("data"))
            .env("RM_BIND", format!("127.0.0.1:{port}"))
            .env_remove("RM_PASSWORD")
            .env_remove("GH_TOKEN")
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let s = Server { dir, port, child };
        s.until("the server answers", || TcpStream::connect(("127.0.0.1", port)).is_ok());
        s
    }

    fn until(&self, what: &str, f: impl Fn() -> bool) {
        let t = Instant::now();
        while !f() {
            assert!(t.elapsed() < Duration::from_secs(30), "{what}\n{}", self.file("calls"));
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.join("s").join(name)).unwrap_or_default()
    }

    fn write(&self, name: &str, text: &str) {
        // at once: the server's calls never see half a file
        let (new, to) = (self.dir.join("new"), self.dir.join("s").join(name));
        std::fs::write(&new, text).unwrap();
        std::fs::rename(new, to).unwrap();
    }

    /// The docker calls that begin like this.
    fn calls(&self, start: &str) -> Vec<String> {
        self.file("calls").lines().filter(|l| l.starts_with(start)).map(String::from).collect()
    }

    fn http(&self, method: &str, path: &str, body: &str) -> (u16, Value) {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        write!(s, "{method} {path} HTTP/1.1\r\nX-Requested-With: runner-manager\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        let mut text = String::new();
        s.read_to_string(&mut text).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        (head.split(' ').nth(1).unwrap().parse().unwrap(), serde_json::from_str(body).unwrap())
    }

    fn post(&self, path: &str, body: Value) -> (u16, Value) {
        self.http("POST", path, &body.to_string())
    }

    fn state(&self) -> Value {
        self.http("GET", "/api/state", "").1
    }
}

fn config(profile: &str) -> Value {
    json!({
        "scopes": [{ "kind": "repo", "path": "O/App" }],
        "scope_settings": { "O/App": { "profile": profile, "cache_max_gb": 1 } },
        "profiles": { "mine": { "label": "Mine", "apt": ["nope"], "env": { "PIP_CACHE_DIR": "/mine" } } },
    })
}

#[test]
fn builds_the_profile_once_then_starts_runners_with_the_cache() {
    let s = Server::start(config("node"));
    let status = |s: &Server| s.state()["profiles"]["status"]["node"].clone();
    s.until("the build shows", || status(&s)["state"] == "building");
    // no runner before the image is there
    assert!(s.calls("run -d").is_empty());
    assert_eq!(s.state()["waiting"].as_array().unwrap().len(), 1);
    s.until("a runner starts", || !s.calls("run -d").is_empty());

    let st = status(&s);
    let image = st["image"].as_str().unwrap().to_string();
    assert_eq!((st["state"].as_str(), st["error"].as_str()), (Some("ready"), Some("")));
    assert!(st["built_at"].is_u64());
    let log = st["log"].as_str().unwrap();
    assert!(log.contains("Pulling myoung34/github-runner:latest") && log.contains("Step 1/3"), "{log}");
    assert!(log.contains("GH_TOKEN=***") && !log.contains("ghp_"), "{log}");
    assert_eq!(s.calls("build"), [format!("build -t {image} -")]);
    // CI has no ready image of this recipe: only then it is built here
    let ready = image.replace("rm-profile-", "ghcr.io/jonathansigg/runner-manager-profile-");
    if cfg!(target_arch = "x86_64") {
        assert_eq!(s.calls("pull")[0], format!("pull {ready}"));
    }
    let d = s.file("dockerfile");
    assert!(d.starts_with("FROM myoung34/github-runner:latest\nUSER root\n") && d.ends_with("USER runner\n"), "{d}");
    assert!(d.contains("deb.nodesource.com") && d.contains("npm -v && pnpm -v"));

    let run = s.calls("run -d").remove(0);
    assert!(run.ends_with(&format!(" {image}")), "{run}");
    for part in [
        "--label runner-manager.profile=node ",
        "-v rm-cache-o.app:/cache ",
        "-e npm_config_cache=/cache/npm ",
        "-e npm_config_store_dir=/cache/pnpm-store ",
        "-e CARGO_HOME=/cache/cargo ",
        "-e RUNNER_TOOL_CACHE=/cache/toolcache ",
        "-e NX_CACHE_DIRECTORY=/cache/nx/1/cache ",
        "-e NX_WORKSPACE_DATA_DIRECTORY=/cache/nx/1/data ",
        "-e RUNNER_TOKEN ",
    ] {
        assert!(run.contains(part), "{part}: {run}");
    }
    assert!(!run.contains("CARGO_TARGET_DIR") && !run.contains("docker.sock") && !run.contains("SECRET"));
    // the volume was made writable before
    let calls = s.file("calls");
    let at = |p: &str| calls.find(p).unwrap_or_else(|| panic!("{p}\n{calls}"));
    assert!(at("volume create") < at("chmod 0777") && at("chmod 0777") < at("run -d"));

    s.until("the runner shows", || !s.state()["runners"].as_array().unwrap().is_empty());
    let st = s.state();
    assert_eq!(st["runners"][0]["profile"], "node");
    let c = &st["caches"][0];
    assert_eq!((&c["scope"], &c["volume"], &c["limit_mb"], &c["in_use"]), (&json!("O/App"), &json!("rm-cache-o.app"), &json!(1024), &json!(true)));
    assert!(c["last_used"].is_u64());

    // a running runner protects its cache
    for scope in ["O/App", "*"] {
        let (code, e) = s.post("/api/cache/clear", json!({ "scope": scope }));
        assert!(code == 400 && e["error"].as_str().unwrap().contains("O/App"), "{e}");
    }
    s.write("size", "3145728");
    s.post("/api/cache/clean", json!({}));
    s.until("the size is known", || s.state()["caches"][0]["size_mb"] == 3072.0);
    assert!(s.calls("volume rm").is_empty() && !s.file("calls").contains("ls -Atr"));

    // the runner is gone and the next job comes: the same image and volume
    s.write("no-jobs", "");
    s.write("containers", "");
    s.post("/api/refresh", json!({}));
    s.until("the runner is gone", || s.state()["runners"].as_array().unwrap().is_empty());
    s.post("/api/cache/clean", json!({}));
    s.until("the cache is cleaned", || s.state()["caches"][0]["size_mb"] == 0.0);
    let h = s.http("GET", "/api/history?result=cache_cleaned", "").1;
    assert_eq!((&h["total"], &h["items"][0]["kind"], &h["items"][0]["scope"]), (&json!(1), &json!("cache"), &json!("O/App")));
    std::fs::remove_file(s.dir.join("s/no-jobs")).unwrap();
    s.post("/api/refresh", json!({}));
    s.until("a second runner", || s.calls("run -d").len() == 2);
    assert_eq!((s.calls("build").len(), s.calls("volume create").len()), (1, 1));

    // the button builds again, from the newest base, and removes nothing that is needed
    assert_eq!(s.post("/api/profile/build", json!({ "id": "node" })).0, 200);
    s.until("a forced build", || s.calls("build").len() == 2 && status(&s)["state"] == "ready");
    assert_eq!(s.calls("build")[1], format!("build -t {image} --no-cache -"));
    assert_eq!(s.file("images").lines().count(), 1);

    s.write("containers", "");
    s.write("no-jobs", "");
    assert_eq!(s.post("/api/cache/clear", json!({ "scope": "O/App" })), (200, json!({ "ok": true })));
    assert_eq!(s.state()["caches"], json!([]));
    assert_eq!(s.calls("volume rm"), ["volume rm rm-cache-o.app"]);
}

#[test]
fn a_failed_build_is_shown_and_starts_nothing() {
    let s = Server::start(config("mine"));
    s.write("broken", "");
    let status = |s: &Server| s.state()["profiles"]["status"]["mine"].clone();
    s.until("the build fails", || status(&s)["state"] == "error");
    assert_eq!(status(&s)["error"], "E: Unable to locate package nope");
    s.until("the target shows it", || s.state()["errors"]["O/App"].as_str().is_some_and(|e| e.contains("Unable to locate")));
    // not again right away
    let looks = s.calls("ps ").len();
    s.post("/api/refresh", json!({}));
    s.until("another look", || s.calls("ps ").len() > looks + 1 || { s.post("/api/refresh", json!({})); false });
    assert_eq!((s.calls("build").len(), s.calls("run -d").len()), (1, 0));
    assert_eq!(s.state()["waiting"].as_array().unwrap().len(), 1);
    // by hand at once
    std::fs::remove_file(s.dir.join("s/broken")).unwrap();
    s.post("/api/profile/build", json!({ "id": "mine" }));
    s.until("a runner starts", || !s.calls("run -d").is_empty());
    let run = s.calls("run -d").remove(0);
    assert!(run.contains(" -e npm_config_cache=/cache/npm") && !run.contains("PIP_CACHE_DIR"), "{run}");
    // a changed recipe is a new image; the old one goes
    let old = status(&s)["image"].clone();
    let mut c = config("mine");
    c["profiles"]["mine"]["apt"] = json!(["jq"]);
    assert_eq!(s.post("/api/config", c).0, 200);
    assert_eq!(status(&s)["state"], "none");
    s.write("containers", "");
    s.post("/api/refresh", json!({}));
    s.until("the new image is ready", || status(&s)["state"] == "ready");
    assert_ne!(status(&s)["image"], old);
    s.until("the old image is removed", || s.calls("image rm") == [format!("image rm {}", old.as_str().unwrap())]);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn takes_the_ready_image_of_a_preset() {
    let s = Server::start(json!({}));
    s.write("prebuilt", "");
    assert_eq!(s.post("/api/config", config("go")).0, 200);
    s.until("a runner starts", || !s.calls("run -d").is_empty());
    let image = s.state()["profiles"]["status"]["go"]["image"].as_str().unwrap().to_string();
    let ready = image.replace("rm-profile-", "ghcr.io/jonathansigg/runner-manager-profile-");
    assert_eq!((s.calls("pull"), s.calls("tag")), (vec![format!("pull {ready}")], vec![format!("tag {ready} {image}")]));
    assert_eq!(s.calls("image rm"), [format!("image rm {ready}")]);
    assert!(s.calls("build").is_empty() && s.calls("run -d")[0].ends_with(&image));
    // the button still builds here, from the newest base
    s.post("/api/profile/build", json!({ "id": "go" }));
    s.until("a build", || s.calls("build").iter().any(|b| b.ends_with("--no-cache -")));
}

#[test]
fn an_imported_profile_is_shown_first_and_built_by_hand_only() {
    let s = Server::start(config("base"));
    const SHARED: &str = r#"{"name":"Zig","setup":["echo <script>"],"verify":"zig version"}"#;
    let place = "repo=some/one&path=ci/runner-manager-profile.json";
    s.write("shared", SHARED);

    let (code, r) = s.http("GET", "/api/profiles/search?q=bun+%27%3B%20x", "");
    assert_eq!((code, &r["error"], r["results"].as_array().unwrap().len()), (200, &json!(""), 1), "{r}");
    assert_eq!((&r["results"][0]["repo"], &r["results"][0]["from"]), (&json!("some/one"), &json!("github")));
    assert!(s.file("search").contains("-f q=filename:runner-manager-profile.json bun '; x -f"), "{}", s.file("search"));
    // the curated list is there even when GitHub's search is not
    s.write("limit", "");
    let r = s.http("GET", "/api/profiles/search?q=bun", "").1;
    assert_eq!((&r["results"][0]["name"], &r["results"][0]["from"]), (&json!("Bun"), &json!("index")));
    assert!(r["error"].as_str().unwrap().contains("429") && !r["error"].as_str().unwrap().contains("ghp_"), "{r}");

    let (code, v) = s.http("GET", &format!("/api/profiles/preview?{place}"), "");
    assert_eq!((code, v["content"].as_str(), v["profile"]["setup"].as_str()), (200, Some(SHARED), Some("echo <script>")), "{v}");
    assert!(v["dockerfile"].as_str().unwrap().contains("zig version"));
    assert_eq!(s.state()["config"]["profiles"].as_object().unwrap().len(), 1);
    let import = |sha: &Value| s.post("/api/profiles/import", json!({ "repo": "some/one", "path": "ci/runner-manager-profile.json", "sha256": sha }));

    // changed since: refused
    s.write("shared", &SHARED.replace("echo", "evil"));
    let (code, e) = import(&v["sha256"]);
    assert!(code == 409 && e["error"].as_str().unwrap().contains("changed"), "{e}");
    assert_eq!(import(&Value::Null).0, 400);
    // too large or wrong: not even shown
    for bad in [format!("{SHARED}{}", " ".repeat(70_000)), "{}".into()] {
        s.write("shared", &bad);
        assert_eq!(s.http("GET", &format!("/api/profiles/preview?{place}"), "").0, 400);
        assert_eq!(import(&v["sha256"]).0, if bad.len() > 2 { 400 } else { 409 });
    }
    assert_eq!(s.state()["config"]["profiles"].as_object().unwrap().len(), 1);

    s.write("shared", SHARED);
    assert_eq!(import(&v["sha256"]), (200, json!({ "ok": true, "id": "zig" })));
    let mut c = s.state()["config"].clone();
    let source = &c["profiles"]["zig"]["source"];
    assert_eq!((&source["repo"], &source["path"], &source["sha256"]), (&json!("some/one"), &json!("ci/runner-manager-profile.json"), &v["sha256"]));

    // a waiting job of a target that uses it starts no build
    c["scope_settings"]["O/App"]["profile"] = json!("zig");
    assert_eq!(s.post("/api/config", c).0, 200);
    s.until("the target says why", || s.state()["errors"]["O/App"].as_str().is_some_and(|e| e.contains("Build now")));
    s.post("/api/refresh", json!({}));
    let looks = s.calls("ps ").len();
    s.until("another look", || s.calls("ps ").len() > looks + 1 || { s.post("/api/refresh", json!({})); false });
    assert!(s.calls("build").is_empty());
    // the button does, and from then on it is like any other
    assert_eq!(s.post("/api/profile/build", json!({ "id": "zig" })).0, 200);
    s.until("it is built", || s.state()["profiles"]["status"]["zig"]["state"] == "ready");
    assert!(s.file("dockerfile").contains("echo <script>"));
    assert_eq!(s.state()["config"]["profiles"]["zig"]["source"]["approved"], true);
}

#[test]
fn a_label_chooses_the_profile_and_old_runners_go() {
    let mut c = config("node");
    c["scope_settings"]["O/App"]["profiles"] = json!([{ "id": "both", "label": "web" }]);
    c["scope_settings"]["O/App"]["mount_docker_sock"] = json!(true);
    c["profiles"]["both"] = json!({ "includes": ["node", "go"] });
    let s = Server::start(json!({}));
    s.write("labels", r#""self-hosted","docker","web""#);
    // left from an earlier version: idle, with the image of that time
    let old = "gh-runner-old|running|O/App|2026-12-29 09:00:00 +0000 UTC|Up 1 hour|node|\n";
    // first GitHub's list: whoever sees the container also sees that it has a job
    s.write("runners", r#"{"runners":[{"id":7,"name":"gh-runner-old","status":"online","busy":true}]}"#);
    s.write("containers", old);
    assert_eq!(s.post("/api/config", c.clone()).0, 200);
    s.until("a runner starts", || !s.calls("run -d").is_empty());
    let run = s.calls("run -d").remove(0);
    assert!(run.contains("runner-manager.profile=both ") && run.contains("LABELS=docker,web ") && run.contains(" rm-profile-both:"), "{run}");
    let d = s.file("dockerfile");
    assert!(d.contains("deb.nodesource.com") && d.contains("go.dev"), "{d}");
    // only what a job asks for is built
    assert_eq!(s.calls("build").len(), 1);
    // it has a job: it stays until that is done
    assert!(s.file("containers").contains("gh-runner-old|") && s.calls("rm -f").is_empty());
    s.write("runners", r#"{"runners":[{"id":7,"name":"gh-runner-old","status":"online","busy":false}]}"#);
    s.post("/api/refresh", json!({}));
    s.until("the old one is removed", || s.calls("rm -f").iter().any(|l| l.ends_with("gh-runner-old")));
    let calls = s.file("calls");
    assert!(calls.find("actions/runners/7").unwrap() < calls.find("rm -f").unwrap(), "{calls}");
    // the other one has registered and waits, the ones to come are still starting
    let list = s.file("containers");
    let web = list.lines().find(|l| l.contains("|both|")).unwrap().split('|').next().unwrap();
    s.write("runners", &json!({ "runners": [{ "id": 8, "name": web, "status": "online", "busy": false }] }).to_string());

    // a job that asks for no profile gets the default, next to the other one
    s.write("labels", r#""self-hosted""#);
    s.post("/api/refresh", json!({}));
    s.until("a runner of the default", || s.calls("run -d").len() == 2);
    let run = s.calls("run -d").remove(1);
    // the first one still runs: another place in the cache
    assert!(run.contains(" NX_CACHE_DIRECTORY=/cache/nx/2/cache ") && s.calls("run -d")[0].contains("/cache/nx/1/cache "), "{run}");
    assert!(run.contains(" -v /var/run/docker.sock:/var/run/docker.sock --add-host host.docker.internal:host-gateway "), "{run}");
    assert!(run.contains("runner-manager.profile=node ") && run.contains("LABELS=docker,node "), "{run}");

    // one that asks for a profile this target does not have: nobody takes it, and the target says so
    s.write("labels", r#""self-hosted","rust""#);
    s.post("/api/refresh", json!({}));
    s.until("the target says why", || s.state()["errors"]["O/App"].as_str().is_some_and(|e| e.contains("rust")));
    assert_eq!((s.state()["waiting"].clone(), s.calls("run -d").len()), (json!([]), 2));
    // attached now: the same job is served
    c["scope_settings"]["O/App"]["profiles"] = json!([{ "id": "rust", "label": "rust" }]);
    assert_eq!(s.post("/api/config", c).0, 200);
    s.until("a runner for it", || s.calls("run -d").len() == 3);
    assert!(s.calls("run -d")[2].contains("LABELS=docker,rust "));
    // and the idle runner of the profile that was taken away is gone; the one of the default stays
    s.until("it is removed", || !s.file("containers").contains("|both|"));
    assert!(s.file("calls").contains("actions/runners/8") && s.file("containers").contains("|node|"));
}
