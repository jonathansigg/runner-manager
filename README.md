# Runner Manager

An app for Windows and Linux for self-hosted **GitHub Actions runners**: create, edit, start, stop
and delete them, run them by hand, at sign-in or as a Windows service, see their labels and logs, and
manage the repository's or organization's Actions variables and secrets, all in one window.

Languages: Deutsch, English, Español, Français, Português (Brasil).

## Features

- **Runners** – every runner folder under the runner root (default `C:\actions-runner`,
  on Linux `~/actions-runner`; one sub-folder per runner: `runner-1`, `runner-2`, …) with its GitHub status
  (online / busy / offline), labels, version, repository or organization and start mode.
- **Create** – downloads the runner package if needed, registers the runner for a repository
  or organization (labels, work folder, runner group, ephemeral, auto-update) and starts it.
- **Edit** – labels change live on GitHub; name, work folder and other registration settings
  re-register the runner (GitHub cannot rename runners); org runners can move to another group.
- **Start modes** – *manual* (hidden, started from the app), *at sign-in* (a scheduled task, on Linux a systemd
  user unit; sees your user's tools such as `cargo`) or *Windows service* (Network service, Local system or a
  user account; not on Linux; one UAC prompt per change, or none when the app runs as administrator).
- **Logs** – the listener's `Runner_*.log`, the per-job `Worker_*.log`, the console output
  (`_diag\console.log`, kept when the app starts the runner) and the live step logs of the
  current job, with live follow, filter and highlighting.
- **Environment** – edit the runner's `.env` (variables for every job).
- **Variables & secrets** – list, create, edit and delete Actions variables; set and delete
  secrets (encrypted by `gh`) for any repository or organization.
- **Only on GitHub** – runners registered on GitHub without a folder on this PC; edit their
  labels or remove them.
- **Runner package** – shows the newest release and downloads it.

## Requirements

- Windows 10/11 (x64) and a GPU with DirectX 12 or Vulkan, or
- Linux (x64) with systemd, Wayland or X11, and a GPU with Vulkan
- [GitHub CLI](https://cli.github.com/) signed in with admin rights on the repositories or
  organizations: `winget install --id GitHub.cli -e` or your distribution's package, then `gh auth login`.
  Tokens stay inside `gh` and the app; they are never shown or saved.

## Install (Linux)

```
./install.sh              # builds, installs to ~/.local/bin and adds an app-menu entry (no sudo)
./install.sh --uninstall
```

## Server mode (NAS, Docker)

`runner-manager --serve` runs without a window: a web UI plus an autoscaler that starts GitHub runners
as Docker containers when jobs are waiting and removes them again when idle. Built for a NAS
(e.g. UGREEN UGOS), works on any Docker host.

- **Autoscaling** – every `poll_secs` it looks for queued jobs whose labels your runners can serve
  (`self-hosted` plus `linux`, the CPU architecture and your extra labels). Missing runners are started as
  ephemeral containers (one job each), never more than **max runners** in total. A runner that stays idle
  for the **idle timeout** is deregistered and removed; busy runners are never touched. Scale to zero.
  Jobs beyond the maximum wait in one list over all targets; a free place goes to the job that waits longest.
- **Web UI** – runners, waiting jobs, events, pause/resume, and all settings (targets, maximum, idle timeout,
  image, labels). The settings are kept in `/data/autoscale.json`.
- **Console and history** – each runner shows its state (starting, idle, busy, done, error), job, CPU and memory, and
  its console output. An ended container stays visible for 20 seconds (3 minutes after an error), then it is removed
  and listed in the history. Kept in `/data`: the newest 500 history entries (`history.json`) and the last 400 log
  lines of the newest 60 runners (`logs/`). Tokens are masked in everything shown and saved.
- **Settings per repository/organization** – each target can override maximum, idle timeout, labels and image, or be
  switched off (no new runners, idle ones still go). Empty = the global value; the global maximum always counts over
  all targets.
- **Profiles: what is installed in the runners** – the plain runner image has no Node.js, so e.g. `pnpm/action-setup`
  fails there with `spawn npm ENOENT`. Choose a profile per target instead: `node` (Node.js LTS, npm, pnpm, yarn through
  corepack, build tools), `rust` (stable, clippy, rustfmt), `python`, `node-rust`, or your own one: Debian/Ubuntu
  packages, shell commands (run as root while the image is built; begin with `apt-get update` if they use apt) and
  variables. No Dockerfile needed. The first waiting job builds the local image `rm-profile-<id>:<hash>` (a few minutes),
  the job waits until then; afterwards it is used until the profile changes. *Rebuild* takes the newest base image and
  tools. A failed build shows its log and is tried again after 10 minutes. A target's own image is what its profile builds on.
- **Cache per target** – each repository/organization has a volume `rm-cache-<owner>.<repo>`, mounted at `/cache` in its
  runners, for npm, pnpm, yarn, cargo, pip and the tools of the `setup-*` actions. The cleaner looks every hour: over
  the limit (10 GB, adjustable, also per target) it removes the folders not changed for longest, after 14 days without a runner the
  whole volume; never while a runner of the target runs. Everybody who can run a job in a repository can write to its
  cache: switch it off for targets that run code of strangers. With `rust` and `node-rust` the build output is in
  `/cache/target` (`$CARGO_TARGET_DIR`), not in `./target`; set `CARGO_TARGET_DIR: target` in the workflow if it expects it there.
- **Sign in without a token** – open the web UI → **Sign in with GitHub** → enter the shown code at
  <https://github.com/login/device>. The GitHub CLI in the container does the sign-in (scopes `repo`, `read:org`,
  `admin:org`) and keeps it in `/data/gh`, so it survives restarts and updates.
- **Security** – the UI is protected by HTTP Basic auth (`RM_PASSWORD`, user `admin` or `RM_USER`) ; an empty
  password means **no login at all**, so everyone in your LAN can reach it (and thereby start containers). Use it inside your LAN or behind a TLS reverse
  proxy: Basic auth is not encrypted on plain HTTP. The GitHub sign-in is stored unencrypted
  in the data volume (`/data/gh`, readable only for the container's user) and never shown; signing out removes it. As a fallback the web UI also takes a
  token (kept in `/data/token`, mode 600), and `GH_TOKEN` in the environment wins over both. Registration tokens go to the containers through their environment,
  never through a command line or a log. The manager needs the Docker socket (it is root on the host);
  runner jobs get it only if you switch on *Mount the Docker socket*.
- **Limits** – organizations: only the 10 most recently pushed repositories (or the list you give) are
  watched, to spare the GitHub API rate limit.

```
cp .env.example .env     # RM_PASSWORD (optional, empty = no login), RM_MAX_RUNNERS, RM_IDLE_TIMEOUT
docker compose pull && docker compose up -d   # CI publishes ghcr.io/jonathansigg/runner-manager; then open http://<host>:8080, "Sign in with GitHub", enter the code at
                         # github.com/login/device and pick the repositories
```

On a UGREEN NAS enable SSH (Control Panel → Terminal) and run `./install-nas.sh` (or the `curl … | bash` line in its
header): it asks for an optional password, the maximum and the idle timeout, writes `.env`, builds and starts the container; `--update` pulls
new code, `--uninstall` removes it. (A `.upk` for *Manual install* needs a UGREEN developer signature, so it is not offered.) `cargo build --release --no-default-features` builds the server binary
without the desktop window (the web UI's host port is `RM_PORT` in `.env`, default 8080; the script picks a free one); the default build has both, `--serve` picks the server.

## Build

```
cargo build --release
```

The app is `target\release\runner-manager.exe` (one file, no installer), on Linux
`target/release/runner-manager`. `cargo test` runs the
tests, including the check that every text exists in all five languages.

Texts live in `src/ui_texts.rs` (interface) and `src/i18n.rs` (backend messages): one row per key
with all five languages.

## AI disclaimer

Runner Manager was written with heavy help from an AI coding assistant (Claude) and reviewed and
tested by a human. It registers and removes runners, installs Windows services (with
administrator rights) and changes variables and secrets on GitHub. Check important changes and
use it at your own risk; the software comes without warranty (see the license).

## License

GPL-3.0-or-later
