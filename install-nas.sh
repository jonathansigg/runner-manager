#!/usr/bin/env bash
# Installs Runner Manager (server mode) on a NAS / Docker host over SSH.
#   curl -fsSL https://raw.githubusercontent.com/jonathansigg/runner-manager/master/install-nas.sh | bash
#   ./install-nas.sh [--branch NAME] [--dir PATH]      ./install-nas.sh --update | --uninstall
# Needs: docker (with compose) and git. Asks for a web password and the maximum; the GitHub sign-in and the repository choice are in the web UI.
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
  (cd "$DIR" && $DC down)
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

# a missing or old .env (without the password) is completed; other lines stay
if ! grep -q '^RM_PASSWORD=.' .env 2>/dev/null; then
  printf 'Passwort für die Web-Oberfläche (Benutzer: admin), unsichtbar: '
  read -rs RM_PASSWORD </dev/tty; echo
  [ -n "$RM_PASSWORD" ] || { echo "Passwort nötig / password required" >&2; exit 1; }
  if [ ! -f .env ]; then
    printf 'Maximale Runner [3]: '; read -r MAXR </dev/tty
    printf 'Leerlauf-Timeout in Sekunden [300]: '; read -r IDLE </dev/tty
  fi
  umask 077
  touch .env
  grep -v '^RM_PASSWORD=' .env > .env.new || true
  echo "RM_PASSWORD=$RM_PASSWORD" >> .env.new
  grep -q '^RM_MAX_RUNNERS=' .env.new || echo "RM_MAX_RUNNERS=${MAXR:-3}" >> .env.new
  grep -q '^RM_IDLE_TIMEOUT=' .env.new || echo "RM_IDLE_TIMEOUT=${IDLE:-300}" >> .env.new
  mv .env.new .env
  echo ".env geschrieben (nur du darfst sie lesen) / written, mode 600"
fi

echo "Baue und starte (der erste Build dauert einige Minuten) / building and starting..."
$DC up -d --build
IP=$(hostname -I 2>/dev/null | awk '{print $1}')
echo "Fertig / done: http://${IP:-<nas-ip>}:8080  (Benutzer admin) - dort bei GitHub anmelden und Repos wählen"
