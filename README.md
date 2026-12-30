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
  (`self-hosted` plus `linux`, the CPU architecture, your extra labels and the label of a profile). Missing runners are started as
  ephemeral containers (one job each), never more than **max runners** in total. A runner that stays idle
  for the **idle timeout** is deregistered and removed; one with a job is never touched (see [below](#when-a-runner-is-removed)). Scale to zero.
  Jobs beyond the maximum wait in one list over all targets; a free place goes to the job that waits longest.
  Recommended maximum for repositories with many parallel jobs: 6-8, if CPU and memory allow it. Or let the manager choose it
  by the load of the server: *Auto*, see [below](#auto-as-many-runners-as-the-server-can-carry).
- **Web UI** – all jobs in a sidebar (running, waiting and finished ones with their result; filter by status or repository, a click opens the log), one rack per target that has runners, events, pause/resume, and all settings (targets, maximum, idle timeout,
  image, labels). The settings are kept in `/data/autoscale.json`.
- **Console and history** – each runner shows its state (starting, idle, busy, done, error, being removed), job, CPU and memory. A
  click opens the log of its job like GitHub shows it: steps with result and duration, the running one open, groups to fold, colours,
  search, times; *Raw* shows the plain console. GitHub hands out the log of a job only after its end, so the manager reads it in the
  runner's own files (`_diag/pages`); when that does not work, you see the console. An ended container stays visible for 20 seconds (3 minutes after an error), then it is removed
  and listed in the history, with the reason of its removal. Kept in `/data`: the newest 500 history entries (`history.json`) and the last 400 log
  lines of the newest 60 runners (`logs/`). Tokens are masked in everything shown and saved.
- **Settings per repository/organization** – each target can override maximum, idle timeout, labels and image, or be
  switched off (no new runners, idle ones still go). Empty = the global value; the global maximum always counts over
  all targets.
- **Profiles: what is installed in the runners** – the plain runner image has no Node.js, so e.g. `pnpm/action-setup`
  fails there with `spawn npm ENOENT`. Choose a profile per target instead: `node` (Node.js 24 LTS, npm, pnpm, yarn through
  corepack, build tools), `node-docker` (the same plus Docker CLI, buildx, compose), `rust` (stable, clippy, rustfmt), `python`, `node-rust`, `tauri` (Rust stable, Node.js 22, WebKitGTK 4.1, GTK 3), `go`, `java` (JDK 21, Maven, Gradle),
  `dotnet` (SDK LTS), `php` (with Composer), `ruby`, `flutter`, `docker` (CLI, buildx, compose; both
  need *Docker access*, see below), `playwright` (with browsers), `cpp` (GCC, Clang, CMake, Ninja, ccache), `android` (SDK, JDK 21; x86_64 only),
  or your own one: Debian/Ubuntu packages, shell commands (run as root while the image is built; begin with
  `apt-get update` if they use apt), variables and a check at the end. *Copy & edit* starts from a preset. No Dockerfile
  needed; every profile shows the one that is generated. The first waiting job builds the local image
  `rm-profile-<id>:<hash>` (a few minutes), the job waits until then; afterwards it is used until the profile changes.
  For an unchanged preset on the default runner image (x86_64) the manager first tries to pull the image CI has built from the same
  recipe (`ghcr.io/jonathansigg/runner-manager-profile-<id>:<hash>`) and builds only when there is none. *Rebuild* always builds
  here, with the newest base image and tools. A failed build shows its log and is tried again after 10 minutes. A
  target's own image is what its profile builds on.
- **Docker access, per target** – off by default. *Docker access* in the settings of a target mounts the host's Docker socket
  into its runners, so jobs can use `docker` and `docker compose`. **That is like root access to the NAS** for everyone who
  can run a workflow in that repository: they can read and change every container, volume and file of the host. Switch it on
  only for private repositories where you trust everybody involved, never for a public one (see the next point). *Defaults* (or `RM_MOUNT_DOCKER_SOCK=1` at the first start) sets it for all
  targets that do not decide for themselves.
  The job's containers run next to the runner, not inside it. So that workflows need no changes, these runners
  - are in the **network of the host** (`--network host`): ports published by `docker compose`, `docker run -p` or `services:`
    are at `localhost:<port>` (and still at `host.docker.internal:<port>`);
  - work in a folder with the **same path on the host** (`$RM_HOST_WORK/<runner>`), so `docker run -v "$PWD:/x"` and
    `./data:/data` in a compose file mean the checkout. The manager removes the folder after the runner. `RM_HOST_WORK` is
    an absolute path in `.env`; `install-nas.sh` sets it to its folder + `/work`, the default is `/opt/runner-manager/work`.

  Programs in these runners try IPv4 before IPv6 (`/etc/gai.conf`): the host's IPv6 often leads nowhere at home, and then
  installs hang while everything at github.com, which has no IPv6 address, works.

  The limits: jobs that run at the same time share the ports of the host, so two that publish 5432 collide, also with other
  programs of the NAS and the web UI's port. Use free ports (`-p 0:5432` and `docker compose port`), or set the maximum of the
  target to 1. A server a job starts on `0.0.0.0` can be reached from your LAN while it runs. Only the work folder has the
  same path: `/tmp`, `$HOME` and `/cache` of the runner are not folders of the host. `container:` jobs do not work, as GitHub's runner
  mounts its own program folder into them, which the host does not have. Containers a job leaves running stay and keep their ports: end with
  `docker compose down -v` in a step with `if: always()`.
- **Public repositories** – whoever forks one can open a pull request with workflows of their own, and those run in your runners. A
  public target has a badge and a warning, a red one if it also has Docker access. In the repository, under *Settings → Actions → General*,
  set *Approval for running fork pull request workflows from contributors* to *Require approval for all external contributors*, and leave
  Docker access off.
- **Webhook & Tunnel: jobs start at once** – instead of finding a waiting job at its next look, the manager can be told by
  GitHub. *Webhook* → *Sign in with Cloudflare* (with a domain) or *Set up* (without) does everything: it starts a [`cloudflared`](https://github.com/cloudflare/cloudflared) container, which
  gives the webhook an address on the internet without an open port in your router, and creates the webhook (event
  `workflow_job` only) at every active target. See [Webhook and tunnel](#webhook-and-tunnel).
- **Nothing waits in silence** – a target shows why a job gets no runner: a profile that is not built, labels nobody has, a
  runner that does not start (with the end of its output), a runner that does not reach GitHub or the npm registry, GitHub's rate limit, or an
  idle runner GitHub does not assign the job to (runner groups). If the manager itself waits for docker or GitHub for more than a minute, the page
  says for what. A job without new output for 10 minutes is told as an event with its last lines; it goes on.
- **Several profiles per target, chosen by label** – a target has one default profile and any number of others, each with
  a label for the workflow (the profile's id unless you change it). A job gets the profile whose label it asks for:

  ```yaml
  runs-on: [self-hosted, docker, node-rust]   # the profile with the label node-rust
  runs-on: self-hosted                        # the target's default profile
  runs-on: node-rust                          # also works: GitHub does not insist on self-hosted
  ```

  A runner is registered with the general labels plus the one of its profile, so GitHub never gives it a job that asks for
  another profile. Each profile gets the runners its own jobs need, the oldest waiting job first, within the target's and
  the global maximum; when all places are taken, an idle runner nobody waits for makes room. A job that asks for a
  profile the target does not have, or for two at once, starts nothing and is shown as an error at the target.
  GitHub's rule works the other way round, too: a job **without** a profile label may be taken by any idle runner of the
  target, also one of another profile. Put the label into `runs-on` wherever the profile matters.
- **Combined profiles** – a profile of your own can include others (presets or your own): their packages, commands and
  variables come first, in that order, each once. `node` + `go` in one image needs nothing else. For two profiles in one
  job, make a combined one and give it a label.
- **No runners from old settings** – when a target's profile, its recipe, a label, the image, the Docker socket or the cache
  switch changes, idle runners from before are deregistered and removed at the next check, also while paused. One
  that has a job finishes it first. (After an update from a version without this check, that applies to all runners once.)
- **Profiles of others** – *Search online* finds files named `runner-manager-profile.json` on GitHub and the entries of
  [`profiles/index.json`](profiles/index.json). See [Sharing a profile](#sharing-a-profile).
- **Cache per target** – each repository/organization has a volume `rm-cache-<owner>.<repo>`, mounted at `/cache` in its
  runners, for npm, pnpm, yarn, cargo, pip, Go, Maven, NuGet, Composer, Bundler, pub (Flutter), ccache, Nx and the tools of the
  `setup-*` actions. (Not Gradle: its cache cannot be shared by containers that run at the same time.) The cleaner looks every hour: over
  the limit (10 GB, adjustable, also per target) it removes the folders not changed for longest, after 14 days without a runner the
  whole volume; never while a runner of the target runs. Everybody who can run a job in a repository can write to its
  cache: switch it off for targets that run code of strangers. With `rust`, `node-rust` and `tauri` the build output is in
  `$CARGO_TARGET_DIR`, not in `./target`; set `CARGO_TARGET_DIR: target` in the workflow if it expects it there.
  Nx keeps an index next to its results that parallel jobs must not share, so each runner of a target gets a numbered folder
  (`/cache/nx/1`, `/cache/nx/2`, ...) and the next one with that number goes on with it.
- **pnpm and the tools of `setup-*`: a folder per parallel runner, too** – `/cache/pnpm/1`, `/cache/pnpm/2`, ... and
  `/cache/tools/1`, ... (`$RUNNER_TOOL_CACHE`). pnpm 11 has the index of its store in one SQLite file; while one install writes there, the others
  wait without a word. The store is set through the environment, which wins over `pnpm config set store-dir`, but not over
  `--store-dir`, nor (pnpm 10) over `storeDir` in `pnpm-workspace.yaml`; a store in `$RUNNER_TOOL_CACHE` is separate anyway. What
  npm, yarn and corepack download is still shared. Each place downloads everything once, and the cache needs room for it:
  about the size of the store and the tools times the maximum of runners.
  `node_modules` and the store are different mounts, so pnpm cannot link and **copies** each file (leave `package-import-method` as it
  is: on Btrfs it may then still share the blocks). So the disk under `RM_HOST_WORK` and the one with docker's volumes decide how long an install
  takes: put both on the fastest one, e.g. `RM_HOST_WORK=/volume1/docker/runner-manager/work` instead of the system's flash memory.
- **Rust: a build folder per parallel runner** – the runners of a target have such a place number for Rust, too: `/cache/rust/1`,
  `/cache/rust/2`, ... with `target` and `home` (`$CARGO_HOME`: unpacked sources, `cargo install`). Only what cargo downloads is shared,
  under cargo's own lock. (Before, all of it was shared, and one job tidying up broke another one: `could not execute process rustc ...
  No such file or directory`.) **The cache therefore grows with the number of runners at once**: a `target` often has several GB, so raise
  the target's limit (default 10 GB) to about that size times its maximum of runners, or lower the maximum. Each place starts cold once. Over the limit the
  cleaner also empties places no runner has at the moment while others work; places unused for 14 days go by themselves.
  [`Swatinem/rust-cache`](https://github.com/Swatinem/rust-cache) is mostly redundant here: it uploads and downloads what is on the disk already, looks
  for the build output in `./target` only, and deletes the unpacked sources after each job. Leave it out on these runners
  (`if: runner.environment == 'github-hosted'`).
- **Sign in without a token** – open the web UI → **Sign in with GitHub** → enter the shown code at
  <https://github.com/login/device>. The GitHub CLI in the container does the sign-in (scopes `repo`, `read:org`,
  `admin:org`, `admin:org_hook`; the last one is for the webhooks of organizations: sign in again if you did before it was added) and keeps it in `/data/gh`, so it survives restarts and updates.
- **Security** – the UI is protected by HTTP Basic auth (`RM_PASSWORD`, user `admin` or `RM_USER`) ; an empty
  password means **no login at all**, so everyone in your LAN can reach it (and thereby start containers). Use it inside your LAN or behind a TLS reverse
  proxy: Basic auth is not encrypted on plain HTTP. The GitHub sign-in is stored unencrypted
  in the data volume (`/data/gh`, readable only for the container's user) and never shown; signing out removes it. As a fallback the web UI also takes a
  token (kept in `/data/token`, mode 600), and `GH_TOKEN` in the environment wins over both. Registration tokens go to the containers through their environment,
  never through a command line or a log; so does the token of a tunnel (`/data/tunnel-token`, mode 600). The sign-in at Cloudflare is in `/data/cloudflare.json` (mode 600). The manager needs the Docker socket (it is root on the host);
  runner jobs get it only if you switch on *Docker access* for their target.
- **GitHub's rate limit** (5000 questions an hour) – the manager keeps what it knows about queued runs and looks at runs in progress
  only as often as the limit allows. When it is used up anyway (other programs of the account count too), the target says so.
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

### Auto: as many runners as the server can carry

*Settings → Maximum runners in total → Auto*, or `RM_MAX_RUNNERS=auto` for the first start. You set a minimum (default 1) and a
ceiling (default 8); the limit in between moves by one runner at a time. The header shows it with the reason, e.g. "Auto: 5 of max 8, CPU 43 %, no more needed".
The maximum of a target still counts below it.

The manager reads the host's `/proc/stat`, `/proc/loadavg` and `/proc/meminfo` every 5 seconds (a container sees the host's values there) and
decides every 30 seconds with the mean of that time:

| | When |
|---|---|
| One more | jobs wait that only the limit holds back, CPU below 60 %, at least 20 % (or 4 GB) of the memory available, load average at most 1.5 per core, and 60 seconds since the last change, 5 minutes if that was a step down |
| One less | CPU above 85 %, or less than 10 % (or 1 GB) of the memory available, for 60 seconds, and 60 seconds since the last change |
| No change | anything in between |

A lower limit never ends a job: it takes effect when idle runners go and when the next job ends. After a start of the manager the limit begins at
half the number of cores, or at the number of runners that are there. The thresholds are constants at the top of `src/load.rs`. Without a readable `/proc` the limit
stays where it began.

### When a runner is removed

The manager removes a runner by itself only if it is certain that it has no job. All of this must be true:

- GitHub's list could be read completely and does not say busy. An error, a used-up rate limit or an expired sign-in means
  "unknown", and the runner stays;
- no job process (`Runner.Worker`) runs in the container (`docker top`). If Docker does not answer, the runner stays;
- it was not seen with a job in the last 2 minutes;
- both are still true right before the removal, and GitHub accepts the deregistration (it refuses for a runner with a job).

A lower maximum works the same way: idle runners beyond it go at once, those with a job finish it, and nothing new starts until there are fewer.

Only *Stop* in the web UI ends a runner with a job, after a question. Removals happen in the background and are repeated until they succeed;
until then the runner shows *being removed* and keeps its place. **Events** has a line for each one with reason, state at GitHub, exit code
and duration. "Removed from outside" means that it was not the manager: a job with Docker access can remove other containers, too.

Runners have no limit for memory or CPU. If the host runs out of memory, the kernel may end a job; the history then says so.
Restarting or updating the manager does not touch runners, it goes on with them. Restarting Docker or the NAS does end their jobs.

**Clean up** (in the runners window, `./runner-manager cleanup`, and by itself every 10 minutes) removes what was left over: ended
containers of the manager, offline runners at GitHub with its names and without a container, work folders and unused networks of its own.
It never takes running runners, runners with other names, or caches.

### Webhook and tunnel

| | Your own domain | Quick tunnel |
|---|---|---|
| Needs | a domain in your Cloudflare account (the free plan is enough) | nothing |
| Address | `https://hooks.<your domain>`, fixed | `https://<random>.trycloudflare.com`, new at every start |
| Meant for | permanent use | trying it out: Cloudflare promises no availability |

- **Sign in with Cloudflare** – enter the host name, open the link, choose the domain and confirm. The manager then creates the tunnel
  (its only way in is `POST /hook` at that name), the DNS record and the webhooks, and keeps the tunnel running across restarts and updates.
  A DNS record that exists already is never changed. If the domain is not in the account yet, the window says so: add it at Cloudflare
  (*Add a site*), enter the two name servers at your registrar, *Check again*. While the name servers are not active, the manager looks
  every 5 minutes and goes on by itself.
- **An API token instead** – *Use an API token instead*, with the permissions *Account: Cloudflare Tunnel: Edit* and *Zone: DNS: Edit*.
  This is the narrower one: the sign-in is `cloudflared tunnel login`, and Cloudflare decides what its certificate may do.
- **What is kept** – the certificate's token or yours in `/data/cloudflare.json`, the tunnel's token in `/data/tunnel-token`, both mode 600, never
  shown or logged and never in a command line. **Remove tunnel + DNS** deletes the tunnel, the DNS record, the webhooks and these files. The
  sign-in's token itself stays valid at Cloudflare; delete it there (*My Profile → API Tokens*) if you do not need it any more.
- **Quick tunnel** – one click. The manager updates the webhooks after every change of the address.
- **Create the tunnel yourself** – in Cloudflare Zero Trust (*Networks → Tunnels*, type Cloudflared): enter
  `http://runner-manager-hook:8081` as the service of the public host name (the window shows the address), and paste the tunnel's token and the host
  name. **Enter only that service:** for such a tunnel, Cloudflare's settings decide what it leads to.
- **Test tunnel** – goes the whole way of an event and shows where it breaks off: the listener, `cloudflared`, the public address (looked up at
  a public name server, 1.1.1.1 or 8.8.8.8), a signed message through it, and a ping from GitHub for every webhook. GitHub gets an address only after
  the signed message has arrived through it (or after 2 minutes, should the manager not be able to ask from where it is): a
  name GitHub asks for too early can stay unknown to it for a while, and every delivery fails.
- **What is exposed** – only a listener of its own (port 8081, `RM_HOOK_PORT`), never the web UI. It answers `POST /hook` and gives a 404
  for everything else. The body may have 1 MB, too many requests are refused, and only requests with GitHub's HMAC-SHA256
  signature count, made with a random secret (`/data/webhook.json`, mode 600; never shown or logged). An event can only make the
  manager look for jobs; which runners start is decided as always.
- **How the tunnel gets there** – the manager creates the docker network `zz-runner-manager-tunnel` and joins it with the name
  `runner-manager-hook`; the container `runner-manager-tunnel` is in that network only. The listener opens its port only on the
  manager's address there, and the web UI answers nothing that comes in at that address. No port is published on the host, and
  `docker-compose.yml` needs no change. (Not in a container, or with `network_mode: host`: the listener is on `127.0.0.1` and the tunnel
  in the host's network.) If the manager does not recognise its own container, set `RM_CONTAINER` to its name.
- **Runners with Docker access** are in the network of the host, not in the tunnel's one. Their jobs could reach the
  listener like any program on the host, and are refused without the signature. (They are root on the host anyway.)
- **The regular check stays**, so a lost event or a tunnel that is down only costs time. Many events at once are
  combined, to spare GitHub's rate limit.
- **Rights** – the account must be an admin of the repository (owner of the organization). A fine-grained token needs *Webhooks: read
  and write*, a classic one for organizations `admin:org_hook`. What is missing is shown at the target.
- **Stop and remove** (*Remove tunnel + DNS* with your own domain) deletes the webhooks at GitHub, the container, the network, the token and the secret. Do that before you
  uninstall the manager.

### Sharing a profile

Put a file named `runner-manager-profile.json` into a public repository, in any folder:

```json
{
  "name": "Bun",
  "description": "Bun, the JavaScript runtime",
  "base": "myoung34/github-runner:latest",
  "apt": ["ca-certificates", "curl", "unzip"],
  "setup": [
    "export BUN_INSTALL=/opt/bun",
    "curl -fsSL https://bun.sh/install | bash"
  ],
  "env": { "PATH": "/opt/bun/bin:$PATH" },
  "verify": "bun --version"
}
```

| Field | Meaning |
|---|---|
| `name` | Required. Up to 80 characters; the profile's id is made from it. |
| `description` | Up to 500 characters. |
| `base` | The image it builds on. Leave it out for the runner image of the settings. |
| `apt` | Debian/Ubuntu packages, up to 200. |
| `setup` | Shell commands, run as root. The entries are the lines of **one** bash script (`-e -o pipefail`), so an `export` or `cd` also counts for the next entry. 8 KB in total. |
| `env` | Variables of the image, up to 100. A `PATH` must contain `$PATH`; elsewhere `$` is a plain character. |
| `verify` | Shell commands run last, up to 2 KB: when they fail, the build fails. |

The file may have 64 KB. Unknown fields, invisible characters and anything the limits above exclude are refused.

**Importing runs a stranger's commands as root in a Docker build on your server.** So the web UI first shows the whole
file; the import is bound to the SHA-256 of what was shown and is refused when the file has changed since. The profile
keeps its source and checksum. It is never built by itself, not even for a waiting job, until you press *Build now* once.

To get a profile into the recommended list, add it to `profiles/index.json` with a pull request (`repo` and `path`, or
`preset` for a built-in one).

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
