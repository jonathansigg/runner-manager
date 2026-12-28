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
