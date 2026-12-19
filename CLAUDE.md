# CLAUDE.md

Runner Manager: Windows-only Tauri 2 desktop app (Rust backend + plain HTML/JS UI) that manages
self-hosted GitHub Actions runners. All GitHub access goes through the `gh` CLI (must be installed
and signed in); tokens are never stored or shown. License: GPL-3.0-or-later.

## Commands

- Build: `cargo build --release` -> `target\release\runner-manager.exe` (single file, no installer)
- Test: `cargo test` (includes the i18n completeness checks)
- CI (`.github/workflows/ci.yml`) runs test + build on `windows-latest` for every push/PR.
- Release: push a tag `vX.Y.Z`; `release.yml` sets the Cargo.toml version from the tag, tests, builds
  and uploads `runner-manager.exe` + `.sha256` (fixed name so `releases/latest/download/` works).
- The app targets Windows (service/task/UAC code uses the `windows` crate); building or running on
  Linux/macOS is not supported.

## Architecture

- `src/main.rs`: Tauri entry. One `#[tauri::command]` per UI action, registered in
  `generate_handler!`. Long work runs via `blocking()` (off the UI thread); a `BusyGuard` limits
  concurrent mutations; `emitter()` streams progress events to the UI (`op` id).
- `src/runners.rs` (largest): local runner folders, start modes (manual / scheduled task at sign-in /
  Windows service), create/reconfigure/delete via the runner's `config.cmd`, package download.
- `src/gh.rs`: `gh` wrapper, `Scope` (repo or org), status check. `src/vars.rs`: Actions variables
  and secrets (secrets encrypted by `gh`). `src/logs.rs`: runner/worker/console log tailing.
- `src/sys.rs`: Windows helpers (PowerShell, elevation/UAC, process handling). `src/config.rs`:
  settings in `%APPDATA%\runner-manager\config.json` (runner root default `C:\actions-runner`).
- `src/i18n.rs`: backend messages (`tr`, `trf`).
- `ui/`: no build step, no framework. `index.html`, `app.js` (all UI logic, calls the backend through
  `window.__TAURI__` since `withGlobalTauri` is on), `style.css`, `i18n-core.js` (`t()`), `i18n.js`.
- `tauri.conf.json`: `frontendDist` is `ui`, bundling disabled (plain exe), CSP off.

## Conventions

- Five languages everywhere: de, en, es, fr, pt-BR. Every text is a row `"key": [de, en, es, fr, pt-BR]`
  in `ui/i18n.js` (UI) or `src/i18n.rs` (backend). A Rust test fails if a row is incomplete or if a
  `t("key")` used in `app.js` is missing. New user-visible text = new row in all five languages.
- Backend commands return `Result<T, String>`; error strings are localized via `tr`/`trf`.
- Never log or persist tokens, passwords or secret values.
- README keeps an AI disclaimer; keep it when editing.
