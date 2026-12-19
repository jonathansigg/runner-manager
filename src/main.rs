#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod gh;
mod i18n;
mod logs;
mod runners;
mod sys;
mod vars;

use gh::Scope;
use i18n::{tr, trf};
use serde::Serialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{AppHandle, Emitter};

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

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| e.to_string())?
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

fn emitter(app: &AppHandle, op: &str) -> impl Fn(&str) {
    let app = app.clone();
    let op = op.to_string();
    move |line: &str| {
        let _ = app.emit("op", json!({ "op": op, "line": line }));
    }
}

#[derive(Serialize)]
struct AppInfo {
    version: String,
    admin: bool,
    computer: String,
    user: String,
    config: config::AppConfig,
    exe: String,
}

#[cfg(windows)]
fn current_user() -> String {
    format!("{}\\{}", std::env::var("USERDOMAIN").unwrap_or_else(|_| runners::computer_name()), std::env::var("USERNAME").unwrap_or_default())
}

#[cfg(not(windows))]
fn current_user() -> String {
    std::env::var("USER").unwrap_or_default()
}

/// Opens a folder or address with the system's default handler.
fn open_external(target: impl AsRef<std::ffi::OsStr>) -> Result<(), String> {
    #[cfg(windows)]
    let mut c = std::process::Command::new("explorer.exe");
    #[cfg(not(windows))]
    let mut c = std::process::Command::new("xdg-open");
    c.arg(target).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    c.spawn().map(|_| ()).map_err(|e| e.to_string())
}

#[tauri::command]
fn app_info() -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION").into(),
        admin: sys::is_admin(),
        computer: runners::computer_name(),
        user: current_user(),
        config: config::load(),
        exe: sys::exe_path().to_string_lossy().into(),
    }
}

#[tauri::command]
async fn test_logon(user: String, password: String) -> Result<String, String> {
    #[cfg(windows)]
    return blocking(move || sys::test_logon(&user, &password, &runners::computer_name())).await;
    #[cfg(not(windows))]
    {
        let _ = (user, password);
        Err(tr("linux.unsupported"))
    }
}

#[tauri::command]
fn set_lang(lang: String) {
    i18n::set_lang(&lang);
}

#[tauri::command]
async fn gh_status() -> Result<gh::GhStatus, String> {
    blocking(|| Ok(gh::status())).await
}

#[tauri::command]
async fn list_local() -> Result<Vec<runners::LocalRunner>, String> {
    blocking(|| Ok(runners::list_local(&root()))).await
}

#[derive(Serialize)]
struct ScopeRunners {
    scope: Scope,
    runners: Vec<runners::RemoteRunner>,
    error: Option<String>,
}

/// GitHub's view of every scope a local runner belongs to plus the watched ones.
#[tauri::command]
async fn list_remote(scopes: Vec<Scope>) -> Result<Vec<ScopeRunners>, String> {
    blocking(move || {
        let mut all: Vec<Scope> = config::load().scopes;
        for s in scopes {
            if !all.contains(&s) {
                all.push(s);
            }
        }
        all.retain(|s| s.valid());
        let handles: Vec<_> = all
            .into_iter()
            .map(|s| std::thread::spawn(move || {
                let r = runners::list_remote(&s);
                match r {
                    Ok(runners) => ScopeRunners { scope: s, runners, error: None },
                    Err(e) => ScopeRunners { scope: s, runners: Vec::new(), error: Some(e) },
                }
            }))
            .collect();
        Ok(handles.into_iter().filter_map(|h| h.join().ok()).collect())
    })
    .await
}

#[tauri::command]
async fn runner_start(folder: String) -> Result<String, String> {
    blocking(move || runners::start(&runner_dir(&folder)?)).await
}

#[tauri::command]
async fn runner_stop(folder: String) -> Result<String, String> {
    blocking(move || runners::stop(&runner_dir(&folder)?)).await
}

#[tauri::command]
async fn runner_restart(folder: String) -> Result<String, String> {
    blocking(move || {
        let d = runner_dir(&folder)?;
        runners::stop(&d)?;
        std::thread::sleep(std::time::Duration::from_millis(800));
        runners::start(&d)
    })
    .await
}

#[tauri::command]
async fn set_mode(folder: String, mode: String, service: runners::ServiceOpts, start: bool) -> Result<String, String> {
    blocking(move || {
        let _g = BusyGuard::take()?;
        runners::set_mode(&runner_dir(&folder)?, &mode, &service, start)
    })
    .await
}

#[tauri::command]
async fn set_labels(scope: Scope, id: u64, labels: Vec<String>) -> Result<(), String> {
    blocking(move || runners::set_labels(&scope, id, &labels)).await
}

#[tauri::command]
async fn runner_groups(org: String) -> Result<Vec<runners::Group>, String> {
    blocking(move || runners::runner_groups(&org)).await
}

#[tauri::command]
async fn move_to_group(org: String, group_id: u64, runner_id: u64) -> Result<(), String> {
    blocking(move || runners::move_to_group(&org, group_id, runner_id)).await
}

#[tauri::command]
async fn create_runner(app: AppHandle, opts: runners::CreateOpts, op: String) -> Result<String, String> {
    blocking(move || {
        let _g = BusyGuard::take()?;
        let p = emitter(&app, &op);
        runners::create(&root(), &opts, &p)
    })
    .await
}

#[tauri::command]
async fn reconfigure_runner(app: AppHandle, folder: String, opts: runners::EditOpts, op: String) -> Result<String, String> {
    blocking(move || {
        let _g = BusyGuard::take()?;
        let p = emitter(&app, &op);
        runners::reconfigure(&runner_dir(&folder)?, &opts, &p)
    })
    .await
}

#[tauri::command]
async fn register_existing(app: AppHandle, folder: String, scope: Scope, reg: runners::Registration, op: String) -> Result<String, String> {
    blocking(move || {
        let _g = BusyGuard::take()?;
        let p = emitter(&app, &op);
        runners::register_existing(&runner_dir(&folder)?, &scope, &reg, &p)
    })
    .await
}

#[tauri::command]
async fn delete_runner(app: AppHandle, folder: String, opts: runners::DeleteOpts, op: String) -> Result<String, String> {
    blocking(move || {
        let _g = BusyGuard::take()?;
        let p = emitter(&app, &op);
        runners::delete(&runner_dir(&folder)?, &opts, &p)
    })
    .await
}

#[tauri::command]
async fn delete_remote(scope: Scope, id: u64) -> Result<(), String> {
    blocking(move || runners::delete_remote(&scope, id)).await
}

#[tauri::command]
async fn logs_list(folder: String) -> Result<Vec<logs::LogFile>, String> {
    blocking(move || Ok(logs::list(&runner_dir(&folder)?))).await
}

#[tauri::command]
async fn logs_tail(folder: String, file: String, max: u64) -> Result<logs::Tail, String> {
    blocking(move || logs::tail(&runner_dir(&folder)?, &file, max.clamp(4096, 8 * 1024 * 1024))).await
}

#[tauri::command]
fn env_read(folder: String) -> Result<Vec<(String, String)>, String> {
    Ok(runners::read_env(&runner_dir(&folder)?))
}

#[tauri::command]
fn env_write(folder: String, vars: Vec<(String, String)>) -> Result<(), String> {
    runners::write_env(&runner_dir(&folder)?, &vars)
}

#[tauri::command]
fn open_folder(folder: String) -> Result<(), String> {
    let d = if folder.is_empty() { root() } else { runner_dir(&folder)? };
    open_external(d)
}

#[tauri::command]
fn open_url(url: String) -> Result<(), String> {
    if !url.starts_with("https://github.com/") {
        return Err(tr("main.only_github"));
    }
    open_external(url)
}

#[tauri::command]
async fn suggestions() -> Result<Value, String> {
    blocking(|| {
        let repos = std::thread::spawn(gh::repo_list);
        let orgs = gh::org_list();
        Ok(json!({ "repos": repos.join().unwrap_or_default(), "orgs": orgs }))
    })
    .await
}

#[tauri::command]
fn create_defaults() -> Value {
    let r = root();
    let folder = runners::next_folder(&r);
    json!({
        "folder": folder,
        "name": format!("{}-{}", runners::computer_name(), folder),
        "packages": runners::local_packages(&r),
    })
}

#[tauri::command]
async fn packages() -> Result<Value, String> {
    blocking(|| {
        let local = runners::local_packages(&root());
        let latest = runners::latest_package();
        Ok(json!({
            "local": local,
            "latest": latest.as_ref().ok(),
            "latest_error": latest.err(),
        }))
    })
    .await
}

#[tauri::command]
async fn download_package(app: AppHandle, op: String) -> Result<String, String> {
    blocking(move || {
        let _g = BusyGuard::take()?;
        let p = emitter(&app, &op);
        runners::download_latest(&root(), &p).map(|f| f.to_string_lossy().to_string())
    })
    .await
}

#[tauri::command]
fn delete_package(file: String) -> Result<(), String> {
    if !(runners::is_package_file(&file) && !file.contains(['/', '\\'])) {
        return Err(tr("common.bad_file"));
    }
    std::fs::remove_file(root().join(file)).map_err(|e| e.to_string())
}

#[tauri::command]
fn save_config(cfg: config::AppConfig) -> Result<config::AppConfig, String> {
    let mut cfg = cfg;
    cfg.root = cfg.root.trim().trim_end_matches(['\\', '/']).to_string();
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

#[tauri::command]
async fn vars_list(scope: Scope) -> Result<Value, String> {
    blocking(move || {
        let s2 = scope.clone();
        let secrets = std::thread::spawn(move || vars::list_secrets(&s2));
        let variables = vars::list_variables(&scope);
        let secrets = secrets.join().map_err(|_| tr("common.error"))?;
        Ok(json!({
            "variables": variables.as_ref().ok(),
            "variables_error": variables.as_ref().err(),
            "secrets": secrets.as_ref().ok(),
            "secrets_error": secrets.as_ref().err(),
        }))
    })
    .await
}

#[tauri::command]
async fn var_set(scope: Scope, old_name: String, name: String, value: String, visibility: String) -> Result<(), String> {
    blocking(move || vars::set_variable(&scope, &old_name, &name, &value, &visibility)).await
}

#[tauri::command]
async fn var_delete(scope: Scope, name: String) -> Result<(), String> {
    blocking(move || vars::delete_variable(&scope, &name)).await
}

#[tauri::command]
async fn secret_set(scope: Scope, name: String, value: String, visibility: String) -> Result<(), String> {
    blocking(move || vars::set_secret(&scope, &name, &value, &visibility)).await
}

#[tauri::command]
async fn secret_delete(scope: Scope, name: String) -> Result<(), String> {
    blocking(move || vars::delete_secret(&scope, &name)).await
}

/// Starts this app again elevated (one UAC prompt), then the caller closes this window.
#[tauri::command]
fn restart_as_admin(app: AppHandle) -> Result<(), String> {
    #[cfg(not(windows))]
    {
        let _ = app;
        return Err(tr("linux.unsupported"));
    }
    #[cfg(windows)]
    restart_as_admin_windows(app)
}

#[cfg(windows)]
fn restart_as_admin_windows(app: AppHandle) -> Result<(), String> {
    let exe = sys::exe_path();
    sys::powershell_ok(&format!("Start-Process -FilePath {} -Verb RunAs", sys::ps_quote(&exe.to_string_lossy())))
        .map_err(|_| tr("sys.uac_cancelled"))?;
    app.exit(0);
    Ok(())
}

fn main() {
    i18n::set_lang(&config::load().lang);
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            app_info,
            set_lang,
            test_logon,
            gh_status,
            list_local,
            list_remote,
            runner_start,
            runner_stop,
            runner_restart,
            set_mode,
            set_labels,
            runner_groups,
            move_to_group,
            create_runner,
            reconfigure_runner,
            register_existing,
            delete_runner,
            delete_remote,
            logs_list,
            logs_tail,
            env_read,
            env_write,
            open_folder,
            open_url,
            suggestions,
            create_defaults,
            packages,
            download_package,
            delete_package,
            save_config,
            vars_list,
            var_set,
            var_delete,
            secret_set,
            secret_delete,
            restart_as_admin,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Runner Manager");
}
