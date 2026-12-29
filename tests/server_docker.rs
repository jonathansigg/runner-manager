//! Server mode from end to end with a fake `docker` and a fake `gh`: a waiting job builds the image of
//! its target's profile once, then runners start from it with the cache volume.
#![cfg(unix)]

use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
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
  # the tunnel: its container is the file "tunnel", what it says is "tunnel-log"
  "container inspect "*" runner-manager-tunnel") cat tunnel 2>/dev/null || { echo "Error: No such container: $last" >&2; exit 1; } ;;
  "run -d --name runner-manager-tunnel "*)
    [[ "$*" =~ runner-manager.tunnel=([^ ]+) ]]
    n=$(grep -c "^run -d --name runner-manager-tunnel" calls)
    printf '%s' "$TUNNEL_TOKEN" > tunnel-token
    { echo "INF Requesting new quick Tunnel on trycloudflare.com... https://api.trycloudflare.com/tunnel"
      echo "INF |  https://quick-$n.trycloudflare.com   |"
      echo "INF token $TUNNEL_TOKEN"
      echo "INF Registered tunnel connection connIndex=0"; } > tunnel-log
    echo "id$n|true|tunnel|${BASH_REMATCH[1]}" > tunnel; echo "id$n" ;;
  "rm -f runner-manager-tunnel") rm tunnel ;;
  "logs --tail 1000 runner-manager-tunnel") cat tunnel-log >&2 ;;
  "pull cloudflare/"*) [ ! -e offline ] ;;
  "inspect --format {{.HostConfig.NetworkMode}} "*) echo bridge ;;
  "inspect --format {{with index "*) cat net-ip 2>/dev/null; true ;;
  "network inspect "*) [ -e net ] ;;
  "network create "*) touch net ;;
  "network connect "*) echo 127.0.0.2 > net-ip ;;
  "network disconnect "*) rm net-ip ;;
  "network rm "*) rm net ;;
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
    exec 9> lock; flock 9
    echo "$4|running|O/App|2026-12-29 10:00:00 +0000 UTC|Up 1 second|$profile|$setup|$slot" >> containers ;;
  "run --rm --pull never "*) printf '%s\t/c/0\n' "$(cat size)" ;;
  "run --rm "*) echo 100 ;;
  # the processes of a container: a job runs in the ones named in "workers"
  "top "*) [ -e no-top ] && exit 1
    echo "PID COMMAND"; echo "10 ./bin/Runner.Listener run"
    grep -qsx "$2" workers && echo "11 /actions-runner/bin/Runner.Worker spawnclient 1 2"; true ;;
  "exec "*"/proc/"*) exit 1 ;;
  # the runner's own log files are in "pages"
  "exec "*) [ -d pages ] || exit 1; script="${5//\/actions-runner\/_diag\/pages/$S/pages}"; shift 5; sh -c "$script" "$@" ;;
  "rm "*)
    [ -e slow ] && sleep "$(cat slow)"
    [ -e stuck ] && { echo "Error: driver failed to remove root filesystem" >&2; exit 1; }
    [ "$2" = -f ] || ! grep -q "^$last|running" containers || { echo "Error: container is running" >&2; exit 1; }
    exec 9> lock; flock 9; grep -v "^$last|" containers > c; mv c containers ;;
esac
"#;

const GH: &str = r#"#!/bin/bash
case "$*" in
  # one webhook of ours at most: the file "hook"
  *"/hooks"*) echo "$2 $3 $4" >> "$S/hook-calls"
    [ -e "$S/no-admin" ] && { echo "gh: Not Found (HTTP 404)" >&2; exit 1; }
    case "$3" in
      GET) echo "[$(cat "$S/hook" 2>/dev/null)]" ;;
      DELETE) rm "$S/hook" ;;
      POST|PATCH) [[ "$4" == */pings ]] && exit 0
        body=$(cat); echo "{\"id\":55,\"last_response\":{\"code\":202,\"status\":\"active\"},${body:1}" | tee "$S/hook" ;;
    esac ;;
  *"/actions/runs?status=queued"*) if [ -e "$S/no-jobs" ]; then echo '{"workflow_runs":[]}'; elif [ -e "$S/runs" ]; then cat "$S/runs"; else echo '{"workflow_runs":[{"id":1,"created_at":"2026-12-29T10:00:00Z"}]}'; fi ;;
  *"/runs/1/jobs"*) echo jobs >> "$S/asked"; [ -e "$S/jobs" ] && { cat "$S/jobs"; exit; }; echo '{"jobs":[{"name":"build","status":"queued","html_url":"https://github.com/O/App/1","labels":['"$(cat "$S/labels" 2>/dev/null || echo '"self-hosted"')"']}]}' ;;
  *"/actions/jobs/"*"/logs"*) cat "$S/joblog" 2>/dev/null || { echo "gh: Not Found (HTTP 404)" >&2; exit 1; } ;;
  *"/actions/jobs/"*) cat "$S/jobinfo" 2>/dev/null || { echo "gh: Not Found (HTTP 404)" >&2; exit 1; } ;;
  *"/actions/runs?status=in_progress"*) [ -e "$S/progress" ] && echo '{"workflow_runs":[{"id":1}]}' || echo '{"workflow_runs":[]}' ;;
  "api -X GET repos/O/App -H "*) echo "{\"private\":$(cat "$S/private" 2>/dev/null || echo true)}" ;;
  "api -X GET user/repos?"*) echo '[{"full_name":"O/App","private":false,"permissions":{"admin":true}},{"full_name":"O/Own","private":true,"permissions":{"admin":true}},{"full_name":"O/Not","private":false,"permissions":{"admin":false}}]' ;;
  *"registration-token"*) [ -e "$S/no-token" ] && { echo "gh: API rate limit exceeded (HTTP 403)" >&2; exit 1; }; echo '{"token":"SECRETREGISTRATION"}' ;;
  *"/actions/runners?"*) [ -e "$S/no-runners" ] && { echo "gh: Server Error (HTTP 502)" >&2; exit 1; }; cat "$S/runners" 2>/dev/null || echo '{"runners":[]}' ;;
  # what GitHub answers: one line of "answers" per call
  *DELETE*"/actions/runners/"*) echo "gh $*" >> "$S/calls"
    code=$(head -n 1 "$S/answers" 2>/dev/null); [ -n "$code" ] && { sed -i 1d "$S/answers"; echo "gh: no (HTTP $code)" >&2; exit 1; }; true ;;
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
    hook_port: u16,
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
        Server::start_as("none", "127.0.0.1", config)
    }

    /// `container` is what the server takes for its own container.
    fn start_as(container: &str, bind: &str, config: Value) -> Server {
        let free = || TcpListener::bind("127.0.0.1:0").unwrap();
        let (one, two) = (free(), free());
        let (port, hook_port) = (one.local_addr().unwrap().port(), two.local_addr().unwrap().port());
        drop((one, two));
        let dir = std::env::temp_dir().join(format!("rm-e2e-{}-{port}", std::process::id()));
        for d in ["bin", "s/vol", "data", "work"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        for f in ["calls", "containers", "images"] {
            std::fs::write(dir.join("s").join(f), "").unwrap();
        }
        std::fs::write(dir.join("s/size"), "1024").unwrap();
        std::fs::write(dir.join("data/autoscale.json"), config.to_string()).unwrap();
        script(&dir.join("bin/docker"), DOCKER);
        script(&dir.join("bin/gh"), GH);
        let child = Server::process(&dir, container, bind, port, hook_port);
        let s = Server { dir, port, hook_port, child };
        s.until("the server answers", || TcpStream::connect(("127.0.0.1", port)).is_ok());
        s
    }

    fn process(dir: &Path, container: &str, bind: &str, port: u16, hook_port: u16) -> Child {
        let path = format!("{}:{}", dir.join("bin").display(), std::env::var("PATH").unwrap());
        Command::new(env!("CARGO_BIN_EXE_runner-manager"))
            .arg("--serve")
            .env("PATH", path)
            .env("S", dir.join("s"))
            .env("RM_DATA", dir.join("data"))
            .env("RM_BIND", format!("{bind}:{port}"))
            .env("RM_HOOK_PORT", hook_port.to_string())
            .env("RM_CONTAINER", container)
            .env("RM_HOST_WORK", dir.join("work"))
            .env_remove("RM_PASSWORD")
            .env_remove("GH_TOKEN")
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    /// As an update of the manager does it: the old one is gone, a new one starts with the same data.
    fn restart(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
        self.child = Server::process(&self.dir, "none", "127.0.0.1", self.port, self.hook_port);
        self.until("the server answers", || TcpStream::connect(("127.0.0.1", self.port)).is_ok());
    }

    /// Several looks at everything.
    fn looks(&self, n: usize) {
        let before = self.calls("ps ").len();
        self.until("more looks", || self.calls("ps ").len() >= before + 2 * n || { self.post("/api/refresh", json!({})); false });
    }

    fn events(&self) -> String {
        self.state()["events"].as_array().unwrap().iter().map(|e| e["msg"].as_str().unwrap().to_string() + "\n").collect()
    }

    /// What GitHub says about runners: (id, name, online, busy).
    fn runners(&self, list: &[(u64, &str, bool, bool)]) {
        let list: Vec<Value> = list.iter().map(|(id, n, on, busy)| json!({ "id": id, "name": n, "status": if *on { "online" } else { "offline" }, "busy": busy })).collect();
        self.write("runners", &json!({ "total_count": list.len(), "runners": list }).to_string());
    }

    fn state_of(&self, name: &str) -> String {
        let s = self.state();
        s["runners"].as_array().unwrap().iter().find(|r| r["name"] == name).map_or(String::new(), |r| r["state"].as_str().unwrap().into())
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

    /// What GitHub sends: the status of the answer.
    fn deliver(&self, host: &str, event: &str, secret: &str, body: &Value) -> u16 {
        let body = body.to_string();
        let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        m.update(body.as_bytes());
        let sign: String = m.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect();
        let mut s = TcpStream::connect((host, self.hook_port)).unwrap();
        write!(s, "POST /hook?rm=1 HTTP/1.1\r\nX-GitHub-Event: {event}\r\nX-Hub-Signature-256: sha256={sign}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        let mut text = String::new();
        s.read_to_string(&mut text).unwrap();
        text.split(' ').nth(1).unwrap().parse().unwrap()
    }

    fn webhook(&self) -> Value {
        self.state()["webhook"].clone()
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
    assert!(!run.contains("CARGO_TARGET_DIR") && !run.contains("docker.sock") && !run.contains("--network") && !run.contains("RUNNER_WORKDIR") && !run.contains("SECRET"));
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
    // not in the moment GitHub calls it idle either: it may be about to end
    s.write("runners", r#"{"runners":[{"id":7,"name":"gh-runner-old","status":"online","busy":false}]}"#);
    s.looks(2);
    assert!(s.calls("rm -f").is_empty());
    // another one that has had none
    s.write("runners", r#"{"runners":[{"id":7,"name":"gh-runner-old","status":"online","busy":false},{"id":9,"name":"gh-runner-older","status":"online","busy":false}]}"#);
    s.write("containers", &s.file("containers").replace("gh-runner-old|", "gh-runner-older|"));
    s.post("/api/refresh", json!({}));
    s.until("the old one is removed", || s.calls("rm -f").iter().any(|l| l.ends_with("gh-runner-older")));
    let calls = s.file("calls");
    assert!(calls.find("actions/runners/9").unwrap() < calls.find("rm -f").unwrap(), "{calls}");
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
    assert!(run.contains(" -v /var/run/docker.sock:/var/run/docker.sock --network host --add-host host.docker.internal:host-gateway "), "{run}");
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

fn job_event(action: &str) -> Value {
    json!({
        "action": action,
        "repository": { "full_name": "O/App" },
        "workflow_job": { "id": 9, "status": action, "name": "build", "html_url": "https://github.com/O/App/9", "labels": ["self-hosted"], "created_at": "2026-12-29T10:00:00Z" },
    })
}

#[test]
fn a_webhook_through_a_quick_tunnel_starts_a_runner_at_once() {
    let s = Server::start(json!({}));
    s.write("no-jobs", "");
    let mut c = config("base");
    assert_eq!(s.post("/api/config", c.clone()).0, 200);
    let w = s.webhook();
    assert_eq!((&w["state"], &w["has_token"], &w["mode"]), (&json!("off"), &json!(false), &json!("quick")));
    assert!(TcpStream::connect(("127.0.0.1", s.hook_port)).is_err());

    assert_eq!(s.post("/api/webhook/setup", json!({})).0, 200);
    s.until("the webhook is there", || s.webhook()["targets"][0]["ok"] == true);
    let w = s.webhook();
    assert_eq!((&w["state"], &w["url"], &w["error"]), (&json!("ready"), &json!("https://quick-1.trycloudflare.com"), &json!("")), "{w}");
    assert_eq!(s.file("hook-calls").lines().collect::<Vec<_>>(), ["-X GET repos/O/App/hooks?per_page=100", "-X POST repos/O/App/hooks"]);
    let run = s.calls("run -d --name runner-manager-tunnel").remove(0);
    assert!(run.contains(" --network host ") && run.ends_with(&format!(" cloudflare/cloudflared:latest tunnel --no-autoupdate --url http://127.0.0.1:{}", s.hook_port)), "{run}");

    // the secret is in its file and at GitHub, nowhere else
    let file = s.dir.join("data/webhook.json");
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let secret = saved["secret"].as_str().unwrap().to_string();
    assert_eq!((secret.len(), std::fs::metadata(&file).unwrap().permissions().mode() & 0o777), (64, 0o600));
    let hook: Value = serde_json::from_str(&s.file("hook")).unwrap();
    assert_eq!((hook["config"]["secret"].as_str(), &hook["events"]), (Some(secret.as_str()), &json!(["workflow_job"])));
    assert_eq!(hook["config"]["url"], format!("https://quick-1.trycloudflare.com/hook?rm={}", saved["id"].as_str().unwrap()));
    assert!(!s.state().to_string().contains(&secret) && !s.file("calls").contains(&secret));

    // a page from before that saves its settings does not switch it off
    c["max_runners"] = json!(2);
    assert_eq!(s.post("/api/config", c.clone()).0, 200);
    assert_eq!(s.state()["config"]["webhook"]["enabled"], true);

    // only what GitHub signed counts
    let runners = || s.calls("run -d").iter().filter(|l| l.contains("runner-manager=1")).count();
    assert_eq!(s.deliver("127.0.0.1", "workflow_job", "wrong", &job_event("queued")), 401);
    assert_eq!(s.deliver("127.0.0.1", "ping", &secret, &json!({ "zen": "x" })), 202);
    assert_eq!((runners(), s.state()["waiting"].clone()), (0, json!([])));
    assert_eq!(s.deliver("127.0.0.1", "workflow_job", &secret, &job_event("queued")), 202);
    let t = Instant::now();
    s.until("a runner starts", || runners() == 1);
    // the regular look comes every 30 seconds
    assert!(t.elapsed() < Duration::from_secs(10));
    let e = s.webhook()["events"].clone();
    assert_eq!((&e["count"], &e["refused"], &e["last_event"]), (&json!(2), &json!(1), &json!("workflow_job queued")), "{e}");
    // it has it: the job does not wait any more, and no second runner starts
    assert_eq!(s.deliver("127.0.0.1", "workflow_job", &secret, &job_event("in_progress")), 202);
    assert_eq!(s.deliver("127.0.0.1", "workflow_job", &secret, &job_event("completed")), 202);
    s.write("containers", "");
    s.post("/api/refresh", json!({}));
    s.until("no runner", || s.state()["runners"].as_array().unwrap().is_empty());
    assert_eq!((runners(), s.state()["waiting"].clone()), (1, json!([])));

    // the tunnel is gone: a new one, and GitHub learns its address
    std::fs::remove_file(s.dir.join("s/tunnel")).unwrap();
    s.post("/api/webhook/check", json!({}));
    s.until("the new address", || s.file("hook").contains("https://quick-2.trycloudflare.com/hook?rm="));
    assert!(s.file("hook-calls").contains("-X PATCH repos/O/App/hooks/55"));

    // without the rights the target says so, and the rest goes on
    s.write("no-admin", "");
    s.post("/api/webhook/check", json!({}));
    s.until("the target says why", || s.webhook()["targets"][0]["error"].as_str().is_some_and(|e| e.contains("Admin")));
    assert_eq!(s.webhook()["state"], "ready");
    std::fs::remove_file(s.dir.join("s/no-admin")).unwrap();

    assert_eq!(s.post("/api/webhook/stop", json!({})).0, 200);
    s.until("all is gone", || s.webhook()["state"] == "off");
    assert!(!s.dir.join("s/hook").exists() && !s.dir.join("s/tunnel").exists() && !file.exists());
    s.until("the port is closed", || TcpStream::connect(("127.0.0.1", s.hook_port)).is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn a_named_tunnel_reaches_the_webhook_only() {
    let s = Server::start_as("me", "0.0.0.0", json!({}));
    s.write("no-jobs", "");
    assert_eq!(s.post("/api/config", config("base")).0, 200);
    let token = format!("eyJ{}", "aB3x".repeat(20));
    for bad in [json!({ "token": token }), json!({ "public_url": "hooks.example.com" }), json!({ "token": "x", "public_url": "hooks.example.com" }), json!({ "token": token, "public_url": "http://x/y" })] {
        assert_eq!(s.post("/api/webhook/setup", bad).0, 400);
    }
    assert_eq!(s.webhook()["state"], "off");
    let (code, _) = s.post("/api/webhook/setup", json!({ "token": format!("docker run cloudflare/cloudflared:latest tunnel run --token {token}"), "public_url": "hooks.example.com" }));
    assert_eq!(code, 200);
    s.until("the webhook is there", || s.webhook()["targets"][0]["ok"] == true);
    let w = s.webhook();
    let service = format!("http://runner-manager-hook:{}", s.hook_port);
    assert_eq!((&w["mode"], &w["url"], &w["service"], &w["has_token"]), (&json!("named"), &json!("https://hooks.example.com"), &json!(service), &json!(true)));
    assert!(s.file("hook").contains("https://hooks.example.com/hook?rm="));

    // the token goes from its file into the container's environment, nowhere else
    assert_eq!(s.file("tunnel-token"), token);
    assert_eq!(std::fs::metadata(s.dir.join("data/tunnel-token")).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(!s.file("calls").contains(&token) && !s.state().to_string().contains(&token));
    assert!(!std::fs::read_to_string(s.dir.join("data/autoscale.json")).unwrap().contains(&token));
    let run = s.calls("run -d --name runner-manager-tunnel").remove(0);
    assert!(run.contains(" --network zz-runner-manager-tunnel ") && run.ends_with(" -e TUNNEL_TOKEN cloudflare/cloudflared:latest tunnel --no-autoupdate run"), "{run}");
    assert_eq!(s.calls("network connect"), ["network connect --alias runner-manager-hook zz-runner-manager-tunnel me"]);

    // in the tunnel's network: the webhook answers, the web UI does not
    let ask = |port: u16, path: &str| {
        let mut c = TcpStream::connect(("127.0.0.2", port)).unwrap();
        let _ = write!(c, "GET {path} HTTP/1.1\r\n\r\n");
        let mut t = String::new();
        let _ = c.read_to_string(&mut t);
        t.split(' ').nth(1).map(String::from)
    };
    assert_eq!((ask(s.port, "/api/state"), ask(s.port, "/")), (None, None));
    assert_eq!((ask(s.hook_port, "/api/state"), ask(s.hook_port, "/hook")), (Some("404".into()), Some("404".into())));
    // and the webhook's port is open there only
    assert!(TcpStream::connect(("127.0.0.1", s.hook_port)).is_err());
    let secret = serde_json::from_str::<Value>(&std::fs::read_to_string(s.dir.join("data/webhook.json")).unwrap()).unwrap()["secret"].as_str().unwrap().to_string();
    assert_eq!(s.deliver("127.0.0.2", "ping", &secret, &json!({})), 202);

    s.post("/api/webhook/stop", json!({}));
    s.until("all is gone", || s.webhook()["state"] == "off");
    assert!(!s.dir.join("s/net").exists() && !s.dir.join("data/tunnel-token").exists());
    assert_eq!(s.calls("network disconnect"), ["network disconnect zz-runner-manager-tunnel me"]);
    // from now on this address is one like any other
    assert_eq!(ask(s.port, "/"), Some("200".into()));
}

/// `runs-on: self-hosted` and nothing else, a default profile with Docker, access to the host's Docker, and more
/// jobs than places.
#[test]
fn plain_self_hosted_jobs_get_runners_with_docker() {
    let mut c = config("node-docker");
    c["scope_settings"]["O/App"]["mount_docker_sock"] = json!(true);
    c["max_runners"] = json!(3);
    let s = Server::start(json!({}));
    s.write("prebuilt", "");
    let jobs: Vec<Value> = (1..=8).map(|n| json!({ "name": format!("job {n}"), "status": "queued", "html_url": format!("https://github.com/O/App/{n}"), "labels": ["self-hosted"], "created_at": "2026-12-29T10:00:00Z" })).collect();
    s.write("jobs", &json!({ "jobs": jobs }).to_string());
    s.write("runs", r#"{"workflow_runs":[{"id":1,"updated_at":"2026-12-29T10:00:00Z"}]}"#);
    s.write("no-token", "");
    // left behind by a runner that is gone, and something else
    for d in ["rm-o-app-gone/App/App", "mine"] {
        std::fs::create_dir_all(s.dir.join("work").join(d)).unwrap();
    }
    assert_eq!(s.post("/api/config", c).0, 200);
    // no start without a word
    s.until("the target says why", || s.state()["errors"]["O/App"].as_str().is_some_and(|e| e.contains("does not start") && e.contains("rate limit")));
    std::fs::remove_file(s.dir.join("s/no-token")).unwrap();
    s.post("/api/refresh", json!({}));
    s.until("all places are taken", || s.calls("run -d").len() >= 3 && s.state()["runners"].as_array().unwrap().len() == 3);
    let st = s.state();
    assert_eq!((st["errors"].clone(), st["work_error"].clone(), st["waiting"].as_array().unwrap().len()), (json!({}), json!(""), 5), "{st}");

    // each in the host's network, with a folder of its own that has the same path there
    let work = s.dir.join("work");
    let runs: Vec<String> = s.calls("run -d").into_iter().rev().take(3).collect();
    for run in &runs {
        let name = run.split(' ').nth(3).unwrap();
        let dir = format!("{}/{name}", work.display());
        assert!(run.contains(" --network host ") && run.contains(&format!(" -v {dir}:{dir} ")) && run.contains(&format!(" RUNNER_WORKDIR={dir} ")), "{run}");
        assert!(run.contains("runner-manager.profile=node-docker ") && run.contains("LABELS=docker,node-docker "), "{run}");
        assert!(work.join(name).is_dir());
    }
    s.until("the old folder goes", || !work.join("rm-o-app-gone").exists());
    assert!(work.join("mine").exists());

    // the jobs of a run that has not changed are not asked for again
    let looks = s.calls("ps ").len();
    let asked = s.file("asked").lines().count();
    s.post("/api/refresh", json!({}));
    s.until("two more looks", || s.calls("ps ").len() > looks + 2 || { s.post("/api/refresh", json!({})); false });
    assert_eq!((s.file("asked").lines().count(), s.calls("run -d").len()), (asked, 3));

    // the runners are gone, and their folders with them
    s.write("no-jobs", "");
    s.write("containers", "");
    s.post("/api/refresh", json!({}));
    s.until("the folders go", || std::fs::read_dir(&work).unwrap().count() == 1);
}

const OLD: &str = "running|O/App|2026-12-29 09:00:00 +0000 UTC|Up 1 hour|node|\n";

/// Runners of old settings, which would go at once if they were idle, and everything that must stop that.
#[test]
fn a_runner_that_may_have_a_job_is_never_removed() {
    let mut s = Server::start(json!({}));
    s.write("no-jobs", "");
    // GitHub calls both idle, but in one a job runs
    s.runners(&[(1, "rm-works", true, false), (2, "rm-blind", true, false)]);
    s.write("workers", "rm-works\n");
    s.write("containers", &format!("rm-works|{OLD}"));
    assert_eq!(s.post("/api/config", config("node")).0, 200);
    s.until("it is shown at work", || s.state_of("rm-works") == "busy");
    s.looks(3);
    // the manager is updated while the job runs: its container is taken over with it
    s.restart();
    s.until("it is shown at work", || s.state_of("rm-works") == "busy");
    s.looks(3);
    // GitHub does not list it, or does not answer
    s.runners(&[(2, "rm-blind", true, false)]);
    s.looks(2);
    s.write("no-runners", "");
    s.looks(2);
    // its processes cannot be seen
    s.write("no-top", "");
    s.write("containers", &format!("rm-works|{OLD}rm-blind|{OLD}"));
    std::fs::remove_file(s.dir.join("s/no-runners")).unwrap();
    s.looks(3);
    assert!(s.calls("rm ").is_empty() && s.calls("gh ").is_empty() && s.calls("stop").is_empty() && s.calls("kill").is_empty(), "{}", s.file("calls"));
    // no cleaning up changes that
    assert_eq!(s.post("/api/cleanup", json!({})).1["removed"]["containers"], 0);
    assert!(s.calls("rm ").is_empty());
}

#[test]
fn a_runner_leaves_when_github_lets_it_go() {
    let s = Server::start(json!({}));
    s.write("no-jobs", "");
    let list = [(1, "rm-gone", true, false), (2, "rm-taken", true, false)];
    // 404: GitHub has removed it itself
    s.runners(&list[..1]);
    s.write("answers", "404\n");
    s.write("containers", &format!("rm-gone|{OLD}"));
    assert_eq!(s.post("/api/config", config("node")).0, 200);
    s.until("404 is a success", || s.file("containers").is_empty());
    s.until("the event", || s.events().contains("rm-gone: entfernt in "));
    let e = s.events();
    assert!(e.contains("settings changed") && e.contains("no job process") && e.contains("last busy: nie"), "{e}");
    s.until("it is gone", || s.state()["runners"] == json!([]));
    let h = s.http("GET", "/api/history", "").1;
    assert!(h["items"][0]["detail"].as_str().unwrap().contains("settings changed"), "{h}");

    // it has just got a job: it stays, and is asked again later
    s.runners(&list[1..]);
    s.write("answers", "422\n");
    s.write("containers", &format!("rm-taken|{OLD}"));
    s.post("/api/refresh", json!({}));
    s.until("why it stays", || s.events().contains("rm-taken: bleibt / kept: "));
    assert!(s.file("containers").contains("rm-taken") && s.calls("rm -f").len() == 1, "{}", s.events());
    s.until("it is shown as it is", || s.state_of("rm-taken") == "idle");
    s.looks(2);
    assert_eq!(s.calls("gh ").len(), 2);
    s.until("the next try", || { s.post("/api/refresh", json!({})); s.file("containers").is_empty() });
}

#[test]
fn a_slow_removal_by_hand_holds_up_nothing() {
    let s = Server::start(json!({}));
    s.write("no-jobs", "");
    s.runners(&[(1, "rm-a", true, true), (2, "rm-b", true, true)]);
    s.write("workers", "rm-a\nrm-b\n");
    s.write("containers", &format!("rm-a|{OLD}rm-b|{OLD}"));
    s.write("slow", "4");
    // the job is lost with its container: GitHub keeps the runner until it notices
    s.write("answers", "422\n");
    assert_eq!(s.post("/api/config", config("node")).0, 200);
    s.until("both are there", || s.state_of("rm-a") == "busy" && s.state_of("rm-b") == "busy");
    let t = Instant::now();
    assert_eq!(s.post("/api/stop", json!({ "name": "rm-a" })).0, 200);
    assert_eq!(s.post("/api/stop", json!({ "name": "rm-a" })).0, 200);
    assert_eq!(s.state_of("rm-a"), "removing");
    s.looks(2);
    assert!(t.elapsed() < Duration::from_secs(4) && s.state_of("rm-a") == "removing" && s.state_of("rm-b") == "busy");
    s.until("it is gone", || s.state_of("rm-a").is_empty());
    assert!(!s.file("containers").contains("rm-a|") && s.calls("rm ") == ["rm -f rm-a"]);
    let e = s.events();
    assert!(e.contains("rm-a: entfernt in 4 s") && e.contains("a job was still running"), "{e}");
    s.until("GitHub is asked again", || s.calls("gh ").len() == 2);
    assert_eq!(s.http("GET", "/api/history?result=manual", "").1["total"], 1);

    // docker cannot: after some tries it is shown as it is, and can be removed again
    s.write("slow", "0");
    s.write("stuck", "");
    assert_eq!(s.post("/api/stop", json!({ "name": "rm-b" })).0, 200);
    s.until("why it stays", || s.events().contains("rm-b: bleibt / kept: Error: driver failed"));
    s.post("/api/refresh", json!({}));
    s.until("it is shown as it is", || s.state_of("rm-b") == "busy");
    std::fs::remove_file(s.dir.join("s/stuck")).unwrap();
    assert_eq!(s.post("/api/stop", json!({ "name": "rm-b" })).0, 200);
    s.until("it is gone", || s.state_of("rm-b").is_empty() && s.file("containers").is_empty());
    assert_eq!(s.post("/api/stop", json!({ "name": "rm-b" })).0, 400);
}

#[test]
fn cleaning_up_takes_only_what_is_left_over() {
    let s = Server::start(json!({}));
    s.write("no-jobs", "");
    s.write("net", "");
    s.write("workers", "rm-o-app-00000b\n");
    let at = |state: &str, status: &str| format!("{state}|O/App|2020-01-01 09:00:00 +0000 UTC|{status}|node|\n");
    s.write("containers", &format!("rm-o-app-00000a|{}rm-o-app-00000b|{}rm-o-app-00000c|{}", at("exited", "Exited (0) 2 hours ago"), at("running", "Up 1 hour"), at("created", "Created")));
    s.runners(&[(1, "rm-o-app-00000a", false, false), (2, "rm-o-app-00000b", false, false), (4, "nas", false, false), (5, "rm-o-app-00000d", false, false)]);
    assert_eq!(s.post("/api/config", config("node")).0, 200);
    s.until("the running one is shown", || s.state_of("rm-o-app-00000b") == "busy");
    let (code, r) = s.post("/api/cleanup", json!({}));
    assert_eq!((code, &r["ok"], &r["removed"]["containers"], &r["removed"]["networks"]), (200, &json!(true), &json!(2), &json!(1)), "{r}");
    s.until("they are gone", || s.file("containers").lines().count() == 1);
    assert!(s.file("containers").contains("rm-o-app-00000b") && !s.dir.join("s/net").exists());
    s.until("the history knows it", || s.events().contains("rm-o-app-00000a: entfernt"));
    // its runner has no container any more; the others have one, another name, or are not known here
    assert_eq!(s.post("/api/cleanup", json!({})).1["removed"]["runners"], 1);
    let gh = s.calls("gh ");
    assert!(gh.len() == 1 && gh[0].contains("actions/runners/1 "), "{gh:?}");
    assert!(s.events().contains("rm-o-app-00000a: bei GitHub abgemeldet") && s.calls("volume rm").is_empty());
    assert_eq!(s.http("POST", "/api/cleanup", "{}").0, 200);
}

#[test]
fn a_public_target_is_known_as_one() {
    let see = |private: &str| {
        let s = Server::start(json!({}));
        s.write("no-jobs", "");
        s.write("private", private);
        // switched off: it is public all the same
        let mut c = config("base");
        c["scope_settings"]["O/App"]["enabled"] = json!(false);
        assert_eq!(s.post("/api/config", c).0, 200);
        s.until("it is known", || s.state()["visibility"]["O/App"].is_object());
        let r = s.http("GET", "/api/repos", "").1;
        assert_eq!((&r["repos"], &r["public"]), (&json!(["O/App", "O/Own"]), &json!(["O/App"])));
        s.state()["visibility"]["O/App"].clone()
    };
    assert_eq!(see("false"), json!({ "public": true, "repos": ["O/App"] }));
    assert_eq!(see("true"), json!({ "public": false, "repos": [] }));
}

/// The log of a job in steps: from the runner's own file while it runs, from GitHub at the end, and then kept.
#[test]
fn the_log_of_a_job_has_its_steps() {
    let s = Server::start(json!({}));
    s.write("no-jobs", "");
    s.write("progress", "");
    s.runners(&[(1, "rm-a", true, true)]);
    s.write("workers", "rm-a\n");
    let url = "https://github.com/O/App/actions/runs/1/job/9";
    s.write("jobs", &json!({ "jobs": [{ "id": 9, "name": "build", "status": "in_progress", "runner_name": "rm-a", "html_url": url, "labels": ["self-hosted"] }] }).to_string());
    let step = |n: u32, name: &str, status: &str, conclusion: Value, from: &str, to: Value| json!({ "number": n, "name": name, "status": status, "conclusion": conclusion, "started_at": from, "completed_at": to });
    let info = |status: &str, conclusion: Value, second: Value| {
        json!({ "id": 9, "name": "build", "workflow_name": "CI", "html_url": url, "status": status, "conclusion": conclusion, "started_at": "2026-12-29T10:00:00Z", "completed_at": null,
            "steps": [step(1, "Set up job", "completed", json!("success"), "2026-12-29T10:00:00Z", json!("2026-12-29T10:00:02Z")), second] })
        .to_string()
    };
    s.write("jobinfo", &info("in_progress", json!(null), step(2, "Run pnpm test", "in_progress", json!(null), "2026-12-29T10:00:02Z", json!(null))));
    std::fs::create_dir_all(s.dir.join("s/pages")).unwrap();
    let first = "2026-12-29T10:00:00.1000000Z Current runner version\n2026-12-29T10:00:02.1000000Z ##[group]Run pnpm test\n";
    s.write("pages/11111111-1111-1111-1111-111111111111_22222222-2222-2222-2222-222222222222_1.log", first);
    s.write("containers", &format!("rm-a|{OLD}"));
    assert_eq!(s.post("/api/config", config("node")).0, 200);
    s.until("its job is known", || s.state()["runners"][0]["job"]["name"] == "build");
    let get = |rev: u64, from: u64| s.http("GET", &format!("/api/joblog?name=rm-a&rev={rev}&from={from}"), "").1;
    let j = get(0, 0);
    assert_eq!((&j["job"]["workflow"], &j["source"], &j["done"], &j["running"]), (&json!("CI"), &json!("live"), &json!(false), &json!(true)), "{j}");
    let ranges = |j: &Value| j["steps"].as_array().unwrap().iter().map(|s| (s["from"].as_u64().unwrap(), s["to"].as_u64().unwrap())).collect::<Vec<_>>();
    assert_eq!((ranges(&j), &j["lines"][1]["k"], &j["steps"][1]["status"]), (vec![(0, 1), (1, 2)], &json!("group"), &json!("in_progress")), "{j}");
    // only what is new
    let more = "2026-12-29T10:00:03.0000000Z \u{1b}[31mred\u{1b}[0m\n2026-12-29T10:00:03.0500000Z ghp_abcdefghijklmnop0123456789\n2026-12-29T10:00:03.1000000Z ##[error]<b>no</b>\n";
    s.write("pages/11111111-1111-1111-1111-111111111111_22222222-2222-2222-2222-222222222222_1.log", &format!("{first}{more}"));
    let rev = j["rev"].as_u64().unwrap();
    s.until("the new lines", || get(rev, 2)["lines"].as_array().unwrap().len() == 3);
    let j = get(rev, 2);
    assert_eq!((&j["from"], &j["lines"][0]["s"][0], &j["lines"][2]["k"], &j["lines"][2]["s"][0][1]), (&json!(2), &json!(["f1", "red"]), &json!("error"), &json!("<b>no</b>")), "{j}");
    assert!(!j.to_string().contains("ghp_"), "{j}");

    // the job ends, its container with it: the whole log of GitHub is kept
    s.write("joblog", &format!("{first}{more}2026-12-29T10:00:04.0000000Z the end\n"));
    s.write("jobinfo", &info("completed", json!("failure"), step(2, "Run pnpm test", "completed", json!("failure"), "2026-12-29T10:00:02Z", json!("2026-12-29T10:00:04Z"))));
    s.write("runners", r#"{"runners":[]}"#);
    s.write("containers", "rm-a|exited|O/App|2026-12-29 09:00:00 +0000 UTC|Exited (0) 1 hour ago|node|\n");
    assert_eq!(s.post("/api/cleanup", json!({})).0, 200);
    s.until("it is kept", || s.dir.join("data/logs/rm-a.job.json").exists());
    let j = get(rev, 4);
    assert_eq!((&j["source"], &j["done"], &j["from"], j["lines"].as_array().unwrap().len(), &j["steps"][1]["conclusion"]), (&json!("github"), &json!(true), &json!(0), 6, &json!("failure")), "{j}");
    assert!(!std::fs::read_to_string(s.dir.join("data/logs/rm-a.job.json")).unwrap().contains("ghp_"));
    assert_eq!(s.http("GET", "/api/joblog?name=../x", "").0, 400);
}
