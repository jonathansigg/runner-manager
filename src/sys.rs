//! Platform plumbing: hidden child processes, the process list, and on Windows PowerShell
//! (also elevated). Linux has its own small variants (/proc, kill).

use crate::i18n::trf;
#[cfg(windows)]
use crate::i18n::tr;
use std::io::Write;
use std::path::PathBuf;
#[cfg(windows)]
use std::path::Path;
use std::process::{Command, Stdio};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
pub const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// A command that never opens a console window.
pub fn hidden(program: impl AsRef<std::ffi::OsStr>) -> Command {
    #[cfg(windows)]
    {
        let mut c = Command::new(program);
        c.creation_flags(CREATE_NO_WINDOW);
        c
    }
    #[cfg(not(windows))]
    Command::new(program)
}

pub struct Output {
    pub ok: bool,
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    /// stdout and stderr together, trimmed: what a person would have seen in a console.
    pub fn text(&self) -> String {
        let mut s = self.stdout.trim_end().to_string();
        let e = self.stderr.trim();
        if !e.is_empty() {
            if !s.is_empty() {
                s.push('\n');
            }
            s.push_str(e);
        }
        s
    }
}

/// Runs a command hidden, optionally feeding `stdin`, and collects its output.
pub fn run(mut cmd: Command, stdin: Option<&[u8]>) -> Result<Output, String> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() });
    let prog = cmd.get_program().to_string_lossy().to_string();
    let mut child = cmd.spawn().map_err(|e| trf("sys.spawn_failed", &[("prog", &prog), ("e", &e)]))?;
    if let Some(data) = stdin {
        if let Some(mut si) = child.stdin.take() {
            let _ = si.write_all(data);
        }
    }
    let out = child.wait_with_output().map_err(|e| format!("{prog}: {e}"))?;
    Ok(Output {
        ok: out.status.success(),
        code: out.status.code().unwrap_or(-1),
        stdout: decode(&out.stdout),
        stderr: decode(&out.stderr),
    })
}

/// Console output is UTF-8 from modern tools, but cmd/sc may answer in the OEM code page:
/// fall back to Latin-1 so nothing panics and most text stays readable.
pub fn decode(b: &[u8]) -> String {
    match String::from_utf8(b.to_vec()) {
        Ok(s) => s,
        Err(_) => b.iter().map(|&c| c as char).collect(),
    }
}

#[cfg(windows)]
/// A string as a single-quoted PowerShell literal.
pub fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

#[cfg(windows)]
fn encoded(script: &str) -> String {
    use base64::Engine;
    let utf16: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    base64::engine::general_purpose::STANDARD.encode(utf16)
}

#[cfg(windows)]
const PS_PRELUDE: &str = "$ErrorActionPreference = 'Stop'\n$ProgressPreference = 'SilentlyContinue'\n[Console]::OutputEncoding = [Text.Encoding]::UTF8\n";

#[cfg(windows)]
/// Runs a PowerShell script hidden (Windows PowerShell 5.1, always present).
pub fn powershell(script: &str) -> Result<Output, String> {
    let mut c = hidden("powershell.exe");
    c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand"]);
    c.arg(encoded(&format!("{PS_PRELUDE}{script}")));
    run(c, None)
}

#[cfg(windows)]
pub fn powershell_ok(script: &str) -> Result<String, String> {
    let o = powershell(script)?;
    if o.ok {
        Ok(o.stdout)
    } else {
        Err(clean_ps_error(&o.text()))
    }
}

#[cfg(windows)]
/// PowerShell's error records carry position lines ("At line:3 char:1", "+ ~~~") that mean
/// nothing to a person: keep the message lines.
pub fn clean_ps_error(s: &str) -> String {
    let lines: Vec<&str> = s
        .lines()
        .map(|l| l.trim_end())
        .filter(|l| {
            let t = l.trim_start();
            !(t.starts_with("At line:")
                || t.starts_with("At ")
                    && t.contains(".ps1:")
                || t.starts_with('+')
                || t.starts_with("CategoryInfo")
                || t.starts_with("FullyQualifiedErrorId")
                || t.is_empty())
        })
        .collect();
    let out = lines.join("\n");
    if out.trim().is_empty() {
        s.trim().to_string()
    } else {
        out
    }
}

#[cfg(windows)]
/// True when this process runs elevated (as administrator).
/// "PC\name", ".\name" or "name@domain" -> (user, domain)
pub fn split_account(account: &str, computer: &str) -> (String, Option<String>) {
    let a = account.trim();
    match a.split_once('\\') {
        Some((d, u)) if d == "." || d.is_empty() => (u.to_string(), Some(computer.to_string())),
        Some((d, u)) => (u.to_string(), Some(d.to_string())),
        None if a.contains('@') => (a.to_string(), None),
        None => (a.to_string(), Some(computer.to_string())),
    }
}

#[cfg(windows)]
/// Checks a Windows account's password the way a service start would, without changing anything.
/// Ok(message) when user and password are right.
pub fn test_logon(account: &str, password: &str, computer: &str) -> Result<String, String> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{LogonUserW, LOGON32_LOGON_NETWORK, LOGON32_PROVIDER_DEFAULT};

    let (user, domain) = split_account(account, computer);
    if user.is_empty() {
        return Err(tr("logon.no_user"));
    }
    let u = HSTRING::from(user.as_str());
    let d = domain.as_deref().map(HSTRING::from);
    let p = HSTRING::from(password);
    let mut token = HANDLE::default();
    let res = unsafe {
        LogonUserW(
            &u,
            d.as_ref().map(|x| PCWSTR(x.as_ptr())).unwrap_or(PCWSTR::null()),
            &p,
            LOGON32_LOGON_NETWORK,
            LOGON32_PROVIDER_DEFAULT,
            &mut token,
        )
    };
    match res {
        Ok(()) => {
            unsafe {
                let _ = CloseHandle(token);
            }
            Ok(tr("logon.ok"))
        }
        Err(e) => {
            let code = (e.code().0 as u32) & 0xFFFF;
            match code {
                // the password is right, only this logon type is not allowed for the account
                1385 => Ok(tr("logon.ok")),
                1326 => Err(tr("logon.wrong")),
                1327 => Err(tr("logon.restricted")),
                1330 => Err(tr("logon.expired")),
                1331 => Err(tr("logon.disabled")),
                1909 => Err(tr("logon.locked")),
                _ => Err(trf("logon.failed", &[("code", &code)])),
            }
        }
    }
}

pub fn is_admin() -> bool {
    #[cfg(windows)]
    unsafe {
        windows::Win32::UI::Shell::IsUserAnAdmin().as_bool()
    }
    #[cfg(not(windows))]
    false
}

#[cfg(windows)]
/// Runs a PowerShell script with administrator rights: directly when this app is elevated,
/// otherwise through one UAC prompt. Returns the script's output.
pub fn powershell_elevated(script: &str) -> Result<String, String> {
    if is_admin() {
        return powershell_ok(script);
    }
    let dir = std::env::temp_dir().join("runner-manager");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let ps1 = dir.join(format!("elevated-{stamp}.ps1"));
    let out = dir.join(format!("elevated-{stamp}.out"));
    let inner = format!(
        "{PS_PRELUDE}try {{\n& {{\n{script}\n}} *>&1 | ForEach-Object {{ \"$_\" }} | Out-File -LiteralPath {o} -Encoding utf8\nexit 0\n}} catch {{\n\"$_\" | Out-File -LiteralPath {o} -Append -Encoding utf8\nexit 1\n}}\n",
        o = ps_quote(&out.to_string_lossy())
    );
    // a BOM so Windows PowerShell reads the file as UTF-8 (paths with umlauts)
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(inner.as_bytes());
    std::fs::write(&ps1, bytes).map_err(|e| e.to_string())?;
    let outer = format!(
        "try {{\n$p = Start-Process -FilePath powershell.exe -Verb RunAs -Wait -PassThru -WindowStyle Hidden -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-File',('\"' + {f} + '\"'))\nexit $p.ExitCode\n}} catch {{ Write-Output 'UAC_CANCELLED'; exit 1223 }}",
        f = ps_quote(&ps1.to_string_lossy())
    );
    let res = powershell(&outer);
    let text = std::fs::read(&out).map(|b| decode(&b)).unwrap_or_default();
    let text = text.trim_start_matches('\u{feff}').trim().to_string();
    let _ = std::fs::remove_file(&ps1);
    let _ = std::fs::remove_file(&out);
    let res = res?;
    if res.stdout.contains("UAC_CANCELLED") {
        return Err(tr("sys.uac_cancelled"));
    }
    if res.ok {
        Ok(text)
    } else {
        Err(if text.is_empty() {
            trf("sys.admin_failed", &[("code", &res.code)])
        } else {
            clean_ps_error(&text)
        })
    }
}

/// A running process whose executable lies in some folder.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Proc {
    pub pid: u32,
    pub name: String,
    pub path: String,
}

/// All processes whose image path we can read (our own user's, and others' when elevated).
#[cfg(windows)]
pub fn processes() -> Vec<Proc> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more {
            let name_len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            let name = String::from_utf16_lossy(&e.szExeFile[..name_len]);
            let pid = e.th32ProcessID;
            if pid != 0 {
                if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                    let mut buf = [0u16; 1024];
                    let mut len = buf.len() as u32;
                    if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok() {
                        out.push(Proc { pid, name: name.clone(), path: String::from_utf16_lossy(&buf[..len as usize]) });
                    }
                    let _ = CloseHandle(h);
                }
            }
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// Linux: every process whose /proc/<pid>/exe we may read (our own user's).
#[cfg(not(windows))]
pub fn processes() -> Vec<Proc> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir("/proc") else { return out };
    for e in rd.filter_map(|e| e.ok()) {
        let Some(pid) = e.file_name().to_string_lossy().parse::<u32>().ok() else { continue };
        let Ok(exe) = std::fs::read_link(e.path().join("exe")) else { continue };
        let name = exe.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        out.push(Proc { pid, name, path: exe.to_string_lossy().to_string() });
    }
    out
}

#[cfg(windows)]
pub fn path_in(path: &str, dir: &Path) -> bool {
    let p = path.to_lowercase().replace('/', "\\");
    let mut d = dir.to_string_lossy().to_lowercase().replace('/', "\\");
    if !d.ends_with('\\') {
        d.push('\\');
    }
    p.starts_with(&d)
}

/// Whole-folder prefix match (Path::starts_with compares components, so runner-10 is not runner-1).
#[cfg(not(windows))]
pub fn path_in(path: &str, dir: &std::path::Path) -> bool {
    std::path::Path::new(path).starts_with(dir)
}

/// Ends a process. Exit code 1 makes the runner's run-helper.cmd stop instead of restarting.
#[cfg(windows)]
pub fn kill(pid: u32) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    unsafe {
        match OpenProcess(PROCESS_TERMINATE, false, pid) {
            Ok(h) => {
                let ok = TerminateProcess(h, 1).is_ok();
                let _ = CloseHandle(h);
                ok
            }
            Err(_) => false,
        }
    }
}

#[cfg(not(windows))]
pub fn kill(pid: u32) -> bool {
    Command::new("kill").args(["-TERM", &pid.to_string()]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
}

pub fn exe_path() -> PathBuf {
    std::env::current_exe().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn quotes_powershell_literals() {
        assert_eq!(ps_quote("C:\\a b"), "'C:\\a b'");
        assert_eq!(ps_quote("it's"), "'it''s'");
    }

    #[cfg(not(windows))]
    #[test]
    fn path_in_matches_whole_folders_only_linux() {
        let d = std::path::Path::new("/home/u/actions-runner/runner-1");
        assert!(path_in("/home/u/actions-runner/runner-1/bin/Runner.Listener", d));
        assert!(!path_in("/home/u/actions-runner/runner-10/bin/Runner.Listener", d));
    }

    #[cfg(windows)]
    #[test]
    fn path_in_matches_whole_folders_only() {
        let d = Path::new("C:\\actions-runner\\runner-1");
        assert!(path_in("C:\\Actions-Runner\\runner-1\\bin\\Runner.Listener.exe", d));
        assert!(!path_in("C:\\actions-runner\\runner-10\\bin\\Runner.Listener.exe", d));
    }

    #[cfg(windows)]
    #[test]
    fn cleans_powershell_errors() {
        let raw = "Something went wrong\nAt line:3 char:1\n+ foo\n+ ~~~\n    + CategoryInfo : x\n";
        assert_eq!(clean_ps_error(raw), "Something went wrong");
    }
}
