#!/bin/sh
# Installs or updates qgate from Docker Hub. No clone, no build:
#   curl -fsSL https://raw.githubusercontent.com/dinhson22121/q-gate/main/install.sh | sh
# Run it again to update. qgate.env is never overwritten.
set -eu

REPO_RAW=https://raw.githubusercontent.com/dinhson22121/q-gate
QGATE_REF=${QGATE_REF:-main}
QGATE_HOME=${QGATE_HOME:-$HOME/.qgate}
HEALTH_INTERVAL_SECS=2
HEALTH_ATTEMPTS=300
PROGRESS_EVERY_ATTEMPTS=15

log() {
  printf '%s\n' "$*"
}

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

compose() {
  docker compose -f "$QGATE_HOME/compose.yml" --env-file "$QGATE_HOME/qgate.env" "$@"
}

# Value of KEY in qgate.env (last assignment wins), without surrounding quotes; empty when unset.
env_value() {
  sed -n "s/^$1=//p" "$QGATE_HOME/qgate.env" | tail -n 1 | sed -e 's/^"\(.*\)"$/\1/' -e "s/^'\(.*\)'$/\1/"
}

# Sets KEY=VALUE in env file FILE. The value travels in the environment, not in argv, so a token never shows in ps.
set_env_value() {
  KEY="$2" VALUE="$3" awk '
    BEGIN { key = ENVIRON["KEY"]; value = ENVIRON["VALUE"]; done = 0 }
    index($0, key "=") == 1 { print key "=" value; done = 1; next }
    { print }
    END { if (!done) print key "=" value }
  ' "$1" >"$1.new"
  chmod 600 "$1.new"
  mv "$1.new" "$1"
}

check_prerequisites() {
  command -v curl >/dev/null 2>&1 || die "curl not found. Install curl and run again."
  command -v docker >/dev/null 2>&1 || die "docker not found. Install Docker Desktop (macOS, Windows with WSL 2) or Docker Engine (Linux)."
  docker compose version >/dev/null 2>&1 || die "'docker compose' not found. Install the Compose plugin (Docker Desktop includes it)."
  docker info >/dev/null 2>&1 || die "cannot reach the Docker daemon. Start Docker, and on Linux make sure your user may use it (docker group)."
  [ "$(id -u)" -ne 0 ] || die "run as your normal user, not root: the qgate container runs as your user id."
}

fetch() {
  curl --proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL "$REPO_RAW/$QGATE_REF/$1" -o "$QGATE_HOME/$2.tmp" || die "could not download $1 from $QGATE_REF"
  mv "$QGATE_HOME/$2.tmp" "$QGATE_HOME/$2"
}

# Reads from the terminal even when the script came through a pipe (curl | sh). Prompt goes to stderr.
ask_repos_path() {
  default=${REPOS_PATH:-$HOME/Projects}
  answer=
  if [ -t 0 ]; then
    printf 'Folder that contains your git repositories [%s]: ' "$default" >&2
    read -r answer || answer=
  elif (exec </dev/tty) 2>/dev/null; then
    printf 'Folder that contains your git repositories [%s]: ' "$default" >&2
    read -r answer </dev/tty || answer=
  fi
  answer=${answer:-$default}
  case $answer in
    "~"/*) answer=$HOME/${answer#"~/"} ;;
  esac
  printf '%s' "$answer"
}

# Validates the input first, builds the file under a tmp name and moves it into place only when complete.
create_env_file() {
  umask 077
  repos=$(ask_repos_path)
  [ -d "$repos" ] || die "'$repos' is not a folder. Create it, or set REPOS_PATH and run again."
  tmp="$QGATE_HOME/qgate.env.tmp"
  trap 'rm -f "$tmp"' EXIT
  cp "$QGATE_HOME/qgate.env.example" "$tmp"
  set_env_value "$tmp" REPOS_PATH "$repos"
  set_env_value "$tmp" REVIEWS_PATH "$QGATE_HOME/reviews"
  set_env_value "$tmp" PLAYWRIGHT_EVIDENCE_PATH "$QGATE_HOME/evidence"
  set_env_value "$tmp" QGATE_UID "$(id -u)"
  set_env_value "$tmp" QGATE_GID "$(id -g)"
  if [ -n "${QGATE_VERSION:-}" ]; then
    set_env_value "$tmp" QGATE_VERSION "$QGATE_VERSION"
  fi
  if [ -n "${CLAUDE_CODE_OAUTH_TOKEN:-}" ]; then
    set_env_value "$tmp" CLAUDE_CODE_OAUTH_TOKEN "$CLAUDE_CODE_OAUTH_TOKEN"
  fi
  mv "$tmp" "$QGATE_HOME/qgate.env"
  trap - EXIT
  log "created $QGATE_HOME/qgate.env (mode 600)"
  if [ -z "${CLAUDE_CODE_OAUTH_TOKEN:-}" ]; then
    log "Claude token not set. On a machine logged in to your Claude subscription run 'claude setup-token',"
    log "then put the printed value after CLAUDE_CODE_OAUTH_TOKEN= in $QGATE_HOME/qgate.env and run this installer again."
  fi
}

# Bind-mounted host folders must exist before `up`, or Docker creates them as root.
prepare_host_dirs() {
  repos=$(env_value REPOS_PATH)
  [ -n "$repos" ] && [ -d "$repos" ] || die "REPOS_PATH in $QGATE_HOME/qgate.env must be an existing folder (got '$repos')."
  reviews=$(env_value REVIEWS_PATH)
  evidence=$(env_value PLAYWRIGHT_EVIDENCE_PATH)
  mkdir -p "${reviews:-$QGATE_HOME/reviews}" "${evidence:-$QGATE_HOME/evidence}" "$QGATE_HOME/config"
}

# The first start installs toolchains before the dashboard comes up, so /healthz can take minutes.
# A timeout is a warning, not a failure: the containers keep starting.
wait_healthy() {
  port=$(env_value QGATE_DASHBOARD_PORT)
  port=${port:-3690}
  url="http://127.0.0.1:$port/healthz"
  log "Starting qgate. The first start installs toolchains before the dashboard opens; this can take several minutes."
  attempt=0
  while [ "$attempt" -lt "$HEALTH_ATTEMPTS" ]; do
    if curl -fsS --max-time 2 -o /dev/null "$url" 2>/dev/null; then
      log "qgate is up: http://localhost:$port"
      log "Next: open http://localhost:$port/settings and enable an AI provider (Claude Code or Antigravity)."
      return 0
    fi
    attempt=$((attempt + 1))
    if [ $((attempt % PROGRESS_EVERY_ATTEMPTS)) -eq 0 ]; then
      log "still starting ($((attempt * HEALTH_INTERVAL_SECS)) s)..."
    fi
    sleep "$HEALTH_INTERVAL_SECS"
  done
  log "warning: qgate did not answer within $((HEALTH_ATTEMPTS * HEALTH_INTERVAL_SECS)) s. It may still be installing toolchains."
  log "Dashboard (once it is up): http://localhost:$port"
  log "Logs: docker compose -f $QGATE_HOME/compose.yml --env-file $QGATE_HOME/qgate.env logs -f qgate"
  return 0
}

main() {
  check_prerequisites
  mkdir -p "$QGATE_HOME"
  fetch deploy/compose.yml compose.yml
  fetch qgate.env.example qgate.env.example
  if [ -e "$QGATE_HOME/qgate.env" ]; then
    log "keeping existing $QGATE_HOME/qgate.env"
  else
    create_env_file
  fi
  prepare_host_dirs
  compose pull
  compose up -d
  wait_healthy
}

main "$@"
