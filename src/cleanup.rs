//! Server mode: a look for what removed runners left behind, every few minutes and by the button.
//!
//! The loop (autoscale.rs) removes every runner itself; this finds what slipped through, e.g. while docker or
//! GitHub did not answer. It touches ended containers of ours, runners GitHub calls offline whose name is one
//! of ours and that have no container, and the tunnel's network when there is no tunnel. Never a running
//! container, a runner with a job, or a runner with another name. Cache volumes belong to caches.rs. The
//! runners' work folders go with the loop's next look (work.rs), which alone knows the ones just starting.

use crate::autoscale::{clear_ended, config, deregister, ended_long_ago, event, forgive, gh_runners, is_our_name, kick, list_containers, GhRunner};
use crate::history::store;
use crate::tunnel;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(600);
const FIRST: Duration = Duration::from_secs(60);
/// A name like ours that our history does not know may belong to another manager, whose runner is just
/// starting: it has to be offline for this long.
const STRANGER: Duration = Duration::from_secs(300);

#[derive(Debug, Default, Serialize)]
pub struct Report {
    /// Ended containers whose removal has begun.
    pub containers: usize,
    /// Runners taken off GitHub's list.
    pub runners: usize,
    pub networks: usize,
    pub errors: Vec<String>,
}

/// The runners of a target that are offline, without a job and without a container: (name, id). `offline` keeps
/// since when the ones our history does not know have been seen like that.
fn left_at_github(scope: &str, list: &HashMap<String, GhRunner>, containers: &HashSet<String>, knows: impl Fn(&str) -> bool, offline: &mut HashMap<String, Instant>, now: Instant) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    for (name, r) in list {
        if r.online || r.busy || containers.contains(name) || !is_our_name(scope, name) {
            offline.remove(name);
        } else if knows(name) || now.duration_since(*offline.entry(name.clone()).or_insert(now)) >= STRANGER {
            out.push((name.clone(), r.id));
        }
    }
    out.sort();
    out
}

pub fn run() -> Report {
    static OFFLINE: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);
    // one at a time
    let mut offline = OFFLINE.lock().unwrap_or_else(|e| e.into_inner());
    let offline = offline.get_or_insert_with(HashMap::new);
    let mut r = Report::default();
    forgive();
    match list_containers() {
        Ok(found) => {
            for f in found.into_iter().filter(ended_long_ago) {
                clear_ended(f);
                r.containers += 1;
            }
        }
        Err(e) => r.errors.push(format!("Docker: {e}")),
    }
    for s in config().scopes.iter().filter(|s| s.valid()) {
        // GitHub first: a runner has its container before it is in GitHub's list
        let looked = gh_runners(s).and_then(|(list, _)| Ok((list, list_containers()?.into_iter().map(|f| f.name).collect::<HashSet<_>>())));
        let (list, containers) = match looked {
            Ok(x) => x,
            Err(e) => {
                r.errors.push(format!("{}: {e}", s.path));
                continue;
            }
        };
        for (name, id) in left_at_github(&s.path, &list, &containers, |n| store().knows(n), offline, Instant::now()) {
            match deregister(s, id) {
                Ok(()) => {
                    offline.remove(&name);
                    r.runners += 1;
                    event("info", format!("{name}: bei GitHub abgemeldet / taken off GitHub's list (Aufräumen: offline und ohne Container / cleanup: offline and without a container)"));
                }
                Err(e) => r.errors.push(format!("{name}: {e}")),
            }
        }
    }
    match tunnel::clean_up() {
        Ok(true) => {
            r.networks += 1;
            event("info", "Tunnel-Netzwerk entfernt / tunnel network removed (Aufräumen: Tunnel ist aus / cleanup: the tunnel is off)");
        }
        Ok(false) => {}
        Err(e) => r.errors.push(format!("Tunnel: {e}")),
    }
    for e in &r.errors {
        event("warn", format!("Aufräumen / cleanup: {e}"));
    }
    kick();
    r
}

/// Starts the regular look.
pub fn start() {
    std::thread::spawn(|| {
        std::thread::sleep(FIRST);
        loop {
            run();
            std::thread::sleep(EVERY);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_dead_runners_with_our_names_leave_github() {
        let r = |id, online, busy| GhRunner { id, online, busy };
        let list: HashMap<String, GhRunner> = [
            ("rm-o-app-0000a1", r(1, false, false)),
            ("rm-o-app-0000a2", r(2, true, false)),
            ("rm-o-app-0000a3", r(3, false, true)),
            // has a container
            ("rm-o-app-0000a4", r(4, false, false)),
            // like ours, but not known here
            ("rm-o-app-0000a5", r(5, false, false)),
            // somebody else's
            ("rm-o-app-build", r(6, false, false)),
            ("rm-other-0000a1", r(7, false, false)),
            ("my-server", r(8, false, false)),
        ]
        .into_iter()
        .map(|(n, r)| (n.to_string(), r))
        .collect();
        let containers = HashSet::from(["rm-o-app-0000a4".to_string()]);
        let (mut offline, t) = (HashMap::new(), Instant::now());
        // the history may know anything: the name alone decides whether it is ours
        let mut look = |t| left_at_github("O/App", &list, &containers, |n| n != "rm-o-app-0000a5", &mut offline, t).into_iter().map(|(_, id)| id).collect::<Vec<_>>();
        assert_eq!(look(t), [1]);
        assert_eq!(look(t + STRANGER / 2), [1]);
        assert_eq!(look(t + STRANGER), [1, 5]);
    }
}
