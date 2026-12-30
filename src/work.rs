//! Server mode: the work folders of runners with the host's Docker.
//!
//! A job there that runs `docker run -v "$PWD:/x"` names a folder to the host's Docker, not to its own
//! container. So the runner works in a folder that has the same path inside and on the host:
//! `<root>/<runner>`. The root is RM_HOST_WORK; the manager's own container has it mounted at the same path
//! too, to remove what ended runners leave behind.

use crate::autoscale::{data_dir, event};
use crate::tunnel::own_container;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

/// An absolute path docker's `-v` takes as it is, and never a folder of the system itself.
fn valid(p: &str) -> bool {
    let parts: Vec<&str> = p.split('/').skip(1).collect();
    p.starts_with('/')
        && p.chars().all(|c| c.is_ascii_alphanumeric() || "/._-@".contains(c))
        && parts.len() >= 2
        && parts.iter().all(|s| !s.is_empty() && !s.chars().all(|c| c == '.'))
}

/// The root as it is set, whether it is there or not.
fn wanted() -> Result<PathBuf, String> {
    if cfg!(test) {
        return Err("test".into());
    }
    match std::env::var("RM_HOST_WORK").ok().map(|p| p.trim().trim_end_matches('/').to_string()).filter(|p| !p.is_empty()) {
        Some(p) if valid(&p) => Ok(p.into()),
        Some(p) => Err(format!("RM_HOST_WORK: ungültiger Pfad / invalid path: {p}")),
        None if own_container().is_some() => Err("RM_HOST_WORK ist nicht gesetzt / is not set".into()),
        // not in a container: every folder of ours is one of the host
        None => {
            let p = data_dir().join("work");
            let _ = std::fs::create_dir_all(&p);
            if p.to_str().is_some_and(valid) { Ok(p) } else { Err(format!("kein brauchbarer Pfad / not a usable path: {}", p.display())) }
        }
    }
}

/// The root, or why runners have to work without: read once, as neither the environment nor the mounts of a
/// running container change.
pub fn root() -> Result<&'static Path, &'static str> {
    static ROOT: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    let r = ROOT.get_or_init(|| {
        wanted().and_then(|p| {
            if p.is_dir() { Ok(p) } else { Err(format!("{} ist nicht eingebunden, docker-compose.yml aktualisieren / is not mounted, update docker-compose.yml", p.display())) }
        })
    });
    r.as_ref().map(PathBuf::as_path).map_err(String::as_str)
}

/// Lets a runner that is not root write into its folder and ask the host's Docker: the folder is made by the
/// manager, and the socket belongs to a group only the host knows. Returns the socket's group.
pub fn open_to_user(dir: Option<&Path>) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if let Some(d) = dir {
            let _ = std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o777));
        }
        // the same socket as on the host, with the same numbers
        std::fs::metadata("/var/run/docker.sock").ok().map(|m| m.gid())
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        None
    }
}

/// IPv4 before IPv6 for the runner's programs (glibc's order of addresses, else as it is by default). In the host's
/// network a runner has the host's IPv6 too, which docker's own network does not have; at home it is often half
/// broken, and what has an IPv6 address then hangs (registry.npmjs.org) while GitHub, which has none, works.
const ADDRESS_ORDER: &str = "precedence ::1/128 50\nprecedence ::/0 40\nprecedence 2002::/16 30\nprecedence ::/96 20\nprecedence ::ffff:0:0/96 100\n";

/// The file for the runner's `/etc/gai.conf`. In the root, because docker needs a path of the host.
pub fn address_order(root: &Path) -> Option<PathBuf> {
    let p = root.join("gai.conf");
    if std::fs::read_to_string(&p).ok().as_deref() != Some(ADDRESS_ORDER) {
        // a folder: docker makes one if the file was missing
        let _ = std::fs::remove_dir(&p);
        std::fs::write(&p, ADDRESS_ORDER).ok()?;
    }
    Some(p)
}

/// The folders under `root` that belong to runners that are gone. Nothing else is touched.
fn left_behind(root: &Path, prefix: &str, alive: &HashSet<&str>) -> Vec<PathBuf> {
    let Ok(list) = std::fs::read_dir(root) else { return Vec::new() };
    list.flatten()
        // not through a link
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with(prefix) && !alive.contains(n)))
        .map(|e| e.path())
        .collect()
}

/// Removes them in the background: a checkout with its packages can be hundreds of thousands of files.
pub fn clean(prefix: &str, alive: &HashSet<&str>) {
    static RUNNING: AtomicBool = AtomicBool::new(false);
    static SAID: AtomicBool = AtomicBool::new(false);
    let Ok(root) = root() else { return };
    let old = left_behind(root, prefix, alive);
    if old.is_empty() || RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        let mut n = 0;
        for p in old {
            // a container the job left running may still write there: again next time
            if let Err(e) = std::fs::remove_dir_all(&p) {
                if !SAID.swap(true, Ordering::SeqCst) {
                    event("warn", format!("{}: {e}", p.display()));
                }
            } else {
                n += 1;
            }
        }
        if n > 0 {
            event("info", format!("{n} Arbeitsordner gelöscht, Runner ist weg / {n} work folders deleted, their runner is gone"));
        }
        RUNNING.store(false, Ordering::SeqCst);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_folder_of_its_own_is_a_root() {
        for p in ["/opt/runner-manager/work", "/volume1/docker/runner-manager/work", "/volume1/@docker/w"] {
            assert!(valid(p), "{p}");
        }
        for p in ["", "/", "/opt", "work", "./work", "/opt/../etc", "/opt//x", "/opt/x:ro", "/opt/my work", "/a/$HOME", "C:\\x\\y"] {
            assert!(!valid(p), "{p}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn removes_the_folders_of_gone_runners_only() {
        let root = std::env::temp_dir().join(format!("rm-work-{}", std::process::id()));
        for d in ["rm-a-1/repo", "rm-a-2", "other"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("rm-file"), "").unwrap();
        std::os::unix::fs::symlink(root.join("other"), root.join("rm-link")).unwrap();
        assert_eq!(left_behind(&root, "rm-", &HashSet::from(["rm-a-2"])), [root.join("rm-a-1")]);
        assert!(left_behind(&root.join("none"), "rm-", &HashSet::new()).is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
