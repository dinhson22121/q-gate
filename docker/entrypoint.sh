#!/usr/bin/env bash
# Container entrypoint (run under tini): prepare volumes, install the toolchains chosen in qgate.env,
# then exec the command (default: qgate serve). `qgate runner` (the isolated runner container) and `qgate proxy`
# skip all of that: they have no /data or /config, and the runner mounts /toolchains read-only (qgate installs them).
set -euo pipefail

TOOLCHAIN_SCRIPTS=/opt/qgate/toolchains
CONFIG_TEMPLATE=/opt/qgate/qgate.toml.example
DATA_DIR="${QGATE_DATA_DIR:-/data}"
CONFIG_DIR="${QGATE_CONFIG_DIR:-/config}"
TOOLCHAINS_DIR="${QGATE_TOOLCHAINS_DIR:-/toolchains}"

log() { printf '[entrypoint] %s\n' "$*" >&2; }

permission_hint() {
  log "WARNING: $1 is not writable by uid $(id -u):$(id -g)."
  log "  The volume was probably created for another QGATE_UID/QGATE_GID. Either set them back, or fix"
  log "  ownership once: docker compose run --rm --user root qgate chown -R $(id -u):$(id -g) $1"
}

prepare_data_dir() {
  if mkdir -p "$DATA_DIR/cache" "$DATA_DIR/logs" "$DATA_DIR/clis" 2>/dev/null && [[ -w "$DATA_DIR" ]]; then
    return
  fi
  permission_hint "$DATA_DIR"
}

# First start: give the user an editable server config next to docker-compose.yml.
seed_config() {
  local target="$CONFIG_DIR/qgate.toml"
  [[ -e "$target" || ! -f "$CONFIG_TEMPLATE" ]] && return
  if [[ -w "$CONFIG_DIR" ]] && cp "$CONFIG_TEMPLATE" "$target" 2>/dev/null; then
    log "created $target from the template (edit it and restart to change server settings)"
  else
    log "no $target; using built-in defaults"
  fi
}

install_toolchains() {
  if [[ "${QGATE_TOOLCHAINS_SKIP_INSTALL:-false}" == "true" ]]; then
    log "toolchain installation skipped (QGATE_TOOLCHAINS_SKIP_INSTALL=true)"
    return
  fi
  if ! mkdir -p "$TOOLCHAINS_DIR" 2>/dev/null || [[ ! -w "$TOOLCHAINS_DIR" ]]; then
    permission_hint "$TOOLCHAINS_DIR"
    return
  fi
  # Never block startup: a toolchain that cannot be installed only disables the checks that need it.
  bash "$TOOLCHAIN_SCRIPTS/install.sh" || log "WARNING: toolchain installation reported an error; continuing"
}

# The runner only needs its cache home; toolchains appear in the shared volume as qgate installs them.
prepare_runner() {
  if ! mkdir -p "${HOME:?}" 2>/dev/null || [[ ! -w "$HOME" ]]; then
    permission_hint "$HOME"
    return
  fi
  configure_git || log "WARNING: could not write the runner's git config"
  configure_jvm_proxy || log "WARNING: could not write the runner's Maven/Gradle proxy config"
}

# Public dependencies declared over ssh are fetched over https: the runner has no SSH key.
configure_git() {
  rm -f "$HOME/.gitconfig" || return 1
  cat >"$HOME/.gitconfig" <<'EOF'
[url "https://github.com/"]
	insteadOf = git@github.com:
	insteadOf = ssh://git@github.com/
EOF
}

# Maven and Gradle ignore HTTPS_PROXY, so the same proxy goes into their own config files.
configure_jvm_proxy() {
  [[ -n "${HTTPS_PROXY:-}" ]] || return 0
  local address="${HTTPS_PROXY#*://}" gradle_home="${GRADLE_USER_HOME:-$HOME/.gradle}"
  address="${address%/}"
  local host="${address%:*}" port="${address##*:}"
  mkdir -p "$HOME/.m2" "$gradle_home" || return 1
  rm -f "$HOME/.m2/settings.xml" "$gradle_home/gradle.properties" || return 1
  cat >"$HOME/.m2/settings.xml" <<EOF || return 1
<settings>
  <proxies>
    <proxy>
      <id>qgate</id>
      <active>true</active>
      <protocol>https</protocol>
      <host>$host</host>
      <port>$port</port>
      <nonProxyHosts>localhost|127.0.0.1</nonProxyHosts>
    </proxy>
  </proxies>
</settings>
EOF
  cat >"$gradle_home/gradle.properties" <<EOF
systemProp.https.proxyHost=$host
systemProp.https.proxyPort=$port
systemProp.https.nonProxyHosts=localhost|127.0.0.1
systemProp.http.proxyHost=$host
systemProp.http.proxyPort=$port
systemProp.http.nonProxyHosts=localhost|127.0.0.1
EOF
}

if [[ "${1:-}" == "qgate" && "${2:-}" == "runner" ]]; then
  prepare_runner
  log "starting: $*"
  exec "$@"
fi

if [[ "${1:-}" == "qgate" && "${2:-}" == "proxy" ]]; then
  exec "$@"
fi

# Docker secret for the Claude subscription token: CLAUDE_CODE_OAUTH_TOKEN_FILE=/run/secrets/<name>.
load_claude_token() {
  local file="${CLAUDE_CODE_OAUTH_TOKEN_FILE:-}"
  [[ -n "$file" && -z "${CLAUDE_CODE_OAUTH_TOKEN:-}" ]] || return 0
  if [[ -r "$file" ]]; then
    CLAUDE_CODE_OAUTH_TOKEN="$(tr -d '[:space:]' <"$file")"
    export CLAUDE_CODE_OAUTH_TOKEN
  else
    log "WARNING: CLAUDE_CODE_OAUTH_TOKEN_FILE=$file is not readable; Claude auth will fall back to ~/.claude"
  fi
}

run_with_agy_keyring() {
  local pass_file="$DATA_DIR/.keyring-pass"
  if [[ ! -f "$pass_file" ]]; then
    (
      umask 077
      od -An -tx1 -N32 /dev/urandom | tr -d ' \n' >"$pass_file"
      chmod 600 "$pass_file"
    )
  fi
  mkdir -p "$HOME/.local/share/keyrings"
  chmod 700 "$HOME/.local/share/keyrings"
  # shellcheck source=docker/host-user.sh
  . /opt/qgate/host-user.sh
  if ! DBUS_SESSION_BUS_ADDRESS="$(run_as_known_user dbus-daemon --session --fork --print-address)"; then
    log "WARNING: the login keyring did not start. qgate runs, but Antigravity (agy) cannot keep a login."
    unset DBUS_SESSION_BUS_ADDRESS
    return
  fi
  export DBUS_SESSION_BUS_ADDRESS
  eval "$(gnome-keyring-daemon --unlock --components=secrets <"$pass_file" 2>/dev/null || true)"
  export GNOME_KEYRING_CONTROL
  (
    umask 077
    printf 'DBUS_SESSION_BUS_ADDRESS=%q\nGNOME_KEYRING_CONTROL=%q\n' \
      "${DBUS_SESSION_BUS_ADDRESS:-}" "${GNOME_KEYRING_CONTROL:-}" >/tmp/qgate-dbus.env
    chmod 600 /tmp/qgate-dbus.env
  )
  exec "$@"
}

prepare_data_dir
load_claude_token
seed_config
install_toolchains
# shellcheck source=docker/toolchains/env.sh
. "$TOOLCHAIN_SCRIPTS/env.sh"

if [[ $# -eq 0 ]]; then
  set -- qgate serve
fi
log "starting: $*"
if command -v dbus-daemon >/dev/null 2>&1; then
  run_with_agy_keyring "$@"
fi
exec "$@"
