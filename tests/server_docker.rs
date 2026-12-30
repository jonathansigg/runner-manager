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
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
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
  # the sign-in at Cloudflare: under way while there is no "signed"
  "container inspect --format {{.Id}} runner-manager-login") [ -e login ] && echo id1 || { echo "Error: No such container: $last" >&2; exit 1; } ;;
  "container inspect --format {{.State.Running}} runner-manager-login") [ -e signed ] && echo false || echo true ;;
  "run -d --name runner-manager-login "*) touch login; echo id1 ;;
  "logs --tail 200 runner-manager-login") printf 'Please open the following URL and log in with your Cloudflare account:\n\nhttps://dash.cloudflare.com/argotunnel?aud=&callback=https%%3A%%2F%%2Flogin.cloudflareaccess.org%%2Fabc\n\nLeave cloudflared running\n' >&2 ;;
  "cp runner-manager-login:/home/nonroot/.cloudflared/cert.pem -") cat signed ;;
  "rm -f runner-manager-login") rm login ;;
  "inspect --format {{.HostConfig.NetworkMode}} "*) echo bridge ;;
  "inspect --format {{with index "*) cat net-ip 2>/dev/null; true ;;
  "network inspect "*) [ -e net ] ;;
  "network create "*) touch net ;;
  "network connect "*) echo 127.0.0.2 runner-manager-hook > net-ip ;;
  "network disconnect "*) rm net-ip ;;
  "network rm "*) rm net ;;
  "image ls "*) cat images ;;
  "image inspect --format {{.Config.User}} "*) [ -e pulled ] || { echo "No such image" >&2; exit 1; }; echo runner ;;
  "image inspect --format {{range .Config.Env}}"*) echo "A=b"; echo "PATH=/opt/cargo/bin:/usr/bin:/cache/cargo/bin" ;;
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
    # one that ends at once: its exit code is in "dies"
    how="running|O/App|$(date -u '+%F %T +0000 UTC')|Up 1 second"
    [ -e dies ] && how="exited|O/App|$(date -u '+%F %T +0000 UTC')|Exited ($(cat dies)) 1 second ago"
    echo "$4|$how|$profile|$setup|$slot" >> containers ;;
  "logs --tail "*" --timestamps rm-"*) cat output 2>/dev/null; true ;;
  "run --rm --pull never "*) printf '%s\t/c/0\n' "$(cat size)" ;;
  # a cache on a slow disk takes its time to be cleaned
  "run --rm "*'du -sk . | cut -f1'*) [ -e slow-disk ] && { touch cleaning; while [ -e slow-disk ]; do sleep 0.1; done; }; [[ "$*" == *'printf '*'rust/2 nx/2'* ]] && echo "gone rust/2"; echo 100 ;;
  "run --rm "*) [[ "$*" == *'printf '*'rust/2 nx/2'* ]] && echo "gone rust/2"; echo 100 ;;
  # the processes of a container: a job runs in the ones named in "workers"
  "top "*) [ -e no-top ] && exit 1
    echo "PID COMMAND"; echo "10 ./bin/Runner.Listener run"
    grep -qsx "$2" workers && echo "11 /actions-runner/bin/Runner.Worker spawnclient 1 2"; true ;;
  "exec "*"/proc/"*) exit 1 ;;
  "exec "*"registry.npmjs.org") cat network 2>/dev/null; true ;;
  "exec "*"/actions-runner/_diag 2>/dev/null || exit 0 m=0"*) true ;;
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
  # GitHub sends one ping after the other and says how each one went
  *"/hooks/55/deliveries"*) i=0; echo '['; while read -r c; do i=$((i+1)); [ $i = 1 ] || echo ,; echo "{\"id\":$i,\"event\":\"ping\",\"status\":\"answer $c\",\"status_code\":$c}"; done < <(cat "$S/pings" 2>/dev/null); echo ']' ;;
  # one webhook of ours at most: the file "hook"
  *"/hooks"*) echo "$2 $3 $4" >> "$S/hook-calls"
    [ -e "$S/no-admin" ] && { echo "gh: Not Found (HTTP 404)" >&2; exit 1; }
    case "$3" in
      GET) echo "[$(cat "$S/hook" 2>/dev/null)]" ;;
      DELETE) rm "$S/hook" ;;
      POST|PATCH) [[ "$4" == */pings ]] && { cat "$S/github" 2>/dev/null >> "$S/pings" || echo 202 >> "$S/pings"; exit 0; }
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
    /// (the manager's own container, the address of the web UI, more for its environment)
    how: (String, String, Vec<(String, String)>),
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
        Server::start_with(container, bind, config, &[])
    }

    fn start_with(container: &str, bind: &str, config: Value, env: &[(&str, &str)]) -> Server {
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
        // null: the first start, without a config file
        if !config.is_null() {
            std::fs::write(dir.join("data/autoscale.json"), config.to_string()).unwrap();
        }
        script(&dir.join("bin/docker"), DOCKER);
        script(&dir.join("bin/gh"), GH);
        // no name servers and no Cloudflare: the public address is the listener itself
        let mut all = vec![
            ("RM_PROBE_URL".to_string(), format!("http://{}:{hook_port}", if container == "none" { "127.0.0.1" } else { "127.0.0.2" })),
            ("RM_CLOUDFLARE_API".to_string(), "http://127.0.0.1:1".to_string()),
        ];
        all.extend(env.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        let how = (container.to_string(), bind.to_string(), all);
        let child = Server::process(&dir, &how, port, hook_port);
        let s = Server { dir, port, hook_port, how, child };
        s.until("the server answers", || TcpStream::connect(("127.0.0.1", port)).is_ok());
        s
    }

    fn process(dir: &Path, (container, bind, env): &(String, String, Vec<(String, String)>), port: u16, hook_port: u16) -> Child {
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
            .envs(env.iter().cloned())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    /// As an update of the manager does it: the old one is gone, a new one starts with the same data.
    fn restart(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
        self.child = Server::process(&self.dir, &self.how, self.port, self.hook_port);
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
        // a busy CI machine can reset a connection now and then: ask again
        let mut text = String::new();
        for attempt in 0..4 {
            text.clear();
            let sent = TcpStream::connect(("127.0.0.1", self.port)).and_then(|mut s| {
                write!(s, "{method} {path} HTTP/1.1\r\nX-Requested-With: runner-manager\r\nContent-Length: {}\r\n\r\n{body}", body.len())?;
                s.read_to_string(&mut text)
            });
            if sent.is_ok() || attempt == 3 {
                sent.unwrap();
                break;
            }
            std::thread::sleep(Duration::from_millis(300));
        }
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

/// A web server for the tests: (method, path, token, body) -> (status, body).
fn web(answer: impl Fn(&str, &str, &str, &str) -> (u16, String) + Send + 'static) -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    std::thread::spawn(move || {
        for c in l.incoming() {
            let mut c = c.unwrap();
            let (mut head, mut b) = (Vec::new(), [0u8]);
            while !head.ends_with(b"\r\n\r\n") && c.read(&mut b).is_ok_and(|n| n == 1) {
                head.push(b[0]);
            }
            let head = String::from_utf8(head).unwrap();
            let field = |k: &str| head.lines().find_map(|l| l.split_once(": ").filter(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.to_string())).unwrap_or_default();
            let mut body = vec![0u8; field("content-length").parse().unwrap_or(0)];
            c.read_exact(&mut body).unwrap();
            let mut first = head.split(' ');
            let (method, path) = (first.next().unwrap(), first.next().unwrap());
            let (status, text) = answer(method, path, field("authorization").trim_start_matches("Bearer "), std::str::from_utf8(&body).unwrap());
            let _ = write!(c, "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
        }
    });
    url
}

fn config(profile: &str) -> Value {
    json!({
        "scopes": [{ "kind": "repo", "path": "O/App" }],
        "scope_settings": { "O/App": { "profile": profile, "cache_max_gb": 1 } },
        "profiles": { "mine": { "label": "Mine", "apt": ["nope"], "env": { "PIP_CACHE_DIR": "/mine" } } },
    })
}

/// Two runners of a Rust project at once: each builds in folders of its own, and those of a place nobody has now
/// may go while the other one works.
#[test]
fn rust_runners_build_apart_from_each_other() {
    let mut s = Server::start(config("rust"));
    s.write("no-jobs", "");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let old = json!({ "rm-cache-o.app": { "scope": "O/App", "last_used": now, "seen": now, "layout": 5, "size_mb": 1.0, "image": "i",
        "slots": { "1": now - 90 * 86_400, "2": now - 60 } } });
    std::fs::write(s.dir.join("data/caches.json"), old.to_string()).unwrap();
    s.write("vol/rm-cache-o.app", "");
    s.write("containers", "gh-runner-a|running|O/App|2026-12-29 10:00:00 +0000 UTC|Up 1 hour|rust|x|1\n");
    s.runners(&[(1, "gh-runner-a", true, true)]);
    s.restart();

    s.write("size", "3145728");
    s.post("/api/cache/clean", json!({}));
    s.until("the free place is cleaned", || s.state()["caches"][0]["size_mb"] == 0.0);
    let calls = s.file("calls");
    let clean = calls.lines().filter(|l| l.contains(" printf '%s")).collect::<Vec<_>>();
    assert!(clean.len() == 1 && clean[0].contains("rust/2 nx/2 pnpm/2 tools/2 |") && !clean[0].contains("rust/1"), "{calls}");
    assert!(s.calls("volume rm").is_empty() && !calls.contains("ls -tr") && !calls.contains("rm -rf target"));
    assert!(s.events().contains("freie Runner-Plätze / free runner places 2"), "{}", s.events());
    let slots = || serde_json::from_str::<Value>(&std::fs::read_to_string(s.dir.join("data/caches.json")).unwrap()).unwrap()["rm-cache-o.app"]["slots"].clone();
    // the one at work counts as used now, however long its job takes
    assert!(slots()["1"].as_u64().unwrap() >= now && slots().get("2").is_none(), "{}", slots());

    // the next runner gets the place and new folders there
    std::fs::remove_file(s.dir.join("s/no-jobs")).unwrap();
    s.post("/api/refresh", json!({}));
    s.until("a second runner", || !s.calls("run -d").is_empty());
    let run = s.calls("run -d").remove(0);
    for part in ["-e CARGO_HOME=/cache/rust/2/home ", "-e CARGO_TARGET_DIR=/cache/rust/2/target ", "-e PATH=/opt/cargo/bin:/usr/bin:/cache/rust/2/home/bin "] {
        assert!(run.contains(part), "{part}: {run}");
    }
    let calls = s.file("calls");
    assert!(calls.find("mkdir -p \"/cache/rust/$1\"").unwrap() < calls.find("run -d ").unwrap());
    assert!(slots()["2"].is_u64());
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
    // the page leaves the logs out while no window shows them
    let short = s.http("GET", "/api/state?logs=0", "").1["profiles"]["status"]["node"].clone();
    assert!(short["log"].is_null() && short["image"] == st["image"], "{short}");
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
        "-e npm_config_store_dir=/cache/pnpm/1 -e pnpm_config_store_dir=/cache/pnpm/1 -e RUNNER_TOOL_CACHE=/cache/tools/1 -e AGENT_TOOLSDIRECTORY=/cache/tools/1 ",
        "-e CARGO_HOME=/cache/rust/1/home ",
        "-e PATH=/opt/cargo/bin:/usr/bin:/cache/rust/1/home/bin ",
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
    // this image has a user of its own, who has to write into the folder the manager made
    let dir = s.dir.join("work").join(run.split(' ').nth(3).unwrap());
    assert_eq!(std::fs::metadata(dir).unwrap().permissions().mode() & 0o777, 0o777);
    if let Ok(m) = std::fs::metadata("/var/run/docker.sock") {
        assert!(run.contains(&format!(" --group-add {} ", std::os::unix::fs::MetadataExt::gid(&m))), "{run}");
    }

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

/// GitHub gets an address only once it works, and the test tells where it breaks off.
#[test]
fn an_address_has_to_work_before_github_gets_it() {
    // Cloudflare's end: it answers by itself with "status", or, with 0, hands on to the listener
    let (status, port) = (Arc::new(AtomicU16::new(530)), Arc::new(AtomicU16::new(0)));
    let front = web({
        let (status, port) = (status.clone(), port.clone());
        move |method, path, _, body| match status.load(Ordering::SeqCst) {
            0 => {
                // the signature is of no use here: only a signed request has a body with the word
                let mut s = TcpStream::connect(("127.0.0.1", port.load(Ordering::SeqCst))).unwrap();
                write!(s, "{method} {path} HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
                let mut t = String::new();
                s.read_to_string(&mut t).unwrap();
                (t.split(' ').nth(1).unwrap().parse().unwrap(), String::new())
            }
            s => (s, String::new()),
        }
    });
    let s = Server::start_with("none", "127.0.0.1", json!({}), &[("RM_PROBE_URL", &front)]);
    port.store(s.hook_port, Ordering::SeqCst);
    s.write("no-jobs", "");
    assert_eq!(s.post("/api/webhook/test", json!({})).0, 400);
    s.post("/api/config", config("base"));
    s.post("/api/webhook/setup", json!({}));
    s.until("it says why it waits", || s.webhook()["hint"]["code"] == "no_tunnel");
    status.store(502, Ordering::SeqCst);
    s.until("another reason", || s.webhook()["hint"]["code"] == "origin");
    // a listener, but the signature is not taken: not ours
    status.store(0, Ordering::SeqCst);
    s.until("not our listener", || s.webhook()["hint"]["code"] == "secret");
    assert_eq!((s.webhook()["state"].clone(), s.file("hook-calls")), (json!("starting"), String::new()));

    // the test goes through all of it
    s.post("/api/webhook/test", json!({}));
    s.until("the test is over", || s.webhook()["test"]["running"] == false);
    let steps = |s: &Server| s.webhook()["test"]["steps"].as_array().unwrap().iter().map(|t| format!("{} {} {}", t["id"].as_str().unwrap(), t["state"].as_str().unwrap(), t["code"].as_str().unwrap())).collect::<Vec<_>>();
    assert_eq!(steps(&s), ["listener ok ok", "tunnel ok ok", "address ok ok", "ping bad secret", "github bad no_hooks"]);
    status.store(502, Ordering::SeqCst);
    s.write("tunnel-log", "INF Registered tunnel connection\nERR  error=\"Unable to reach the origin service. The service may be down or it may not be responding to traffic from cloudflared: dial tcp: lookup runner-manager-hook: no such host\" connIndex=0\n");
    s.post("/api/webhook/test", json!({}));
    s.until("the test is over", || s.webhook()["test"]["running"] == false);
    assert_eq!(steps(&s)[2], "address bad origin");
    assert_eq!(s.webhook()["test"]["steps"][2]["detail"], "HTTP 502 dial tcp: lookup runner-manager-hook: no such host");
    // our own questions are no events
    assert_eq!(s.webhook()["events"]["count"], 0);
}

/// The whole way of an event, and what is repaired when GitHub cannot deliver.
#[cfg(target_os = "linux")]
#[test]
fn the_test_repairs_the_way() {
    let s = Server::start_as("me", "127.0.0.1", json!({}));
    s.write("no-jobs", "");
    s.post("/api/config", config("base"));
    s.post("/api/webhook/setup", json!({}));
    s.until("the webhook is there", || s.webhook()["targets"][0]["ok"] == true);
    let test = || {
        s.post("/api/webhook/test", json!({}));
        s.until("the test is over", || s.webhook()["test"]["running"] == false);
        s.webhook()["test"]["steps"].as_array().unwrap().clone()
    };
    let steps = test();
    assert!(steps.len() == 5 && steps.iter().all(|t| t["state"] == "ok"), "{steps:?}");
    assert_eq!(s.webhook()["events"]["count"], 0);
    assert_eq!(s.calls("network connect").len(), 1);

    // the manager was made anew by a program that copied the network without the name in it
    s.write("net-ip", "127.0.0.2");
    s.write("github", "502\n");
    let steps = test();
    assert_eq!((&steps[4]["code"], &steps[4]["detail"]), (&json!("delivery"), &json!("O/App: HTTP 502 answer 502")));
    s.until("it joins the network anew", || s.calls("network connect").len() == 2);
    assert_eq!(s.calls("network disconnect"), ["network disconnect zz-runner-manager-tunnel me"]);
    s.until("ready again", || s.webhook()["state"] == "ready");
}

const ACCOUNT: &str = "699d98642c564d2e855e9661899b7252";
const ZONE: &str = "023e105f4ecef8ad9ca31a8372d0c353";

/// What is in the fake Cloudflare.
#[derive(Default)]
struct Cloud {
    zones: Vec<Value>,
    records: Vec<Value>,
    /// The configuration of the one tunnel.
    tunnel: Option<Value>,
    calls: Vec<String>,
}

fn cloud(token: &'static str) -> (String, Arc<Mutex<Cloud>>) {
    let c = Arc::new(Mutex::new(Cloud::default()));
    let all = c.clone();
    let url = web(move |method, path, auth, body| {
        let mut c = all.lock().unwrap();
        let body: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        if auth != token {
            return (403, json!({ "success": false, "errors": [{ "code": 9109, "message": format!("Invalid access token {auth}") }] }).to_string());
        }
        if method != "GET" {
            c.calls.push(format!("{method} {}", path.replace(ACCOUNT, "A").replace(ZONE, "Z")));
        }
        let r = match (method, path) {
            ("GET", "/zones?per_page=50") => json!(c.zones),
            ("POST", p) if p.ends_with("/cfd_tunnel") => {
                c.tunnel = Some(Value::Null);
                json!({ "id": "c1744f8b-faa1", "token": format!("eyJ{}", "tunnel".repeat(10)) })
            }
            ("GET", p) if p.ends_with("/c1744f8b-faa1/token") && c.tunnel.is_some() => json!(format!("eyJ{}", "tunnel".repeat(10))),
            ("PUT", p) if p.ends_with("/configurations") => {
                c.tunnel = Some(body["config"]["ingress"].clone());
                Value::Null
            }
            ("DELETE", p) if p.ends_with("/connections") => Value::Null,
            ("DELETE", p) if p.contains("/cfd_tunnel/") => {
                c.tunnel = None;
                Value::Null
            }
            ("GET", p) if p.contains("/dns_records?") => json!(c.records),
            ("POST", p) if p.ends_with("/dns_records") => {
                let mut r = body;
                r["id"] = json!("372e67954025e0ba");
                c.records.push(r.clone());
                r
            }
            ("DELETE", p) if p.ends_with("/dns_records/372e67954025e0ba") => {
                c.records.clear();
                Value::Null
            }
            _ => return (404, json!({ "success": false, "errors": [{ "code": 1, "message": "not found" }] }).to_string()),
        };
        (200, json!({ "success": true, "errors": [], "result": r }).to_string())
    });
    (url, c)
}

/// Sign in, and the tunnel, its DNS record and the webhook are there; switch it off, and nothing is left.
#[cfg(target_os = "linux")]
#[test]
fn a_sign_in_at_cloudflare_sets_up_everything() {
    const TOKEN: &str = "v1.0-cloudflaretoken-abcdefghijklmnop";
    let (api, cf) = cloud(TOKEN);
    let mut s = Server::start_with("me", "127.0.0.1", json!({}), &[("RM_CLOUDFLARE_API", &api)]);
    s.write("no-jobs", "");
    s.post("/api/config", config("base"));
    let now = |s: &Server| s.webhook()["cloudflare"].clone();
    let calls = || std::mem::take(&mut cf.lock().unwrap().calls);
    assert_eq!((now(&s)["phase"].clone(), now(&s)["made"].clone()), (json!("off"), json!(false)));
    assert_eq!(s.post("/api/cloudflare/login", json!({ "host": "http://x/y" })).0, 400);
    assert_eq!(s.post("/api/cloudflare/check", json!({})).0, 400);

    assert_eq!(s.post("/api/cloudflare/login", json!({ "host": "Hooks.example.cloud" })).0, 200);
    s.until("the link is there", || now(&s)["url"] == "https://dash.cloudflare.com/argotunnel?aud=&callback=https%3A%2F%2Flogin.cloudflareaccess.org%2Fabc");
    let run = s.calls("run -d --name runner-manager-login").remove(0);
    assert!(run.contains(" --cap-drop ALL ") && run.ends_with(" cloudflare/cloudflared:latest tunnel login"), "{run}");
    // given up: nothing is left of it
    s.post("/api/cloudflare/cancel", json!({}));
    s.until("the container is gone", || !s.dir.join("s/login").exists());
    assert_eq!((now(&s)["phase"].clone(), s.dir.join("data/cloudflare.json").exists()), (json!("off"), false));

    // signed in, but the domain is not at Cloudflare yet
    let body = base64(&json!({ "zoneID": ZONE, "accountID": ACCOUNT, "apiToken": TOKEN }).to_string());
    s.write("signed", &format!("cert.pem\n-----BEGIN ARGO TUNNEL TOKEN-----\n{body}\n-----END ARGO TUNNEL TOKEN-----\n"));
    let zone = |name: &str, status: &str| json!({ "id": ZONE, "name": name, "status": status, "account": { "id": ACCOUNT }, "name_servers": ["ada.ns.cloudflare.com", "bob.ns.cloudflare.com"] });
    cf.lock().unwrap().zones = vec![zone("other.com", "active")];
    s.post("/api/cloudflare/login", json!({ "host": "hooks.example.cloud" }));
    s.until("the domain is missing", || now(&s)["code"] == "not_found");
    let w = now(&s);
    assert_eq!((&w["phase"], &w["signed_in"], &w["zones"][0]["name"], &w["host"]), (&json!("ask"), &json!(true), &json!("other.com"), &json!("hooks.example.cloud")));
    let file = s.dir.join("data/cloudflare.json");
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);

    // added: its name servers are to be changed; an update of the manager does not forget the sign-in
    cf.lock().unwrap().zones = vec![zone("example.cloud", "pending")];
    s.restart();
    s.until("the domain waits", || now(&s)["code"] == "pending");
    assert_eq!(now(&s)["zones"][0]["name_servers"][1], "bob.ns.cloudflare.com");
    assert!(calls().is_empty() && s.webhook()["state"] == "off");

    // active: everything by itself
    cf.lock().unwrap().zones = vec![zone("example.cloud", "active")];
    assert_eq!(s.post("/api/cloudflare/check", json!({})).0, 200);
    s.until("the webhook is there", || s.webhook()["targets"][0]["ok"] == true);
    let w = s.webhook();
    assert_eq!((&w["state"], &w["mode"], &w["url"], &w["cloudflare"]["phase"], &w["cloudflare"]["made"]), (&json!("ready"), &json!("named"), &json!("https://hooks.example.cloud"), &json!("done"), &json!(true)));
    assert_eq!(calls(), ["POST /accounts/A/cfd_tunnel", "PUT /accounts/A/cfd_tunnel/c1744f8b-faa1/configurations", "POST /zones/Z/dns_records"]);
    {
        let c = cf.lock().unwrap();
        let service = format!("http://runner-manager-hook:{}", s.hook_port);
        assert_eq!(c.tunnel, Some(json!([{ "hostname": "hooks.example.cloud", "path": "^/hook$", "service": service, "originRequest": {} }, { "service": "http_status:404" }])));
        assert_eq!((&c.records[0]["name"], &c.records[0]["content"], &c.records[0]["proxied"]), (&json!("hooks.example.cloud"), &json!("c1744f8b-faa1.cfargotunnel.com"), &json!(true)));
    }
    assert!(s.file("hook").contains("https://hooks.example.cloud/hook?rm="));
    let tunnel = format!("eyJ{}", "tunnel".repeat(10));
    assert_eq!(s.file("tunnel-token"), tunnel);
    let nowhere = |s: &Server| {
        let all = s.state().to_string() + &s.file("calls") + &s.file("hook-calls") + &std::fs::read_to_string(s.dir.join("data/autoscale.json")).unwrap();
        assert!(!all.contains(TOKEN) && !all.contains(&tunnel) && !all.contains(&body));
    };
    nowhere(&s);

    // after an update of the manager the same tunnel goes on
    s.restart();
    s.until("ready again", || s.webhook()["state"] == "ready");
    assert_eq!((now(&s)["phase"].clone(), s.calls("run -d --name runner-manager-tunnel").len()), (json!("done"), 1));
    assert!(calls().is_empty());

    assert_eq!(s.post("/api/webhook/stop", json!({})).0, 200);
    s.until("all is gone", || s.webhook()["state"] == "off");
    assert_eq!(calls(), ["DELETE /zones/Z/dns_records/372e67954025e0ba", "DELETE /accounts/A/cfd_tunnel/c1744f8b-faa1/connections", "DELETE /accounts/A/cfd_tunnel/c1744f8b-faa1"]);
    for f in ["data/cloudflare.json", "data/tunnel-token", "data/webhook.json", "s/tunnel", "s/hook", "s/net", "s/login"] {
        assert!(!s.dir.join(f).exists(), "{f}");
    }
    nowhere(&s);
}

/// The same with an API token, and back to a quick tunnel.
#[test]
fn an_api_token_does_it_too() {
    const TOKEN: &str = "cfut_abcdefghijklmnopqrstuvwxyz0123456789";
    let (api, cf) = cloud(TOKEN);
    let s = Server::start_with("none", "127.0.0.1", json!({}), &[("RM_CLOUDFLARE_API", &api)]);
    s.write("no-jobs", "");
    s.post("/api/config", config("base"));
    let now = || s.webhook()["cloudflare"].clone();
    assert_eq!(s.post("/api/cloudflare/token", json!({ "token": "x y" })).0, 400);
    // one that Cloudflare does not take is neither kept nor shown
    let wrong = "cfut_wrongwrongwrongwrongwrongwrong";
    s.post("/api/cloudflare/token", json!({ "token": wrong }));
    s.until("refused", || now()["phase"] == "error");
    assert!(now()["error"].as_str().unwrap().contains("HTTP 403") && !s.state().to_string().contains(wrong) && !s.dir.join("data/cloudflare.json").exists());

    s.post("/api/cloudflare/token", json!({ "token": TOKEN, "host": "" }));
    s.until("no domain", || now()["code"] == "no_zone");
    cf.lock().unwrap().zones = vec![json!({ "id": ZONE, "name": "example.com", "status": "active", "account": { "id": ACCOUNT } })];
    s.post("/api/cloudflare/check", json!({}));
    s.until("which name?", || now()["code"] == "choose");
    // a name that is in use already is left alone
    cf.lock().unwrap().records = vec![json!({ "id": "somebodyelse", "type": "A", "name": "www.example.com" })];
    s.post("/api/cloudflare/setup", json!({ "host": "www.example.com" }));
    s.until("in use", || now()["phase"] == "error");
    assert!(now()["error"].as_str().unwrap().contains("already") && s.webhook()["state"] == "off");
    assert_eq!(now()["steps"], json!([{ "id": "tunnel", "state": "ok" }, { "id": "dns", "state": "bad" }]));
    s.post("/api/cloudflare/setup", json!({ "host": "hooks.example.com" }));
    s.until("the webhook is there", || s.webhook()["targets"][0]["ok"] == true);
    assert_eq!(s.webhook()["url"], "https://hooks.example.com");
    assert!(!s.state().to_string().contains(TOKEN) && !s.file("calls").contains(TOKEN));

    // a quick tunnel instead: what was made goes
    assert_eq!(s.post("/api/webhook/setup", json!({})).0, 200);
    s.until("the quick tunnel", || s.webhook()["url"].as_str().is_some_and(|u| u.ends_with(".trycloudflare.com")) && s.webhook()["state"] == "ready");
    s.until("nothing is left", || !s.dir.join("data/cloudflare.json").exists());
    let c = cf.lock().unwrap();
    assert!(c.tunnel.is_none() && c.records.is_empty());
}

fn base64(s: &str) -> String {
    const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    s.as_bytes()
        .chunks(3)
        .flat_map(|c| {
            let n = c.iter().chain([0u8; 2].iter()).take(3).fold(0usize, |n, b| n << 8 | *b as usize);
            (0..4).map(move |i| if i <= c.len() { ABC[n >> (18 - 6 * i) & 63] as char } else { '=' })
        })
        .collect()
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
        // the host's network has IPv6, too, and at home that is often broken
        assert!(run.contains(&format!(" -v {}/gai.conf:/etc/gai.conf:ro ", work.display())), "{run}");
        assert!(std::fs::read_to_string(work.join("gai.conf")).unwrap().contains("::ffff:0:0/96 100"));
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
    let left = || {
        let mut v: Vec<String> = std::fs::read_dir(&work).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        v.sort();
        v
    };
    s.until("the folders go", || left() == ["gai.conf", "mine"]);
}

/// With the host's Docker: what was just started is what the settings ask for, also at the next looks and after
/// a restart of the manager. Else each runner would be replaced by the next one before it has a job.
#[test]
fn a_runner_with_docker_is_not_replaced_by_the_next_look() {
    let mut c = config("node-docker");
    c["scope_settings"]["O/App"]["mount_docker_sock"] = json!(true);
    c["max_runners"] = json!(1);
    let mut s = Server::start(json!({}));
    s.write("prebuilt", "");
    assert_eq!(s.post("/api/config", c.clone()).0, 200);
    s.until("a runner starts", || s.state()["runners"].as_array().is_some_and(|r| r.len() == 1));
    let name = s.calls("run -d")[0].split(' ').nth(3).unwrap().to_string();
    // starting, then idle: a stale one would go now
    s.looks(2);
    s.runners(&[(1, &name, true, false)]);
    s.looks(3);
    s.until("it is idle", || s.state_of(&name) == "idle");
    s.restart();
    s.looks(3);
    s.until("it is still idle", || s.state_of(&name) == "idle");
    assert_eq!((s.calls("run -d").len(), s.calls("rm ").len()), (1, 0), "{}", s.file("calls"));
    // the same test sees one that is stale
    c["scope_settings"]["O/App"]["mount_docker_sock"] = json!(false);
    assert_eq!(s.post("/api/config", c).0, 200);
    s.until("another one without docker", || s.calls("run -d").len() == 2);
    assert!(!s.calls("run -d")[1].contains("docker.sock") && s.calls("rm -f").iter().any(|l| l.ends_with(&name)));
}

#[test]
fn a_runner_that_does_not_come_up_says_why() {
    let s = Server::start(json!({}));
    s.write("prebuilt", "");
    s.write("dies", "3");
    let lines: Vec<String> = (1..=40).map(|n| format!("2026-12-29T10:00:{n:02}.000000000Z line {n}")).collect();
    s.write("output", &format!("{}\n2026-12-29T10:01:00.000000000Z --token ABCDEFGHIJKLMNOPQRSTUVWXYZ123\n2026-12-29T10:01:01.000000000Z cannot reach github.com\n", lines.join("\n")));
    assert_eq!(s.post("/api/config", config("node-docker")).0, 200);
    let error = || s.state()["errors"]["O/App"].as_str().unwrap_or("").to_string();
    s.until("a runner starts", || !s.calls("run -d").is_empty());
    s.post("/api/refresh", json!({}));
    s.until("the target says why", || error().contains("does not start"));
    assert!(error().contains("exit code 3") && error().contains("cannot reach github.com"), "{}", error());
    let e = s.events();
    assert!(e.contains("does not start") && e.contains("exit code 3") && e.contains("line 40\n") && e.contains("cannot reach github.com"), "{e}");
    // the end of its output, without docker's times and without secrets
    assert!(!e.contains("line 20\n") && !e.contains("2026-12-29T10") && !e.contains("ABCDEFGHIJKLMNOPQRSTUVWXYZ123"), "{e}");

    // not one after the other all the time; what waits is still shown
    let n = s.calls("run -d").len();
    s.looks(4);
    assert!(s.calls("run -d").len() <= n + 1 && error().contains("does not start"));
    assert_eq!(s.state()["waiting"].as_array().unwrap().len(), 1);

    // changed settings are tried at once, and when a runner works the error goes
    std::fs::remove_file(s.dir.join("s/dies")).unwrap();
    let n = s.calls("run -d").len();
    let mut c = config("node-docker");
    c["scope_settings"]["O/App"]["mount_docker_sock"] = json!(true);
    assert_eq!(s.post("/api/config", c).0, 200);
    s.until("a new try", || s.calls("run -d").len() > n);
    s.until("no error any more", || error().is_empty());
}

/// Two at most for one target, with access to the host's Docker, whatever the global maximum says; and no two of
/// them share a pnpm store or a folder for tools.
#[test]
fn a_target_with_docker_keeps_to_its_own_maximum() {
    let mut c = config("node-docker");
    c["scope_settings"]["O/App"]["mount_docker_sock"] = json!(true);
    c["scope_settings"]["O/App"]["max_runners"] = json!(2);
    c["max_runners"] = json!(5);
    let s = Server::start(json!({}));
    s.write("prebuilt", "");
    let jobs: Vec<Value> = (1..=6).map(|n| json!({ "name": format!("job {n}"), "status": "queued", "html_url": format!("https://github.com/O/App/{n}"), "labels": ["self-hosted"], "created_at": "2026-12-29T10:00:00Z" })).collect();
    s.write("jobs", &json!({ "jobs": jobs }).to_string());
    assert_eq!(s.post("/api/config", c.clone()).0, 200);
    s.until("both start", || s.calls("run -d").len() == 2);
    let names: Vec<String> = s.calls("run -d").iter().map(|r| r.split(' ').nth(3).unwrap().to_string()).collect();
    for (busy, looks) in [(false, 2), (true, 3)] {
        s.runners(&[(1, &names[0], true, busy), (2, &names[1], true, busy)]);
        s.looks(looks);
        assert_eq!(s.calls("run -d").len(), 2);
    }
    assert_eq!(s.state()["waiting"].as_array().unwrap().len(), 6);
    let runs = s.calls("run -d");
    for key in ["npm_config_store_dir=/cache/pnpm/", "pnpm_config_store_dir=/cache/pnpm/", "RUNNER_TOOL_CACHE=/cache/tools/"] {
        let mut places: Vec<&str> = runs.iter().map(|r| r.split_once(&format!(" {key}")).unwrap().1.split(' ').next().unwrap()).collect();
        places.sort();
        assert_eq!(places, ["1", "2"], "{key}");
    }
    // one ends: its place, and only that, is free again
    s.write("containers", &s.file("containers").lines().filter(|l| !l.starts_with(&names[0])).map(|l| format!("{l}\n")).collect::<String>());
    s.runners(&[(2, &names[1], true, true)]);
    s.post("/api/refresh", json!({}));
    s.until("the next one", || s.calls("run -d").len() == 3);
    s.looks(2);
    let runs = s.calls("run -d");
    let place = |r: &str| r.split_once("RUNNER_TOOL_CACHE=/cache/tools/").unwrap().1[..1].to_string();
    assert_eq!((runs.len(), place(&runs[2])), (3, place(&runs[0])));
    // the global maximum counts as well
    // (first the new maximum, then the empty list: the other way round a look in between would start two)
    c["max_runners"] = json!(1);
    assert_eq!(s.post("/api/config", c).0, 200);
    s.write("containers", "");
    s.until("one more", || s.calls("run -d").len() == 4);
    s.looks(3);
    assert_eq!(s.calls("run -d").len(), 4);
}

#[test]
fn a_runner_without_a_network_is_told_about() {
    let s = Server::start(json!({}));
    s.write("prebuilt", "");
    s.write("network", "4 github.com 0 0.1\n6 github.com 6 0.0\n4 registry.npmjs.org 28 5.0\n6 registry.npmjs.org 28 5.0\n");
    assert_eq!(s.post("/api/config", config("node-docker")).0, 200);
    s.until("a runner starts", || !s.calls("run -d").is_empty());
    s.until("the event", || s.events().contains("registry.npmjs.org: "));
    s.looks(1);
    let e = s.state()["errors"]["O/App"].as_str().unwrap_or("").to_string();
    assert!(e.contains("registry.npmjs.org") && e.contains("timeout") && !e.contains("github.com:"), "{e}");
    // looked twice, then not again
    let asked = || s.calls("exec ").iter().filter(|l| l.ends_with("registry.npmjs.org")).count();
    let n = asked();
    s.looks(2);
    assert_eq!((n, asked()), (2, 2));
}

#[test]
fn a_job_that_was_over_quickly_is_no_failed_start() {
    let s = Server::start(json!({}));
    s.write("prebuilt", "");
    s.write("dies", "0");
    s.write("output", "2026-12-29T10:00:00.000000000Z 2026-12-29 10:00:00Z: Running job: lint\n2026-12-29T10:00:01.000000000Z 2026-12-29 10:00:01Z: Job lint completed with result: Succeeded\n");
    assert_eq!(s.post("/api/config", config("node-docker")).0, 200);
    s.until("a runner starts", || !s.calls("run -d").is_empty());
    s.post("/api/refresh", json!({}));
    s.until("it came and went", || s.state()["runners"].as_array().unwrap().iter().any(|r| r["state"] == "done"));
    s.looks(2);
    assert_eq!(s.state()["errors"], json!({}));
    assert!(!s.events().contains("does not start"));
}

/// Emptying a cache of many GB takes long on a NAS. No target may wait for that, and nobody would know why.
#[test]
fn the_cleaning_of_a_cache_holds_up_no_runner() {
    let s = Server::start(json!({}));
    s.write("prebuilt", "");
    s.write("no-jobs", "");
    let mut c = config("node-docker");
    c["cache"] = json!({ "enabled": true, "max_gb": 2 });
    assert_eq!(s.post("/api/config", c).0, 200);
    s.write("vol/rm-cache-o.app", "");
    s.write("size", "3145728");
    s.write("slow-disk", "");
    s.post("/api/cache/clean", json!({}));
    s.until("it is being cleaned", || s.dir.join("s/cleaning").exists());
    std::fs::remove_file(s.dir.join("s/no-jobs")).unwrap();
    s.post("/api/refresh", json!({}));
    s.until("a runner starts meanwhile", || !s.calls("run -d").is_empty());
    assert!(!s.calls("run -d")[0].contains(":/cache") && s.events().contains("without cache"));
    std::fs::remove_file(s.dir.join("s/slow-disk")).unwrap();
}

const OLD: &str = "running|O/App|2026-12-29 09:00:00 +0000 UTC|Up 1 hour|node|\n";

/// Runners of old settings, which would go at once if they were idle, and everything that must stop that.
/// The limit follows the host's load; how it is decided has its own tests (load.rs), here is what comes of it.
#[test]
fn auto_sets_the_limit_and_a_lower_one_ends_no_job() {
    let s = Server::start_with("none", "127.0.0.1", Value::Null, &[("RM_MAX_RUNNERS", "auto"), ("RM_SCOPES", "O/App")]);
    let jobs: Vec<Value> = (1..=12).map(|n| json!({ "name": format!("job {n}"), "status": "queued", "html_url": format!("https://github.com/O/App/{n}"), "labels": ["self-hosted"], "created_at": "2026-12-29T10:00:00Z" })).collect();
    s.write("jobs", &json!({ "jobs": jobs }).to_string());
    s.until("the limit is known", || s.state()["auto"]["limit"].is_u64());
    let auto = s.state()["auto"].clone();
    assert_eq!((&auto["min"], &auto["max"]), (&json!(1), &json!(8)));
    let limit = auto["limit"].as_u64().unwrap() as usize;
    s.until("as many as allowed start", || s.calls("run -d").len() >= limit || { s.post("/api/refresh", json!({})); false });
    s.until("the load is measured", || s.state()["auto"]["cpu"].is_number());
    let auto = s.state()["auto"].clone();
    assert!(auto["mem_total_mb"].as_f64() > auto["mem_free_mb"].as_f64() && auto["cores"].as_u64() > Some(0), "{auto}");

    // exactly three, so that the machine this runs on does not matter
    let with = |min: u32, max: u32| {
        let mut c = config("base");
        c["max_runners"] = json!(7);
        c["auto_max"] = json!({ "enabled": true, "min": min, "max": max });
        s.post("/api/config", c)
    };
    assert_eq!(with(4, 3).0, 400);
    assert_eq!(with(3, 3).0, 200);
    s.until("the new limit", || s.state()["auto"]["limit"] == 3);
    s.looks(2);
    s.write("calls", "");
    s.write("containers", "");
    s.post("/api/refresh", json!({}));
    s.until("three start", || s.calls("run -d").len() == 3);
    s.looks(2);
    assert_eq!((s.calls("run -d").len(), &s.state()["auto"]["limit"]), (3, &json!(3)));
    let names: Vec<String> = s.calls("run -d").iter().map(|r| r.split(' ').nth(3).unwrap().to_string()).collect();
    s.runners(&[(1, &names[0], true, false), (2, &names[1], true, true), (3, &names[2], true, false)]);
    s.until("they are there", || s.state_of(&names[0]) == "idle" && s.state_of(&names[1]) == "busy" && s.state_of(&names[2]) == "idle");

    // one only: the idle ones go although jobs wait, the job runs to its end, nothing new starts
    assert_eq!(with(1, 1).0, 200);
    s.until("the idle ones go", || s.file("containers").lines().count() == 1);
    s.looks(3);
    assert!(s.file("containers").starts_with(&names[1]) && s.calls("run -d").len() == 3, "{}", s.file("containers"));
    assert!(s.events().contains("more than allowed"), "{}", s.events());
}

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
