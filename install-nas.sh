#!/usr/bin/env bash
# Installs Runner Manager (server mode) on a NAS / Docker host over SSH.
#   curl -fsSL https://raw.githubusercontent.com/jonathansigg/runner-manager/master/install-nas.sh | bash
#   ./install-nas.sh [--branch NAME] [--dir PATH]      ./install-nas.sh --update | --uninstall
# Needs: docker (with compose) and git. Asks for an optional web password and the maximum; the GitHub sign-in and the repository choice are in the web UI.
set -euo pipefail

BRANCH=master
REPO=https://github.com/jonathansigg/runner-manager.git
if [ -d /volume1 ]; then DIR=/volume1/docker/runner-manager; else DIR="$HOME/runner-manager"; fi
MODE=install
while [ $# -gt 0 ]; do
  case "$1" in
    --branch) BRANCH="$2"; shift 2;;
    --dir) DIR="$2"; shift 2;;
    --update) MODE=update; shift;;
    --uninstall) MODE=uninstall; shift;;
    *) echo "unknown option: $1" >&2; exit 2;;
  esac
done

command -v docker >/dev/null || { echo "docker fehlt / docker missing" >&2; exit 1; }
command -v git >/dev/null || { echo "git fehlt / git missing" >&2; exit 1; }
if docker compose version >/dev/null 2>&1; then DC="docker compose"
elif command -v docker-compose >/dev/null; then DC="docker-compose"
else echo "docker compose fehlt / docker compose missing" >&2; exit 1; fi
# a normal user may need sudo for the Docker socket
if ! docker info >/dev/null 2>&1; then
  command -v sudo >/dev/null && sudo docker info >/dev/null 2>&1 || { echo "Docker nicht erreichbar / Docker not reachable (sudo?)" >&2; exit 1; }
  DC="sudo $DC"
fi

if [ "$MODE" = uninstall ]; then
  [ -d "$DIR" ] || { echo "nichts unter $DIR / nothing in $DIR"; exit 0; }
  echo "Webhook in Benutzung? Dann zuerst in der Web-Oberfläche 'Stoppen und entfernen', sonst bleiben die Webhooks bei GitHub stehen / webhook in use? First press 'Stop and remove' in the web UI, or the webhooks stay at GitHub"
  # the tunnel is started by the manager, so compose does not know it
  D=${DC%%docker*}docker
  $D rm -f runner-manager-tunnel >/dev/null 2>&1 || true
  (cd "$DIR" && $DC down)
  $D network rm zz-runner-manager-tunnel >/dev/null 2>&1 || true
  echo "Container entfernt. Daten (Volume) und $DIR bleiben; mit '$DC down -v' im Ordner löschst du auch die Einstellungen."
  exit 0
fi

if [ -d "$DIR/.git" ]; then
  git -C "$DIR" fetch -q origin "$BRANCH"
  git -C "$DIR" checkout -q "$BRANCH"
  git -C "$DIR" reset -q --hard "origin/$BRANCH"
else
  mkdir -p "$(dirname "$DIR")"
  git clone -q --branch "$BRANCH" "$REPO" "$DIR"
fi
cd "$DIR"

if [ ! -f .env ]; then
  printf 'Passwort für die Web-Oberfläche (Benutzer: admin), leer = kein Login, unsichtbar: '
  read -rs RM_PASSWORD </dev/tty; echo
  printf 'Maximale Runner, Zahl oder auto [3]: '; read -r MAXR </dev/tty
  printf 'Leerlauf-Timeout in Sekunden [300]: '; read -r IDLE </dev/tty
  umask 077
  { echo "RM_PASSWORD=$RM_PASSWORD"; echo "RM_MAX_RUNNERS=${MAXR:-3}"; echo "RM_IDLE_TIMEOUT=${IDLE:-300}"; } > .env
  echo ".env geschrieben (nur du darfst sie lesen) / written, mode 600"
  [ -n "$RM_PASSWORD" ] || echo "Hinweis: ohne Passwort ist die Oberfläche für jeden im LAN offen / no password: the UI is open to your LAN"
fi

# the host port: kept from .env, else the first free one from 8080 up
if ! grep -q '^RM_PORT=.' .env; then
  PORT=8080
  while (exec 3<>/dev/tcp/127.0.0.1/$PORT) 2>/dev/null; do PORT=$((PORT+1)); done
  echo "RM_PORT=$PORT" >> .env
fi
# work folders of runners with Docker access: the same absolute path on the host and in the containers
if ! grep -q '^RM_HOST_WORK=.' .env; then
  case "$PWD" in
    *[!A-Za-z0-9/._@-]*) echo "Hinweis: $PWD enthält Zeichen, die Docker-Mounts stören; RM_HOST_WORK bleibt beim Standard / unusual characters in this path, RM_HOST_WORK keeps its default" ;;
    *) echo "RM_HOST_WORK=$PWD/work" >> .env ;;
  esac
fi
PORT=$(grep '^RM_PORT=' .env | tail -1 | cut -d= -f2)

# the image tag follows the branch: master -> latest, others -> the branch name with / as -
if [ "$BRANCH" = master ]; then TAG=latest; else TAG=$(echo "$BRANCH" | tr '/' '-' | tr 'A-Z' 'a-z'); fi
grep -v '^RM_TAG=' .env > .env.new || true; echo "RM_TAG=$TAG" >> .env.new; mv .env.new .env

echo "Hole das fertige Image / pulling the ready-made image..."
if $DC pull; then
  $DC up -d
else
  echo "Pull fehlgeschlagen. Ist das Paket privat? Einmalig: GitHub -> Profil -> Packages -> runner-manager -> Package settings -> Change visibility -> Public," >&2
  echo "oder: docker login ghcr.io -u <user> (Token mit read:packages). Ich baue es stattdessen lokal (dauert einige Minuten) / building locally instead..." >&2
  $DC up -d --build
fi
# the CLI: `runner-manager status|update|logs|...`
for B in /usr/local/bin "$HOME/.local/bin"; do
  mkdir -p "$B" 2>/dev/null && ln -sf "$DIR/runner-manager" "$B/runner-manager" 2>/dev/null && ln -sf "$DIR/runner-manager" "$B/runner-manager-update" 2>/dev/null && { echo "CLI: runner-manager / runner-manager-update (in $B; Update künftig: runner-manager update)"; case ":$PATH:" in *":$B:"*) ;; *) echo "Hinweis: $B ist nicht im PATH / not in PATH: export PATH=\"$B:\$PATH\"";; esac; break; }
done
if [ "${AUTO_UPDATE:-}" = 1 ] && [ -x "$DIR/runner-manager" ]; then "$DIR/runner-manager" auto-update on || true; fi
echo "Automatische Updates (alle 15 Min): runner-manager auto-update on / auto updates: runner-manager auto-update on"
IP=$(hostname -I 2>/dev/null | awk '{print $1}')
echo "Fertig / done: http://${IP:-<nas-ip>}:$PORT  (Benutzer admin)"
echo "Dort 'Sign in with GitHub' klicken, den Code auf https://github.com/login/device eingeben und Repos wählen / sign in there with the shown code, then pick repositories"
