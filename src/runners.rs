//! Local runner folders: what they are, how they start (by hand, at sign-in, as a Windows
//! service), and registering, changing and removing them with config.cmd.
//! On Linux the same runs with config.sh, run.sh and a systemd user unit for "at sign-in"; a
//! system-wide service is not supported there.

use crate::gh::{self, Scope};
use crate::i18n::{tr, trf};
use crate::sys;
#[cfg(windows)]
use crate::sys::ps_quote;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;

pub type Progress<'a> = &'a dyn Fn(&str);

/// File names that differ between the systems: our start script, the runner's config script and
/// listener, and the runner package (prefix + version + suffix).
#[cfg(windows)]
mod names {
    pub const HIDDEN_CMD: &str = "run-hidden.cmd";
    pub const CONFIG_SCRIPT: &str = "config.cmd";
    pub const LISTENER: &str = "Runner.Listener.exe";
    pub const PKG_PREFIX: &str = "actions-runner-win-x64-";
    pub const PKG_SUFFIX: &str = ".zip";
}
#[cfg(not(windows))]
mod names {
    pub const HIDDEN_CMD: &str = "run-hidden.sh";
    pub const CONFIG_SCRIPT: &str = "config.sh";
    pub const LISTENER: &str = "Runner.Listener";
    pub const PKG_PREFIX: &str = "actions-runner-linux-x64-";
    pub const PKG_SUFFIX: &str = ".tar.gz";
}
pub use names::*;
pub const CONSOLE_LOG: &str = "console.log";

#[cfg(windows)]
pub fn task_name(folder: &str) -> String {
    format!("GitHub Actions Runner {folder}")
}

/// Linux: the systemd user unit that starts the runner at sign-in.
#[cfg(not(windows))]
pub fn task_name(folder: &str) -> String {
    format!("runner-manager-{folder}.service")
}

#[cfg(not(windows))]
fn systemctl(args: &[&str]) -> Result<sys::Output, String> {
    let mut c = sys::hidden("systemctl");
    c.arg("--user").args(args);
    sys::run(c, None)
}

#[cfg(not(windows))]
fn systemctl_ok(args: &[&str]) -> Result<(), String> {
    let o = systemctl(args)?;
    if o.ok {
        Ok(())
    } else {
        Err(o.text())
    }
}

/// Where the user's own systemd units live.
#[cfg(not(windows))]
fn unit_dir() -> Option<PathBuf> {
    Some(crate::config::config_base()?.join("systemd").join("user"))
}

// ---------------------------------------------------------------- reading a runner folder

#[derive(Debug, Clone, Serialize, Default)]
pub struct ServiceInfo {
    pub name: String,
    pub state: String,   // Running, Stopped, Start Pending, ...
    pub start: String,   // Auto, Manual, Disabled
    pub delayed: bool,
    pub account: String, // LocalSystem, NT AUTHORITY\NetworkService, .\user
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct TaskInfo {
    pub name: String,
    pub state: String, // Ready, Running, Disabled
    pub ours: bool,    // runs run-hidden.cmd (console output is kept)
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct LocalRunner {
    pub folder: String,
    pub dir: String,
    pub configured: bool,
    pub name: String,
    pub agent_id: u64,
    pub url: String,
    pub scope: Option<Scope>,
    pub work: String,
    pub mode: String, // manual | logon | service
    pub service: Option<ServiceInfo>,
    pub task: Option<TaskInfo>,
    pub running: bool,
    pub processes: Vec<sys::Proc>,
    pub version: String,
    pub disable_update: bool,
    pub ephemeral: bool,
}

/// What the system knows about runner tasks and services, read in one PowerShell call.
#[derive(Default)]
pub struct SystemState {
    services: Vec<(ServiceInfo, String)>, // (info, binary path)
    tasks: Vec<(TaskInfo, String)>,       // (info, action text)
}

#[cfg(windows)]
pub fn system_state() -> SystemState {
    let script = r#"
$t = @(Get-ScheduledTask -ErrorAction SilentlyContinue | Where-Object { $_.TaskName -like 'GitHub Actions Runner*' -or ($_.Actions | Where-Object { "$($_.Arguments) $($_.Execute)" -match 'run(-hidden)?\.cmd' }) } | ForEach-Object {
  @{ name = $_.TaskName; state = "$($_.State)"; exec = (($_.Actions | ForEach-Object { "$($_.Execute) $($_.Arguments)" }) -join ' ; ') }
})
$s = @(Get-CimInstance Win32_Service -Filter "Name LIKE 'actions.runner.%' OR PathName LIKE '%RunnerService.exe%'" -ErrorAction SilentlyContinue | ForEach-Object {
  @{ name = $_.Name; state = "$($_.State)"; start = "$($_.StartMode)"; delayed = [bool]$_.DelayedAutoStart; account = "$($_.StartName)"; path = "$($_.PathName)" }
})
ConvertTo-Json -Compress -Depth 4 @{ tasks = $t; services = $s }
"#;
    let mut st = SystemState::default();
    let Ok(out) = sys::powershell_ok(script) else { return st };
    let Ok(v) = serde_json::from_str::<Value>(out.trim()) else { return st };
    let s = |v: &Value, k: &str| v[k].as_str().unwrap_or("").to_string();
    for t in v["tasks"].as_array().cloned().unwrap_or_default() {
        let exec = s(&t, "exec");
        st.tasks.push((
            TaskInfo { name: s(&t, "name"), state: s(&t, "state"), ours: exec.to_lowercase().contains(HIDDEN_CMD) },
            exec,
        ));
    }
    for x in v["services"].as_array().cloned().unwrap_or_default() {
        st.services.push((
            ServiceInfo {
                name: s(&x, "name"),
                state: s(&x, "state"),
                start: s(&x, "start"),
                delayed: x["delayed"].as_bool().unwrap_or(false),
                account: s(&x, "account"),
            },
            s(&x, "path"),
        ));
    }
    st
}

/// Linux: our systemd user units.
#[cfg(not(windows))]
pub fn system_state() -> SystemState {
    let mut st = SystemState::default();
    let Some(Ok(rd)) = unit_dir().map(std::fs::read_dir) else { return st };
    for e in rd.filter_map(|e| e.ok()) {
        let name = e.file_name().to_string_lossy().to_string();
        if !(name.starts_with("runner-manager-") && name.ends_with(".service")) {
            continue;
        }
        let unit = std::fs::read_to_string(e.path()).unwrap_or_default();
        let exec = unit.lines().find_map(|l| l.strip_prefix("ExecStart=")).unwrap_or_default().to_string();
        // "activating" also while it waits to start the runner again
        let up = systemctl(&["is-active", &name]).is_ok_and(|o| ["active", "activating"].contains(&o.stdout.trim()));
        let state = if up { "Running" } else { "Ready" };
        st.tasks.push((TaskInfo { name, state: state.into(), ours: exec.contains(HIDDEN_CMD) }, exec));
    }
    st
}

fn read_json(p: &Path) -> Option<Value> {
    let b = std::fs::read(p).ok()?;
    let s = sys::decode(&b);
    serde_json::from_str(s.trim_start_matches('\u{feff}')).ok()
}

static VERSIONS: Mutex<Option<HashMap<String, (std::time::SystemTime, String)>>> = Mutex::new(None);

/// The runner version from `Runner.Listener.exe --version`, cached until the binary changes
/// (runners update themselves).
fn version(dir: &Path) -> String {
    let exe = dir.join("bin").join(LISTENER);
    let Ok(mtime) = std::fs::metadata(&exe).and_then(|m| m.modified()) else { return String::new() };
    let key = exe.to_string_lossy().to_string();
    if let Some((t, v)) = VERSIONS.lock().unwrap().get_or_insert_with(HashMap::new).get(&key) {
        if *t == mtime {
            return v.clone();
        }
    }
    // `Runner.Listener.exe --version` would write a diag log of its own on every call: read the
    // version the listener logged at its last start instead.
    let v = version_from_logs(&dir.join("_diag"), mtime);
    if v.is_empty() {
        return v; // try again on the next refresh
    }
    VERSIONS.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, (mtime, v.clone()));
    v
}

/// "Version: 2.338.2" from the newest Runner_*.log written after the binary changed.
fn version_from_logs(diag: &Path, bin_mtime: std::time::SystemTime) -> String {
    let Ok(rd) = std::fs::read_dir(diag) else { return String::new() };
    let mut logs: Vec<(std::time::SystemTime, PathBuf)> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("Runner_"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .filter(|(t, _)| *t >= bin_mtime)
        .collect();
    logs.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, p) in logs.iter().take(10) {
        let mut head = vec![0u8; 8192];
        let n = std::fs::File::open(p).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
        if let Some(v) = parse_logged_version(&sys::decode(&head[..n])) {
            return v;
        }
    }
    String::new()
}

fn parse_logged_version(text: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let i = l.find("Listener] Version: ")?;
        let v = l[i + "Listener] Version: ".len()..].trim();
        (!v.is_empty() && v.chars().all(|c| c.is_ascii_digit() || c == '.')).then(|| v.to_string())
    })
}

pub fn is_runner_dir(dir: &Path) -> bool {
    dir.join(CONFIG_SCRIPT).is_file() && dir.join("bin").is_dir()
}

pub fn read_local(dir: &Path, st: &SystemState, procs: &[sys::Proc]) -> LocalRunner {
    let folder = dir.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let mut r = LocalRunner { folder: folder.clone(), dir: dir.to_string_lossy().to_string(), mode: "manual".into(), ..Default::default() };
    if let Some(v) = read_json(&dir.join(".runner")) {
        r.configured = true;
        r.name = v["agentName"].as_str().unwrap_or("").to_string();
        r.agent_id = v["agentId"].as_u64().unwrap_or(0);
        r.url = v["gitHubUrl"].as_str().unwrap_or("").to_string();
        r.scope = Scope::from_url(&r.url);
        r.work = v["workFolder"].as_str().unwrap_or("_work").to_string();
        r.disable_update = v["disableUpdate"].as_bool().unwrap_or(false);
        r.ephemeral = v["ephemeral"].as_bool().unwrap_or(false);
    }
    let svc_bin = dir.join("bin").join("RunnerService.exe");
    if let Some((info, _)) = st.services.iter().find(|(_, p)| sys::path_in(p.trim_matches('"'), dir) || p.trim_matches('"').eq_ignore_ascii_case(&svc_bin.to_string_lossy())) {
        r.service = Some(info.clone());
        r.mode = "service".into();
    }
    let tn = task_name(&folder);
    let dir_l = dir.to_string_lossy().to_lowercase();
    if let Some((info, _)) = st.tasks.iter().find(|(t, exec)| {
        t.name.eq_ignore_ascii_case(&tn) || {
            let e = exec.to_lowercase();
            e.contains(&format!("{dir_l}{}run", std::path::MAIN_SEPARATOR))
        }
    }) {
        r.task = Some(info.clone());
        if r.mode != "service" {
            r.mode = "logon".into();
        }
    }
    r.processes = procs.iter().filter(|p| sys::path_in(&p.path, dir)).cloned().collect();
    r.running = r.processes.iter().any(|p| p.name.eq_ignore_ascii_case(LISTENER))
        || r.service.as_ref().map(|s| s.state == "Running" || s.state.contains("Pending")).unwrap_or(false);
    r.version = version(dir);
    r
}

pub fn list_local(root: &Path) -> Vec<LocalRunner> {
    let Ok(rd) = std::fs::read_dir(root) else { return Vec::new() };
    let mut dirs: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_dir() && is_runner_dir(p)).collect();
    dirs.sort_by_key(|p| natural_key(&p.file_name().unwrap_or_default().to_string_lossy()));
    let st = system_state();
    let procs = sys::processes();
    dirs.iter().map(|d| read_local(d, &st, &procs)).collect()
}

/// "runner-10" sorts after "runner-9".
fn natural_key(s: &str) -> (String, u64) {
    let digits: String = s.chars().rev().take_while(|c| c.is_ascii_digit()).collect::<Vec<_>>().into_iter().rev().collect();
    let head = s[..s.len() - digits.len()].to_lowercase();
    (head, digits.parse().unwrap_or(0))
}

pub fn next_folder(root: &Path) -> String {
    let mut max = 0;
    if let Ok(rd) = std::fs::read_dir(root) {
        for e in rd.filter_map(|e| e.ok()) {
            let n = e.file_name().to_string_lossy().to_string();
            if let Some(num) = n.strip_prefix("runner-").and_then(|x| x.parse::<u32>().ok()) {
                max = max.max(num);
            }
        }
    }
    format!("runner-{}", max + 1)
}

#[cfg(windows)]
pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into())
}

#[cfg(not(windows))]
pub fn computer_name() -> String {
    let name = |s: String| Some(s.trim().to_string()).filter(|s| !s.is_empty());
    std::fs::read_to_string("/proc/sys/kernel/hostname").ok().and_then(name).unwrap_or_else(|| "PC".into())
}

// ---------------------------------------------------------------- remote (GitHub) side

#[derive(Debug, Clone, Serialize)]
pub struct Label {
    pub name: String,
    pub custom: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RemoteRunner {
    pub id: u64,
    pub name: String,
    pub os: String,
    pub status: String,
    pub busy: bool,
    pub labels: Vec<Label>,
    pub group: String,
    pub ephemeral: bool,
}

pub fn list_remote(scope: &Scope) -> Result<Vec<RemoteRunner>, String> {
    let mut out = Vec::new();
    let mut page = 1;
    loop {
        let v = gh::get(&format!("{}/actions/runners?per_page=100&page={page}", scope.api()))?;
        let arr = v["runners"].as_array().cloned().unwrap_or_default();
        for r in &arr {
            out.push(RemoteRunner {
                id: r["id"].as_u64().unwrap_or(0),
                name: r["name"].as_str().unwrap_or("").into(),
                os: r["os"].as_str().unwrap_or("").into(),
                status: r["status"].as_str().unwrap_or("").into(),
                busy: r["busy"].as_bool().unwrap_or(false),
                labels: r["labels"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|l| Label { name: l["name"].as_str().unwrap_or("").into(), custom: l["type"].as_str() == Some("custom") })
                            .collect()
                    })
                    .unwrap_or_default(),
                group: r["runner_group_name"].as_str().unwrap_or("").into(),
                ephemeral: r["ephemeral"].as_bool().unwrap_or(false),
            });
        }
        let total = v["total_count"].as_u64().unwrap_or(0) as usize;
        if arr.len() < 100 || out.len() >= total {
            break;
        }
        page += 1;
    }
    Ok(out)
}

/// Replaces a runner's custom labels on GitHub (default labels stay).
pub fn set_labels(scope: &Scope, id: u64, labels: &[String]) -> Result<(), String> {
    let labels: Vec<&str> = labels.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    if labels.is_empty() {
        gh::api("DELETE", &format!("{}/actions/runners/{id}/labels", scope.api()), None)?;
    } else {
        gh::api("PUT", &format!("{}/actions/runners/{id}/labels", scope.api()), Some(&json!({ "labels": labels })))?;
    }
    Ok(())
}

pub fn delete_remote(scope: &Scope, id: u64) -> Result<(), String> {
    gh::api("DELETE", &format!("{}/actions/runners/{id}", scope.api()), None).map(|_| ())
}

#[derive(Clone, Serialize)]
pub struct Group {
    pub id: u64,
    pub name: String,
    pub default: bool,
}

pub fn runner_groups(org: &str) -> Result<Vec<Group>, String> {
    let v = gh::get(&format!("orgs/{org}/actions/runner-groups?per_page=100"))?;
    Ok(v["runner_groups"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|g| Group { id: g["id"].as_u64().unwrap_or(0), name: g["name"].as_str().unwrap_or("").into(), default: g["default"].as_bool().unwrap_or(false) })
        .collect())
}

pub fn move_to_group(org: &str, group_id: u64, runner_id: u64) -> Result<(), String> {
    gh::api("PUT", &format!("orgs/{org}/actions/runner-groups/{group_id}/runners/{runner_id}"), None).map(|_| ())
}

// ---------------------------------------------------------------- start / stop

#[cfg(windows)]
const HIDDEN_BODY: &str = "@echo off\r\nrem Written by Runner Manager: starts the runner without a window and keeps its console output.\r\ncd /d \"%~dp0\"\r\nif not exist \"_diag\" mkdir \"_diag\"\r\necho [%DATE% %TIME%] Runner Manager: start >> \"%~dp0_diag\\console.log\"\r\ncall \"%~dp0run.cmd\" >> \"%~dp0_diag\\console.log\" 2>&1\r\necho [%DATE% %TIME%] Runner Manager: runner ended >> \"%~dp0_diag\\console.log\"\r\n";

/// .path is the PATH from the registration; the runner's own service script reads it the same way.
#[cfg(not(windows))]
const HIDDEN_BODY: &str = r#"#!/bin/sh
# Written by Runner Manager: starts the runner and keeps its console output.
cd "$(dirname "$0")" || exit 1
mkdir -p _diag
if [ -f .path ]; then PATH=$(cat .path); export PATH; fi
# A systemd user unit starts with a bare PATH. If node or npm is missing, add what a login shell sees
# (nvm, volta, ~/.local/bin ...). Entries already in PATH keep their place.
if ! command -v node >/dev/null 2>&1 || ! command -v npm >/dev/null 2>&1; then
  lp=$(timeout 15 "${SHELL:-/bin/sh}" -lic 'printf "\n__RM_PATH__%s\n" "$PATH"' 2>/dev/null </dev/null | sed -n 's/^__RM_PATH__//p' | tail -n1)
  old_ifs=$IFS; IFS=:
  for d in $lp "$HOME/.local/bin"; do
    [ -n "$d" ] && [ -d "$d" ] || continue
    case ":$PATH:" in *":$d:"*) ;; *) PATH="$PATH:$d" ;; esac
  done
  IFS=$old_ifs; export PATH
fi
echo "[$(date)] Runner Manager: start" >> _diag/console.log
./run.sh >> _diag/console.log 2>&1
rc=$?
echo "[$(date)] Runner Manager: runner ended ($rc)" >> _diag/console.log
exit $rc
"#;

fn ensure_hidden_cmd(dir: &Path) -> Result<PathBuf, String> {
    let p = dir.join(HIDDEN_CMD);
    if std::fs::read_to_string(&p).ok().as_deref() != Some(HIDDEN_BODY) {
        std::fs::write(&p, HIDDEN_BODY).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    // keep the console log from growing without end
    let log = dir.join("_diag").join(CONSOLE_LOG);
    if std::fs::metadata(&log).map(|m| m.len() > 5 * 1024 * 1024).unwrap_or(false) {
        let _ = std::fs::rename(&log, dir.join("_diag").join("console.old.log"));
    }
    Ok(p)
}

#[cfg(windows)]
fn spawn_hidden(dir: &Path) -> Result<(), String> {
    let cmd = ensure_hidden_cmd(dir)?;
    let mut c = std::process::Command::new("cmd.exe");
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(sys::CREATE_NO_WINDOW | sys::CREATE_NEW_PROCESS_GROUP);
    }
    c.arg("/c").arg(&cmd).current_dir(dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    c.spawn().map_err(|e| trf("run.spawn_failed", &[("e", &e)]))?;
    Ok(())
}

/// In a session of its own, so the runner outlives this app.
#[cfg(not(windows))]
fn spawn_hidden(dir: &Path) -> Result<(), String> {
    let cmd = ensure_hidden_cmd(dir)?;
    let mut c = sys::hidden("setsid");
    c.arg("--fork").arg(&cmd).current_dir(dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // setsid itself ends at once
    c.status().map_err(|e| trf("run.spawn_failed", &[("e", &e)]))?;
    Ok(())
}

/// `force` matters on Linux only: there a process is asked to end first.
fn kill_dir_processes(dir: &Path, force: bool) -> usize {
    let procs: Vec<sys::Proc> = sys::processes().into_iter().filter(|p| sys::path_in(&p.path, dir)).collect();
    // the listener first, so run-helper.cmd sees exit code 1 and does not restart it
    let mut n = 0;
    for p in procs.iter().filter(|p| p.name.eq_ignore_ascii_case(LISTENER)) {
        n += sys::kill(p.pid, force) as usize;
    }
    for p in procs.iter().filter(|p| !p.name.eq_ignore_ascii_case(LISTENER)) {
        n += sys::kill(p.pid, force) as usize;
    }
    n
}

fn wait_until(mut f: impl FnMut() -> bool, secs: u64) -> bool {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while std::time::Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    f()
}

fn listener_alive(dir: &Path) -> bool {
    sys::processes().iter().any(|p| sys::path_in(&p.path, dir) && p.name.eq_ignore_ascii_case(LISTENER))
}

/// Ends the runner's processes and waits until the listener is gone.
fn end_processes(dir: &Path) {
    kill_dir_processes(dir, false);
    let _gone = wait_until(|| !listener_alive(dir), 8);
    #[cfg(not(windows))]
    if !_gone {
        kill_dir_processes(dir, true);
        wait_until(|| !listener_alive(dir), 3);
    }
}

#[cfg(windows)]
fn start_service(name: &str) -> Result<(), String> {
    sys::powershell_elevated(&format!("Start-Service -Name {}", ps_quote(name))).map(|_| ())
}
#[cfg(windows)]
fn stop_service(name: &str) -> Result<(), String> {
    sys::powershell_elevated(&format!("Stop-Service -Name {} -Force", ps_quote(name))).map(|_| ())
}
#[cfg(windows)]
fn start_task(name: &str) -> Result<(), String> {
    sys::powershell_ok(&format!("Start-ScheduledTask -TaskName {}", ps_quote(name))).map(|_| ())
}
#[cfg(windows)]
fn stop_task(name: &str) -> Result<(), String> {
    sys::powershell_ok(&format!("Stop-ScheduledTask -TaskName {}", ps_quote(name))).map(|_| ())
}

#[cfg(not(windows))]
fn start_service(_name: &str) -> Result<(), String> {
    Err(tr("linux.no_service"))
}
#[cfg(not(windows))]
fn stop_service(_name: &str) -> Result<(), String> {
    Err(tr("linux.no_service"))
}
#[cfg(not(windows))]
fn start_task(name: &str) -> Result<(), String> {
    systemctl_ok(&["start", name])
}
#[cfg(not(windows))]
fn stop_task(name: &str) -> Result<(), String> {
    systemctl_ok(&["stop", name])
}

pub fn start(dir: &Path) -> Result<String, String> {
    let st = system_state();
    let r = read_local(dir, &st, &sys::processes());
    if !r.configured {
        return Err(tr("run.not_registered"));
    }
    if r.running {
        return Ok(tr("run.already_running"));
    }
    match r.mode.as_str() {
        "service" => {
            let s = r.service.unwrap();
            start_service(&s.name)?;
            Ok(trf("run.service_started", &[("name", &s.name)]))
        }
        "logon" => {
            let t = r.task.unwrap();
            start_task(&t.name)?;
            if !wait_until(|| listener_alive(dir), 15) {
                // the task may be disabled or its action broken: start it directly instead
                spawn_hidden(dir)?;
            }
            Ok(tr("run.started_task"))
        }
        _ => {
            spawn_hidden(dir)?;
            wait_until(|| listener_alive(dir), 10);
            Ok(tr("run.started_hidden"))
        }
    }
}

pub fn stop(dir: &Path) -> Result<String, String> {
    let st = system_state();
    let r = read_local(dir, &st, &sys::processes());
    if let Some(s) = r.service.as_ref() {
        if s.state != "Stopped" {
            stop_service(&s.name)?;
        }
        return Ok(trf("run.service_stopped", &[("name", &s.name)]));
    }
    if let Some(t) = r.task.as_ref() {
        if t.state == "Running" {
            let _ = stop_task(&t.name);
        }
    }
    kill_dir_processes(dir, false);
    wait_until(|| !listener_alive(dir), 8);
    if listener_alive(dir) {
        kill_dir_processes(dir, true);
    }
    Ok(tr("run.stopped"))
}

// ---------------------------------------------------------------- start modes

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct ServiceOpts {
    /// "network" (NT AUTHORITY\NetworkService), "system" (LocalSystem) or "user"
    pub account: String,
    pub user: String,
    pub password: String,
    pub delayed: bool,
}

#[cfg(windows)]
fn register_logon_task(dir: &Path, folder: &str) -> Result<(), String> {
    ensure_hidden_cmd(dir)?;
    let script = format!(
        r#"
$dir = {dir}
$user = "$env:USERDOMAIN\$env:USERNAME"
$action = New-ScheduledTaskAction -Execute 'powershell.exe' -WorkingDirectory $dir -Argument ("-NoProfile -WindowStyle Hidden -Command ""& '" + $dir + "\{hidden}'""")
$trigger = New-ScheduledTaskTrigger -AtLogOn -User $user
$principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Limited
$settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) -MultipleInstances IgnoreNew
Register-ScheduledTask -TaskName {name} -Action $action -Trigger $trigger -Principal $principal -Settings $settings -Description ("Starts the self-hosted runner in " + $dir + " at sign-in (Runner Manager)") -Force | Out-Null
"#,
        dir = ps_quote(&dir.to_string_lossy()),
        hidden = HIDDEN_CMD,
        name = ps_quote(&task_name(folder)),
    );
    sys::powershell_ok(&script).map(|_| ())
}

#[cfg(windows)]
fn remove_task(name: &str) -> Result<(), String> {
    sys::powershell_ok(&format!(
        "$t = Get-ScheduledTask -TaskName {n} -ErrorAction SilentlyContinue\nif ($t) {{ Stop-ScheduledTask -TaskName {n} -ErrorAction SilentlyContinue; Unregister-ScheduledTask -TaskName {n} -Confirm:$false }}",
        n = ps_quote(name)
    ))
    .map(|_| ())
}

/// The C# that grants "Log on as a service" to an account (what config.cmd does for its service).
#[cfg(windows)]
const LSA_GRANT: &str = r#"
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Security.Principal;
public static class RmLsa {
  [StructLayout(LayoutKind.Sequential)] struct LSA_UNICODE_STRING { public ushort Length; public ushort MaximumLength; public IntPtr Buffer; }
  [StructLayout(LayoutKind.Sequential)] struct LSA_OBJECT_ATTRIBUTES { public int Length; public IntPtr RootDirectory; public IntPtr ObjectName; public uint Attributes; public IntPtr SecurityDescriptor; public IntPtr SecurityQualityOfService; }
  [DllImport("advapi32.dll")] static extern uint LsaOpenPolicy(IntPtr SystemName, ref LSA_OBJECT_ATTRIBUTES ObjectAttributes, int DesiredAccess, out IntPtr PolicyHandle);
  [DllImport("advapi32.dll")] static extern uint LsaAddAccountRights(IntPtr PolicyHandle, byte[] AccountSid, LSA_UNICODE_STRING[] UserRights, int CountOfRights);
  [DllImport("advapi32.dll")] static extern uint LsaClose(IntPtr PolicyHandle);
  [DllImport("advapi32.dll")] static extern int LsaNtStatusToWinError(uint status);
  public static void Grant(string account, string right) {
    var sid = (SecurityIdentifier)new NTAccount(account).Translate(typeof(SecurityIdentifier));
    byte[] b = new byte[sid.BinaryLength]; sid.GetBinaryForm(b, 0);
    var oa = new LSA_OBJECT_ATTRIBUTES(); IntPtr h;
    uint r = LsaOpenPolicy(IntPtr.Zero, ref oa, 0x00000800 | 0x00000010, out h);
    if (r != 0) throw new Exception("LsaOpenPolicy: " + LsaNtStatusToWinError(r));
    var s = new LSA_UNICODE_STRING(); s.Buffer = Marshal.StringToHGlobalUni(right); s.Length = (ushort)(right.Length * 2); s.MaximumLength = (ushort)(s.Length + 2);
    r = LsaAddAccountRights(h, b, new[] { s }, 1);
    Marshal.FreeHGlobal(s.Buffer); LsaClose(h);
    if (r != 0) throw new Exception("LsaAddAccountRights: " + LsaNtStatusToWinError(r));
  }
}
'@
"#;

pub fn service_name(scope: &Scope, runner_name: &str) -> String {
    let mut n = format!("actions.runner.{}.{}", scope.service_part(), runner_name);
    n.truncate(80);
    n
}

#[cfg(windows)]
fn install_service(dir: &Path, r: &LocalRunner, o: &ServiceOpts, start_now: bool) -> Result<String, String> {
    let scope = r.scope.as_ref().ok_or_else(|| tr("run.no_scope"))?;
    let name = service_name(scope, &r.name);
    let bin = dir.join("bin").join("RunnerService.exe");
    if !bin.is_file() {
        return Err(trf("run.file_missing", &[("path", &bin.display())]));
    }
    let (account, password, grant) = match o.account.as_str() {
        "system" => ("LocalSystem".to_string(), String::new(), String::new()),
        "user" => {
            let mut u = o.user.trim().to_string();
            if u.is_empty() {
                return Err(tr("run.need_user"));
            }
            if !u.contains('\\') && !u.contains('@') {
                u = format!(".\\{u}");
            }
            let acc_for_acl = if let Some(x) = u.strip_prefix(".\\") { format!("{}\\{x}", computer_name()) } else { u.clone() };
            let g = format!(
                "{LSA_GRANT}\n[RmLsa]::Grant({a}, 'SeServiceLogonRight')\n& icacls.exe {d} /grant ({a} + ':(OI)(CI)M') /T /Q | Out-Null\n",
                a = ps_quote(&acc_for_acl),
                d = ps_quote(&dir.to_string_lossy())
            );
            (u, o.password.clone(), g)
        }
        _ => (
            "NT AUTHORITY\\NetworkService".to_string(),
            String::new(),
            format!("& icacls.exe {} /grant '*S-1-5-20:(OI)(CI)M' /T /Q | Out-Null\n", ps_quote(&dir.to_string_lossy())),
        ),
    };
    let script = format!(
        r#"
$name = {name}
$old = Get-Service -Name $name -ErrorAction SilentlyContinue
if ($old) {{ if ($old.Status -ne 'Stopped') {{ Stop-Service -Name $name -Force }}; & sc.exe delete $name | Out-Null; Start-Sleep -Seconds 2 }}
{grant}
# RunnerService.exe logs to this event source; without it, it never starts the listener
# (config.cmd creates it, a service account may not)
if (-not (Test-Path 'HKLM:\SYSTEM\CurrentControlSet\Services\EventLog\Application\ActionsRunnerService')) {{ New-EventLog -LogName Application -Source ActionsRunnerService }}
New-Service -Name $name -BinaryPathName ('"' + {bin} + '"') -DisplayName {display} -Description 'Self-hosted GitHub Actions runner (Runner Manager)' -StartupType Automatic | Out-Null
$svc = Get-CimInstance Win32_Service -Filter ("Name='" + $name + "'")
$res = Invoke-CimMethod -InputObject $svc -MethodName Change -Arguments @{{ StartName = {account}; StartPassword = {password} }}
if ($res.ReturnValue -ne 0) {{ throw ({acc_err}.Replace('{{code}}', "$($res.ReturnValue)")) }}
{delayed}
& sc.exe failure $name reset= 86400 actions= restart/60000/restart/60000/restart/60000 | Out-Null
{start}
"#,
        name = ps_quote(&name),
        grant = grant,
        bin = ps_quote(&bin.to_string_lossy()),
        display = ps_quote(&format!("GitHub Actions Runner ({}.{})", scope.service_part(), r.name)),
        account = ps_quote(&account),
        acc_err = ps_quote(&tr("run.svc_account_failed")),
        password = if o.account == "user" { ps_quote(&password) } else { "$null".into() },
        delayed = if o.delayed { "& sc.exe config $name start= delayed-auto | Out-Null" } else { "" },
        start = if start_now { "Start-Service -Name $name" } else { "" },
    );
    sys::powershell_elevated(&script)?;
    let _ = std::fs::write(dir.join(".service"), &name);
    Ok(name)
}

#[cfg(windows)]
fn remove_service(dir: &Path, name: &str) -> Result<(), String> {
    sys::powershell_elevated(&format!(
        "$s = Get-Service -Name {n} -ErrorAction SilentlyContinue\nif ($s) {{ if ($s.Status -ne 'Stopped') {{ Stop-Service -Name {n} -Force }}; & sc.exe delete {n} | Out-Null }}",
        n = ps_quote(name)
    ))?;
    let _ = std::fs::remove_file(dir.join(".service"));
    Ok(())
}

/// The systemd user unit for "at sign-in". systemd reads % in paths as a placeholder.
#[cfg(not(windows))]
fn unit_text(dir: &Path, folder: &str, script: &Path) -> String {
    let path = |p: &Path| p.to_string_lossy().replace('%', "%%");
    let quoted = path(script).replace('\\', "\\\\").replace('"', "\\\"").replace('$', "$$");
    format!(
        "[Unit]\nDescription=GitHub Actions Runner {folder} (Runner Manager)\n\n[Service]\nWorkingDirectory={}\nExecStart=\"{quoted}\"\nRestart=on-failure\nRestartSec=60\n\n[Install]\nWantedBy=default.target\n",
        path(dir)
    )
}

#[cfg(not(windows))]
fn register_logon_task(dir: &Path, folder: &str) -> Result<(), String> {
    let script = ensure_hidden_cmd(dir)?;
    let units = unit_dir().ok_or_else(|| tr("linux.no_home"))?;
    let name = task_name(folder);
    std::fs::create_dir_all(&units).map_err(|e| format!("{}: {e}", units.display()))?;
    let file = units.join(&name);
    std::fs::write(&file, unit_text(dir, folder, &script)).map_err(|e| format!("{}: {e}", file.display()))?;
    systemctl_ok(&["daemon-reload"])?;
    systemctl_ok(&["enable", &name])
}

#[cfg(not(windows))]
fn remove_task(name: &str) -> Result<(), String> {
    let _ = systemctl(&["disable", "--now", name]);
    if let Some(units) = unit_dir() {
        let file = units.join(name);
        match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{}: {e}", file.display())),
            _ => {}
        }
    }
    let _ = systemctl(&["daemon-reload"]);
    Ok(())
}

#[cfg(not(windows))]
fn install_service(_dir: &Path, _r: &LocalRunner, _o: &ServiceOpts, _start_now: bool) -> Result<String, String> {
    Err(tr("linux.no_service"))
}

#[cfg(not(windows))]
fn remove_service(_dir: &Path, _name: &str) -> Result<(), String> {
    Err(tr("linux.no_service"))
}

/// Tears down whatever makes the runner start (task, service) and stops it.
fn teardown(dir: &Path, r: &LocalRunner) -> Result<(), String> {
    if let Some(t) = &r.task {
        remove_task(&t.name)?;
    }
    if let Some(s) = &r.service {
        remove_service(dir, &s.name)?;
    }
    end_processes(dir);
    Ok(())
}

fn apply_mode(dir: &Path, r: &LocalRunner, mode: &str, svc: &ServiceOpts, start_now: bool) -> Result<String, String> {
    match mode {
        "service" => install_service(dir, r, svc, start_now).map(|n| trf("run.mode_service", &[("name", &n)])),
        "logon" => {
            register_logon_task(dir, &r.folder)?;
            if start_now {
                start_task(&task_name(&r.folder))?;
                wait_until(|| listener_alive(dir), 15);
            }
            Ok(tr("run.mode_logon"))
        }
        _ => {
            if start_now {
                spawn_hidden(dir)?;
                wait_until(|| listener_alive(dir), 10);
            }
            Ok(tr("run.mode_manual"))
        }
    }
}

pub fn set_mode(dir: &Path, mode: &str, svc: &ServiceOpts, start_now: bool) -> Result<String, String> {
    let r = read_local(dir, &system_state(), &sys::processes());
    if !r.configured {
        return Err(tr("run.not_registered"));
    }
    teardown(dir, &r)?;
    apply_mode(dir, &r, mode, svc, start_now)
}

// ---------------------------------------------------------------- config.cmd

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' {
            if it.peek() == Some(&'[') {
                it.next();
                for d in it.by_ref() {
                    if d.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Runs config.cmd in a runner folder; its output goes to `progress` line by line. Arguments
/// listed in `secret_args` (tokens) are never echoed.
fn config_cmd(dir: &Path, args: &[String], progress: Progress) -> Result<(), String> {
    #[cfg(windows)]
    let mut c = {
        let mut c = sys::hidden("cmd.exe");
        c.arg("/c").arg(dir.join(CONFIG_SCRIPT));
        c
    };
    #[cfg(not(windows))]
    let mut c = sys::hidden(dir.join(CONFIG_SCRIPT));
    c.args(args).current_dir(dir);
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().map_err(|e| format!("{CONFIG_SCRIPT}: {e}"))?;
    let err = child.stderr.take();
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(mut e) = err {
            let _ = e.read_to_string(&mut s);
        }
        s
    });
    let mut last = Vec::new();
    if let Some(out) = child.stdout.take() {
        for line in BufReader::new(out).split(b'\n').map_while(Result::ok) {
            let l = strip_ansi(sys::decode(&line).trim_end());
            // skip the ASCII-art banner (lines framed by | and ----)
            let t = l.trim();
            if t.is_empty() || t.starts_with('|') || t.chars().all(|c| c == '-') {
                continue;
            }
            progress(&l);
            last.push(l);
            if last.len() > 20 {
                last.remove(0);
            }
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let err = strip_ansi(&err_thread.join().unwrap_or_default());
    for l in err.lines().filter(|l| !l.trim().is_empty()) {
        progress(l);
    }
    if status.success() {
        Ok(())
    } else {
        let tail: Vec<String> = err.lines().chain(last.iter().map(|s| s.as_str())).filter(|l| l.contains("Error") || l.contains("error") || l.contains("fail") || l.contains("Fehler")).map(|s| s.to_string()).collect();
        Err(if tail.is_empty() { trf("run.config_failed", &[("code", &status.code().unwrap_or(-1))]) } else { tail.join("\n") })
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct Registration {
    pub name: String,
    pub labels: Vec<String>,
    pub work: String,
    pub group: String,
    pub no_default_labels: bool,
    pub replace: bool,
    pub disable_update: bool,
    pub ephemeral: bool,
}

fn register(dir: &Path, scope: &Scope, reg: &Registration, progress: Progress) -> Result<(), String> {
    progress(&tr("run.p_reg_token"));
    let token = gh::runner_token(scope, "registration-token")?;
    let labels: Vec<&str> = reg.labels.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    let mut args = vec!["--unattended".to_string(), "--url".into(), scope.url(), "--token".into(), token, "--name".into(), reg.name.clone()];
    args.push("--work".into());
    args.push(if reg.work.trim().is_empty() { "_work".into() } else { reg.work.trim().to_string() });
    if !labels.is_empty() {
        args.push("--labels".into());
        args.push(labels.join(","));
    }
    if reg.no_default_labels {
        args.push("--no-default-labels".into());
    }
    if !reg.group.trim().is_empty() && scope.kind == "org" {
        args.push("--runnergroup".into());
        args.push(reg.group.trim().into());
    }
    if reg.replace {
        args.push("--replace".into());
    }
    if reg.disable_update {
        args.push("--disableupdate".into());
    }
    if reg.ephemeral {
        args.push("--ephemeral".into());
    }
    progress(&tr("run.p_registering"));
    config_cmd(dir, &args, progress)
}

fn unregister(dir: &Path, scope: &Scope, progress: Progress) -> Result<(), String> {
    progress(&tr("run.p_remove_token"));
    let token = gh::runner_token(scope, "remove-token")?;
    progress(&tr("run.p_unregistering"));
    config_cmd(dir, &["remove".into(), "--token".into(), token], progress)
}

pub fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 64 && n.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

pub fn valid_folder(n: &str) -> bool {
    !n.is_empty() && n.len() <= 64 && n != "." && n != ".." && n.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

// ---------------------------------------------------------------- runner package (zip, tar.gz on Linux)

#[derive(Serialize, Clone)]
pub struct Package {
    pub file: String,
    pub version: String,
    pub size: u64,
}

pub fn version_of_zip(name: &str) -> String {
    name.trim_start_matches(PKG_PREFIX).trim_end_matches(PKG_SUFFIX).to_string()
}

pub fn is_package_file(name: &str) -> bool {
    name.starts_with(PKG_PREFIX) && name.ends_with(PKG_SUFFIX)
}

fn cmp_versions(a: &str, b: &str) -> std::cmp::Ordering {
    let p = |s: &str| s.split('.').map(|x| x.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    p(a).cmp(&p(b))
}

pub fn local_packages(root: &Path) -> Vec<Package> {
    let mut v: Vec<Package> = std::fs::read_dir(root)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| {
                    let n = e.file_name().to_string_lossy().to_string();
                    is_package_file(&n).then(|| Package {
                        version: version_of_zip(&n),
                        size: e.metadata().map(|m| m.len()).unwrap_or(0),
                        file: n,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort_by(|a, b| cmp_versions(&b.version, &a.version));
    v
}

#[derive(Clone, Serialize)]
pub struct Latest {
    pub version: String,
    pub url: String,
    pub size: u64,
}

pub fn latest_package() -> Result<Latest, String> {
    let v = gh::get("repos/actions/runner/releases/latest")?;
    let asset = v["assets"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["name"].as_str().is_some_and(is_package_file)))
        .ok_or_else(|| tr("pkg.no_asset"))?;
    Ok(Latest {
        version: version_of_zip(asset["name"].as_str().unwrap_or("")),
        url: asset["browser_download_url"].as_str().unwrap_or("").into(),
        size: asset["size"].as_u64().unwrap_or(0),
    })
}

pub fn download_latest(root: &Path, progress: Progress) -> Result<PathBuf, String> {
    let l = latest_package()?;
    if !l.url.starts_with("https://github.com/actions/runner/releases/download/") {
        return Err(tr("pkg.bad_url"));
    }
    std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
    let target = root.join(format!("{PKG_PREFIX}{}{PKG_SUFFIX}", l.version));
    if target.is_file() && std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0) == l.size && l.size > 0 {
        progress(&trf("pkg.already", &[("version", &l.version)]));
        return Ok(target);
    }
    progress(&trf("pkg.downloading", &[("version", &l.version), ("mb", &(l.size / 1_048_576))]));
    let resp = ureq::get(&l.url).call().map_err(|e| trf("pkg.dl_failed", &[("e", &e)]))?;
    let part = root.join(format!("{PKG_PREFIX}{}{PKG_SUFFIX}.part", l.version));
    let mut f = std::fs::File::create(&part).map_err(|e| e.to_string())?;
    let mut rd = resp.into_reader();
    let mut buf = vec![0u8; 256 * 1024];
    let mut got: u64 = 0;
    let mut last_pct = 0;
    loop {
        let n = rd.read(&mut buf).map_err(|e| trf("pkg.dl_aborted", &[("e", &e)]))?;
        if n == 0 {
            break;
        }
        std::io::Write::write_all(&mut f, &buf[..n]).map_err(|e| e.to_string())?;
        got += n as u64;
        if l.size > 0 {
            let pct = got * 100 / l.size;
            if pct >= last_pct + 10 {
                last_pct = pct;
                progress(&format!("… {pct} %"));
            }
        }
    }
    drop(f);
    std::fs::rename(&part, &target).map_err(|e| e.to_string())?;
    progress(&tr("pkg.dl_done"));
    Ok(target)
}

#[cfg(windows)]
fn extract(zip_path: &Path, dir: &Path, progress: Progress) -> Result<(), String> {
    progress(&trf("pkg.extracting", &[("file", &zip_path.file_name().unwrap_or_default().to_string_lossy())]));
    let f = std::fs::File::open(zip_path).map_err(|e| e.to_string())?;
    let mut z = zip::ZipArchive::new(f).map_err(|e| trf("pkg.corrupt", &[("e", &e)]))?;
    for i in 0..z.len() {
        let mut e = z.by_index(i).map_err(|e| e.to_string())?;
        let Some(rel) = e.enclosed_name() else { continue };
        let out = dir.join(rel);
        if e.is_dir() {
            std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
        } else {
            if let Some(p) = out.parent() {
                std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
            }
            let mut w = std::fs::File::create(&out).map_err(|e| format!("{}: {e}", out.display()))?;
            std::io::copy(&mut e, &mut w).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// tar keeps the links and the x bits.
#[cfg(not(windows))]
fn extract(package: &Path, dir: &Path, progress: Progress) -> Result<(), String> {
    progress(&trf("pkg.extracting", &[("file", &package.file_name().unwrap_or_default().to_string_lossy())]));
    let mut c = sys::hidden("tar");
    c.arg("-xzf").arg(package).arg("-C").arg(dir);
    let o = sys::run(c, None)?;
    if o.ok {
        Ok(())
    } else {
        Err(trf("pkg.corrupt", &[("e", &o.text())]))
    }
}

// ---------------------------------------------------------------- create / edit / delete

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct CreateOpts {
    pub scope: Option<Scope>,
    pub folder: String,
    pub reg: Registration,
    pub mode: String,
    pub service: ServiceOpts,
    pub start: bool,
}

pub fn create(root: &Path, o: &CreateOpts, progress: Progress) -> Result<String, String> {
    let scope = o.scope.clone().ok_or_else(|| tr("create.need_scope"))?;
    if !scope.valid() {
        return Err(trf("create.bad_scope", &[("path", &scope.path)]));
    }
    if !valid_name(&o.reg.name) {
        return Err(tr("create.bad_name"));
    }
    if !valid_folder(&o.folder) {
        return Err(tr("create.bad_folder"));
    }
    std::fs::create_dir_all(root).map_err(|e| format!("{}: {e}", root.display()))?;
    let dir = root.join(&o.folder);
    if dir.exists() && std::fs::read_dir(&dir).map(|mut d| d.next().is_some()).unwrap_or(true) {
        return Err(trf("create.folder_exists", &[("path", &dir.display())]));
    }
    let zip = match local_packages(root).first() {
        Some(p) => root.join(&p.file),
        None => download_latest(root, progress)?,
    };
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let res = (|| {
        extract(&zip, &dir, progress)?;
        register(&dir, &scope, &o.reg, progress)
    })();
    if let Err(e) = res {
        progress(&tr("create.p_cleanup"));
        let _ = std::fs::remove_dir_all(&dir);
        return Err(e);
    }
    progress(&tr("create.p_registered"));
    let r = read_local(&dir, &system_state(), &sys::processes());
    let msg = apply_mode(&dir, &r, &o.mode, &o.service, o.start)?;
    progress(&msg);
    Ok(trf("create.done", &[("name", &o.reg.name)]))
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct EditOpts {
    pub reg: Registration,
    /// for a runner that runs as a service under a user account: its password again
    pub service: ServiceOpts,
}

/// Name, work folder, ephemeral and update settings live in the registration: changing one
/// means unregistering and registering again (GitHub has no rename). Labels alone change live.
pub fn reconfigure(dir: &Path, o: &EditOpts, progress: Progress) -> Result<String, String> {
    if !valid_name(&o.reg.name) {
        return Err(tr("create.bad_name"));
    }
    let r = read_local(dir, &system_state(), &sys::processes());
    let scope = r.scope.clone().ok_or_else(|| tr("run.not_registered"))?;
    let was_running = r.running;
    let mode = r.mode.clone();
    let mut svc = o.service.clone();
    if let Some(s) = &r.service {
        if svc.account.is_empty() {
            svc.account = match s.account.as_str() {
                "LocalSystem" => "system".into(),
                a if a.eq_ignore_ascii_case("NT AUTHORITY\\NetworkService") || a.eq_ignore_ascii_case("NT AUTHORITY\\NETWORK SERVICE") => "network".into(),
                a => {
                    svc.user = a.to_string();
                    "user".into()
                }
            };
        }
        svc.delayed = s.delayed;
        if svc.account == "user" && svc.password.is_empty() {
            return Err(tr("edit.need_password"));
        }
    }
    progress(&tr("edit.p_stopping"));
    if let Some(s) = &r.service {
        remove_service(dir, &s.name)?;
    }
    // systemd would start the runner again
    #[cfg(not(windows))]
    if let Some(t) = r.task.as_ref().filter(|t| t.state == "Running") {
        let _ = stop_task(&t.name);
    }
    end_processes(dir);
    unregister(dir, &scope, progress)?;
    if let Err(e) = register(dir, &scope, &o.reg, progress) {
        return Err(trf("edit.unregistered_now", &[("e", &e)]));
    }
    let r2 = read_local(dir, &system_state(), &sys::processes());
    if mode == "service" {
        install_service(dir, &r2, &svc, was_running)?;
    } else if was_running {
        if mode == "logon" {
            let _ = start_task(&task_name(&r2.folder));
            if !wait_until(|| listener_alive(dir), 15) {
                spawn_hidden(dir)?;
            }
        } else {
            spawn_hidden(dir)?;
        }
    }
    Ok(trf("edit.done", &[("name", &o.reg.name)]))
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct DeleteOpts {
    pub keep_folder: bool,
    /// delete locally (and on GitHub through the API) even when config.cmd remove fails
    pub force: bool,
}

pub fn delete(dir: &Path, o: &DeleteOpts, progress: Progress) -> Result<String, String> {
    let r = read_local(dir, &system_state(), &sys::processes());
    progress(&tr("del.p_teardown"));
    teardown(dir, &r)?;
    if r.configured {
        if let Some(scope) = &r.scope {
            if let Err(e) = unregister(dir, scope, progress) {
                if !o.force {
                    return Err(trf("del.force_hint", &[("e", &e)]));
                }
                progress(&trf("del.p_remove_failed", &[("e", &e)]));
                if r.agent_id > 0 {
                    progress(&tr("del.p_api"));
                    match delete_remote(scope, r.agent_id) {
                        Ok(()) => progress(&tr("del.p_api_ok")),
                        Err(e) => progress(&trf("del.p_api_failed", &[("e", &e)])),
                    }
                }
            }
        }
    }
    if !o.keep_folder {
        progress(&trf("del.p_deleting", &[("path", &dir.display())]));
        let mut last = String::new();
        let ok = wait_until(
            || match std::fs::remove_dir_all(dir) {
                Ok(()) => true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
                Err(e) => {
                    last = e.to_string();
                    kill_dir_processes(dir, true);
                    false
                }
            },
            10,
        );
        if !ok {
            return Err(trf("del.folder_failed", &[("e", &last)]));
        }
    }
    Ok(trf("del.done", &[("name", if r.name.is_empty() { &r.folder } else { &r.name })]))
}

/// Registers an existing, unregistered runner folder (e.g. after a failed edit).
pub fn register_existing(dir: &Path, scope: &Scope, reg: &Registration, progress: Progress) -> Result<String, String> {
    if !valid_name(&reg.name) {
        return Err(tr("common.bad_name"));
    }
    register(dir, scope, reg, progress)?;
    Ok(trf("reg.done", &[("name", &reg.name)]))
}

// ---------------------------------------------------------------- .env

pub fn read_env(dir: &Path) -> Vec<(String, String)> {
    std::fs::read_to_string(dir.join(".env"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let l = l.trim_start_matches('\u{feff}');
            if l.trim().is_empty() || l.trim_start().starts_with('#') {
                return None;
            }
            let (k, v) = l.split_once('=')?;
            Some((k.trim().to_string(), v.to_string()))
        })
        .collect()
}

pub fn write_env(dir: &Path, vars: &[(String, String)]) -> Result<(), String> {
    let mut s = String::new();
    for (k, v) in vars {
        let k = k.trim();
        if k.is_empty() {
            continue;
        }
        if !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.') {
            return Err(trf("env.bad_key", &[("key", &k)]));
        }
        if v.contains('\n') {
            return Err(trf("env.newline", &[("key", &k)]));
        }
        s.push_str(&format!("{k}={v}\n"));
    }
    std::fs::write(dir.join(".env"), s).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_sort() {
        let mut v = vec!["runner-10", "runner-2", "runner-1"];
        v.sort_by_key(|s| natural_key(s));
        assert_eq!(v, ["runner-1", "runner-2", "runner-10"]);
    }

    #[test]
    fn names() {
        assert!(valid_name("JOHNNY-runner-1"));
        assert!(!valid_name("a b"));
        assert!(!valid_name(""));
        assert!(valid_folder("runner-3"));
        assert!(!valid_folder(".."));
        assert!(!valid_folder("a\\b"));
    }

    #[test]
    fn service_names() {
        assert_eq!(service_name(&Scope::repo("o/r"), "PC-runner-1"), "actions.runner.o-r.PC-runner-1");
    }

    #[test]
    fn versions() {
        assert_eq!(version_of_zip(&format!("{PKG_PREFIX}2.338.2{PKG_SUFFIX}")), "2.338.2");
        assert_eq!(cmp_versions("2.338.2", "2.40.0"), std::cmp::Ordering::Greater);
    }

    #[test]
    fn version_from_log_line() {
        let t = "[2026-12-09 10:45:54Z INFO Listener] Runner is built for Windows\n[2026-12-09 10:45:54Z INFO Listener] Version: 2.338.2\n";
        assert_eq!(parse_logged_version(t).as_deref(), Some("2.338.2"));
        assert_eq!(parse_logged_version("nothing"), None);
    }

    #[test]
    fn ansi_is_stripped() {
        assert_eq!(strip_ansi("\u{1b}[32m√ Connected\u{1b}[0m"), "√ Connected");
    }

    #[test]
    fn env_roundtrip() {
        let d = std::env::temp_dir().join(format!("rm-env-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(".env"), "\u{feff}LANG=en_US.UTF-8\n# c\nA=b=c\n").unwrap();
        let v = read_env(&d);
        assert_eq!(v, vec![("LANG".into(), "en_US.UTF-8".into()), ("A".into(), "b=c".into())]);
        write_env(&d, &v).unwrap();
        assert_eq!(read_env(&d), v);
        assert!(write_env(&d, &[("bad key".into(), "x".into())]).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A made-up runner package goes through unpacking, registering, starting and stopping.
    #[cfg(not(windows))]
    #[test]
    fn a_linux_runner_runs() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("rm run {}", std::process::id())); // with spaces
        let (src, dir) = (d.join("src"), d.join("runner-1"));
        std::fs::create_dir_all(src.join("bin")).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy("/bin/sh", src.join("bin").join(LISTENER)).unwrap();
        let script = |name: &str, text: &str| {
            std::fs::write(src.join(name), text).unwrap();
            std::fs::set_permissions(src.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        script(CONFIG_SCRIPT, "#!/bin/sh\necho \"args: $*\"\n[ \"$1\" = bad ] && { echo 'An error' >&2; exit 1; }\nexit 0\n");
        script("run.sh", "#!/bin/sh\necho listening\n./bin/Runner.Listener -c \"sleep 60; true\"\n");
        let package = d.join(format!("{PKG_PREFIX}1.2.3{PKG_SUFFIX}"));
        let ok = std::process::Command::new("tar").arg("-czf").arg(&package).arg("-C").arg(&src).arg(".").status();
        assert!(ok.unwrap().success());
        assert_eq!(local_packages(&d)[0].version, "1.2.3");

        extract(&package, &dir, &|_| {}).unwrap();
        assert!(is_runner_dir(&dir));
        let lines = std::cell::RefCell::new(Vec::new());
        config_cmd(&dir, &["a b".into()], &|l| lines.borrow_mut().push(l.to_string())).unwrap();
        assert_eq!(*lines.borrow(), ["args: a b"]);
        assert_eq!(config_cmd(&dir, &["bad".into()], &|_| {}), Err("An error".into()));

        spawn_hidden(&dir).unwrap();
        assert!(wait_until(|| listener_alive(&dir), 5));
        assert!(read_local(&dir, &SystemState::default(), &sys::processes()).running);
        end_processes(&dir);
        assert!(!listener_alive(&dir));
        assert!(std::fs::read_to_string(dir.join("_diag").join(CONSOLE_LOG)).unwrap().contains("listening"));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The wrapper finds node/npm through the login shell when the unit's PATH is bare.
    #[cfg(not(windows))]
    #[test]
    fn wrapper_adds_login_shell_path() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("rm path {}", std::process::id()));
        let (dir, tools) = (d.join("runner-1"), d.join("nvm bin"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&tools).unwrap();
        let exec = |p: &Path, text: &str| {
            std::fs::write(p, text).unwrap();
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        exec(&tools.join("node"), "#!/bin/sh\n");
        exec(&tools.join("npm"), "#!/bin/sh\n");
        exec(&d.join("fake-shell"), &format!("#!/bin/sh\necho 'rc noise'\nprintf '\\n__RM_PATH__/usr/bin:{}\\n'\n", tools.display()));
        exec(&dir.join("run.sh"), "#!/bin/sh\ncommand -v npm >> _diag/found.txt\n");
        let script = ensure_hidden_cmd(&dir).unwrap();
        let st = std::process::Command::new(&script)
            .env("PATH", "/usr/bin:/bin")
            .env("SHELL", d.join("fake-shell"))
            .status()
            .unwrap();
        assert!(st.success());
        let found = std::fs::read_to_string(dir.join("_diag").join("found.txt")).unwrap();
        assert_eq!(found.trim(), tools.join("npm").to_string_lossy());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(not(windows))]
    #[test]
    fn unit_quotes_paths() {
        let u = unit_text(Path::new("/a b/100%"), "runner-1", Path::new("/a b/100%/run-hidden.sh"));
        assert!(u.contains("WorkingDirectory=/a b/100%%\nExecStart=\"/a b/100%%/run-hidden.sh\"\n"), "{u}");
    }

    #[test]
    fn next_free_folder() {
        let d = std::env::temp_dir().join(format!("rm-next-{}", std::process::id()));
        std::fs::create_dir_all(d.join("runner-1")).unwrap();
        std::fs::create_dir_all(d.join("runner-4")).unwrap();
        assert_eq!(next_folder(&d), "runner-5");
        let _ = std::fs::remove_dir_all(&d);
    }
}
