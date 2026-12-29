#!/usr/bin/env bash
# Installs Runner Manager (server mode) on a NAS / Docker host over SSH.
#   curl -fsSL https://raw.githubusercontent.com/jonathansigg/runner-manager/master/install-nas.sh | bash
#   ./install-nas.sh [--branch NAME] [--dir PATH]      ./install-nas.sh --update | --uninstall
# Needs: docker (with compose) and git. Asks for the GitHub token, a web password and the targets.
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

if [ "$MODE" = install ] && [ ! -f .env ]; then
  printf 'GitHub-Token (Scope repo, bei Organisationen auch admin:org), Eingabe unsichtbar: '
  read -rs GH_TOKEN </dev/tty; echo
  printf 'Passwort für die Web-Oberfläche (Benutzer: admin), unsichtbar: '
  read -rs RM_PASSWORD </dev/tty; echo
  printf 'Repositories/Organisationen (owner/repo, kommagetrennt): '
  read -r RM_SCOPES </dev/tty
  printf 'Maximale Runner [3]: '; read -r MAXR </dev/tty
  printf 'Leerlauf-Timeout in Sekunden [300]: '; read -r IDLE </dev/tty
  [ -n "$GH_TOKEN" ] && [ -n "$RM_PASSWORD" ] || { echo "Token und Passwort sind nötig / required" >&2; exit 1; }
  umask 077
  { echo "GH_TOKEN=$GH_TOKEN"; echo "RM_PASSWORD=$RM_PASSWORD"; echo "RM_SCOPES=$RM_SCOPES"
    echo "RM_MAX_RUNNERS=${MAXR:-3}"; echo "RM_IDLE_TIMEOUT=${IDLE:-300}"; } > .env
  echo ".env geschrieben (nur du darfst sie lesen) / written, mode 600"
fi

echo "Baue und starte (der erste Build dauert einige Minuten) / building and starting..."
$DC up -d --build
IP=$(hostname -I 2>/dev/null | awk '{print $1}')
echo "Fertig / done: http://${IP:-<nas-ip>}:8080  (Benutzer admin)"
