//! What the UI can ask the backend to do. Everything here may block (gh, PowerShell, disk): call
//! it through `App::spawn`, `App::quick` or `App::run_op`, except where noted as fast.

use crate::gh::{self, Scope};
use crate::i18n::{tr, trf};
use crate::runners::{self, Progress};
use crate::{config, logs, sys, vars};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

/// One long job (create, edit, delete, start mode, download) at a time.
static BUSY: AtomicBool = AtomicBool::new(false);

struct BusyGuard;
impl BusyGuard {
    fn take() -> Result<BusyGuard, String> {
        if BUSY.swap(true, Ordering::SeqCst) {
            Err(tr("main.busy"))
        } else {
            Ok(BusyGuard)
        }
    }
}
impl Drop for BusyGuard {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::SeqCst);
    }
}

fn root() -> PathBuf {
    PathBuf::from(config::load().root)
}

/// A runner folder by name, always inside the runner root.
fn runner_dir(folder: &str) -> Result<PathBuf, String> {
    if !runners::valid_folder(folder) {
        return Err(tr("main.bad_folder"));
    }
    let d = root().join(folder);
    if !runners::is_runner_dir(&d) {
        return Err(trf("main.not_runner_dir", &[("path", &d.display())]));
    }
    Ok(d)
}

// ---------------------------------------------------------------- app

#[derive(Clone, Default)]
pub struct AppInfo {
    pub version: String,
    pub admin: bool,
    pub computer: String,
    pub user: String,
    pub exe: String,
}

#[cfg(windows)]
fn current_user() -> String {
    let domain = std::env::var("USERDOMAIN").unwrap_or_else(|_| runners::computer_name());
    format!("{domain}\\{}", std::env::var("USERNAME").unwrap_or_default())
}

#[cfg(not(windows))]
fn current_user() -> String {
    std::env::var("USER").unwrap_or_default()
}

/// Fast.
pub fn app_info() -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION").into(),
        admin: sys::is_admin(),
        user: current_user(),
        computer: runners::computer_name(),
        exe: sys::exe_path().to_string_lossy().into(),
    }
}

pub fn gh_status() -> Result<gh::GhStatus, String> {
    Ok(gh::status())
}

pub fn test_logon(user: &str, password: &str) -> Result<String, String> {
    sys::test_logon(user, password, &runners::computer_name())
}

/// Checks and cleans the settings and writes them. Fast. Use `App::save_config` to also apply them.
pub fn save_config(mut cfg: config::AppConfig) -> Result<config::AppConfig, String> {
    cfg.root = cfg.root.trim().trim_end_matches(std::path::is_separator).to_string();
    if cfg.root.is_empty() {
        return Err(tr("cfg.need_root"));
    }
    if !std::path::Path::new(&cfg.root).is_absolute() {
        return Err(tr("cfg.root_absolute"));
    }
    cfg.refresh_secs = cfg.refresh_secs.clamp(2, 300);
    let mut seen = Vec::new();
    for s in cfg.scopes.drain(..) {
        if !s.valid() {
            return Err(trf("create.bad_scope", &[("path", &s.path)]));
        }
        if !seen.contains(&s) {
            seen.push(s);
        }
    }
    cfg.scopes = seen;
    config::save(&cfg)?;
    Ok(cfg)
}

/// Starts this app again elevated (one UAC prompt). Close this window when it is `Ok`:
/// `app.quit = true`.
#[cfg(windows)]
pub fn restart_as_admin() -> Result<(), String> {
    let exe = sys::exe_path();
    sys::powershell_ok(&format!("Start-Process -FilePath {} -Verb RunAs", sys::ps_quote(&exe.to_string_lossy())))
        .map(|_| ())
        .map_err(|_| tr("sys.uac_cancelled"))
}

#[cfg(not(windows))]
pub fn restart_as_admin() -> Result<(), String> {
    Err(tr("linux.unsupported"))
}

#[cfg(windows)]
fn explorer(arg: impl AsRef<std::ffi::OsStr>) -> Result<(), String> {
    Command::new("explorer.exe").arg(arg).spawn().map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn explorer(arg: impl AsRef<std::ffi::OsStr>) -> Result<(), String> {
    let quiet = std::process::Stdio::null;
    let mut child = Command::new("xdg-open")
        .arg(arg)
        .stdin(quiet())
        .stdout(quiet())
        .stderr(quiet())
        .spawn()
        .map_err(|e| trf("sys.spawn_failed", &[("prog", &"xdg-open"), ("e", &e)]))?;
    // an ended child stays a zombie until someone waits for it
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// A runner's folder in the file manager; the runner root for "". Fast.
pub fn open_folder(folder: &str) -> Result<(), String> {
    explorer(if folder.is_empty() { root() } else { runner_dir(folder)? })
}

/// Fast.
pub fn open_url(url: &str) -> Result<(), String> {
    if !url.starts_with("https://github.com/") {
        return Err(tr("main.only_github"));
    }
    explorer(url)
}

// ---------------------------------------------------------------- lists

pub fn list_local() -> Result<Vec<runners::LocalRunner>, String> {
    Ok(runners::list_local(&root()))
}

#[derive(Clone)]
pub struct ScopeRunners {
    pub scope: Scope,
    pub runners: Vec<runners::RemoteRunner>,
    pub error: Option<String>,
}

/// GitHub's view of every scope a local runner belongs to plus the watched ones.
pub fn list_remote(scopes: Vec<Scope>) -> Result<Vec<ScopeRunners>, String> {
    let mut all: Vec<Scope> = config::load().scopes;
    for s in scopes {
        if !all.contains(&s) {
            all.push(s);
        }
    }
    all.retain(|s| s.valid());
    let handles: Vec<_> = all
        .into_iter()
        .map(|scope| {
            std::thread::spawn(move || match runners::list_remote(&scope) {
                Ok(runners) => ScopeRunners { scope, runners, error: None },
                Err(e) => ScopeRunners { scope, runners: Vec::new(), error: Some(e) },
            })
        })
        .collect();
    Ok(handles.into_iter().filter_map(|h| h.join().ok()).collect())
}

/// Repositories and organizations the user can pick from.
#[derive(Clone, Default)]
pub struct Suggestions {
    pub repos: Vec<String>,
    pub orgs: Vec<String>,
}

pub fn suggestions() -> Result<Suggestions, String> {
    let repos = std::thread::spawn(gh::repo_list);
    let orgs = gh::org_list();
    Ok(Suggestions { repos: repos.join().unwrap_or_default(), orgs })
}

// ---------------------------------------------------------------- runners

pub fn runner_start(folder: &str) -> Result<String, String> {
    runners::start(&runner_dir(folder)?)
}

pub fn runner_stop(folder: &str) -> Result<String, String> {
    runners::stop(&runner_dir(folder)?)
}

pub fn runner_restart(folder: &str) -> Result<String, String> {
    let d = runner_dir(folder)?;
    runners::stop(&d)?;
    std::thread::sleep(std::time::Duration::from_millis(800));
    runners::start(&d)
}

pub fn set_mode(folder: &str, mode: &str, service: &runners::ServiceOpts, start: bool) -> Result<String, String> {
    let _g = BusyGuard::take()?;
    runners::set_mode(&runner_dir(folder)?, mode, service, start)
}

pub fn set_labels(scope: &Scope, id: u64, labels: &[String]) -> Result<(), String> {
    runners::set_labels(scope, id, labels)
}

pub fn runner_groups(org: &str) -> Result<Vec<runners::Group>, String> {
    runners::runner_groups(org)
}

pub fn move_to_group(org: &str, group_id: u64, runner_id: u64) -> Result<(), String> {
    runners::move_to_group(org, group_id, runner_id)
}

pub fn delete_remote(scope: &Scope, id: u64) -> Result<(), String> {
    runners::delete_remote(scope, id)
}

pub fn create_runner(opts: &runners::CreateOpts, log: Progress) -> Result<String, String> {
    let _g = BusyGuard::take()?;
    runners::create(&root(), opts, log)
}

pub fn reconfigure_runner(folder: &str, opts: &runners::EditOpts, log: Progress) -> Result<String, String> {
    let _g = BusyGuard::take()?;
    runners::reconfigure(&runner_dir(folder)?, opts, log)
}

pub fn register_existing(folder: &str, scope: &Scope, reg: &runners::Registration, log: Progress) -> Result<String, String> {
    let _g = BusyGuard::take()?;
    runners::register_existing(&runner_dir(folder)?, scope, reg, log)
}

pub fn delete_runner(folder: &str, opts: &runners::DeleteOpts, log: Progress) -> Result<String, String> {
    let _g = BusyGuard::take()?;
    runners::delete(&runner_dir(folder)?, opts, log)
}

#[derive(Clone, Default)]
pub struct CreateDefaults {
    pub folder: String,
    pub name: String,
    pub packages: Vec<runners::Package>,
}

/// Fast.
pub fn create_defaults() -> CreateDefaults {
    let r = root();
    let folder = runners::next_folder(&r);
    CreateDefaults {
        name: format!("{}-{}", runners::computer_name(), folder),
        folder,
        packages: runners::local_packages(&r),
    }
}

// ---------------------------------------------------------------- logs, environment

pub fn logs_list(folder: &str) -> Result<Vec<logs::LogFile>, String> {
    Ok(logs::list(&runner_dir(folder)?))
}

pub fn logs_tail(folder: &str, file: &str, max: u64) -> Result<logs::Tail, String> {
    logs::tail(&runner_dir(folder)?, file, max.clamp(4096, 8 * 1024 * 1024))
}

/// Fast.
pub fn env_read(folder: &str) -> Result<Vec<(String, String)>, String> {
    Ok(runners::read_env(&runner_dir(folder)?))
}

/// Fast.
pub fn env_write(folder: &str, vars: &[(String, String)]) -> Result<(), String> {
    runners::write_env(&runner_dir(folder)?, vars)
}

// ---------------------------------------------------------------- runner package

#[derive(Clone)]
pub struct Packages {
    pub local: Vec<runners::Package>,
    pub latest: Result<runners::Latest, String>,
}

pub fn packages() -> Result<Packages, String> {
    Ok(Packages { local: runners::local_packages(&root()), latest: runners::latest_package() })
}

pub fn download_package(log: Progress) -> Result<String, String> {
    let _g = BusyGuard::take()?;
    runners::download_latest(&root(), log).map(|f| f.to_string_lossy().to_string())
}

/// Fast.
pub fn delete_package(file: &str) -> Result<(), String> {
    if !(runners::is_package_file(file) && !file.contains(['/', '\\'])) {
        return Err(tr("common.bad_file"));
    }
    std::fs::remove_file(root().join(file)).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- variables and secrets

#[derive(Clone)]
pub struct VarsData {
    pub variables: Result<Vec<vars::Variable>, String>,
    pub secrets: Result<Vec<vars::Secret>, String>,
}

pub fn vars_list(scope: &Scope) -> Result<VarsData, String> {
    let s2 = scope.clone();
    let secrets = std::thread::spawn(move || vars::list_secrets(&s2));
    let variables = vars::list_variables(scope);
    let secrets = secrets.join().map_err(|_| tr("common.error"))?;
    Ok(VarsData { variables, secrets })
}

/// `old_name` is "" for a new variable.
pub fn var_set(scope: &Scope, old_name: &str, name: &str, value: &str, visibility: &str) -> Result<(), String> {
    vars::set_variable(scope, old_name, name, value, visibility)
}

pub fn var_delete(scope: &Scope, name: &str) -> Result<(), String> {
    vars::delete_variable(scope, name)
}

pub fn secret_set(scope: &Scope, name: &str, value: &str, visibility: &str) -> Result<(), String> {
    vars::set_secret(scope, name, value, visibility)
}

pub fn secret_delete(scope: &Scope, name: &str) -> Result<(), String> {
    vars::delete_secret(scope, name)
}
