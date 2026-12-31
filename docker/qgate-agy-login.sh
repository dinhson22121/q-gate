#!/usr/bin/env bash
set -euo pipefail

DATA_DIR="${QGATE_DATA_DIR:-/data}"
PASS_FILE="$DATA_DIR/.keyring-pass"
DBUS_ENV_FILE="/tmp/qgate-dbus.env"
MANAGED_AGY="$DATA_DIR/clis/agy/current/agy"

resolve_agy_bin() {
  if [[ -n "${QGATE_AGY_BIN:-}" ]]; then
    if [[ -x "$QGATE_AGY_BIN" ]] || command -v "$QGATE_AGY_BIN" >/dev/null 2>&1; then
      printf '%s' "$QGATE_AGY_BIN"
      return 0
    fi
    printf 'error: QGATE_AGY_BIN (%s) is not executable.\n' "$QGATE_AGY_BIN" >&2
    return 1
  fi
  if [[ -x "$MANAGED_AGY" ]]; then
    printf '%s' "$MANAGED_AGY"
    return 0
  fi
  printf 'error: Antigravity (agy) is not installed. Enable Antigravity in Settings > AI providers first.\n' >&2
  return 1
}

ensure_keyring_pass() {
  if [[ ! -f "$PASS_FILE" ]]; then
    (
      umask 077
      od -An -tx1 -N32 /dev/urandom | tr -d ' \n' >"$PASS_FILE"
      chmod 600 "$PASS_FILE"
    )
  fi
}

dbus_session_alive() {
  [[ -n "${DBUS_SESSION_BUS_ADDRESS:-}" ]] || return 1
  if command -v dbus-send >/dev/null 2>&1; then
    dbus-send --session --print-reply --dest=org.freedesktop.DBus \
      /org/freedesktop/DBus org.freedesktop.DBus.GetId >/dev/null 2>&1
    return $?
  fi
  local sock="${DBUS_SESSION_BUS_ADDRESS#unix:path=}"
  sock="${sock%%,*}"
  [[ "$sock" != "$DBUS_SESSION_BUS_ADDRESS" && -S "$sock" ]]
}

AGY_BIN="$(resolve_agy_bin)"
export AGY_CLI_DISABLE_AUTO_UPDATE=1

if [[ -f "$DBUS_ENV_FILE" ]]; then
  # shellcheck disable=SC1090
  . "$DBUS_ENV_FILE"
  export DBUS_SESSION_BUS_ADDRESS GNOME_KEYRING_CONTROL
  if dbus_session_alive; then
    exec "$AGY_BIN" login --no-browser "$@"
  fi
  unset DBUS_SESSION_BUS_ADDRESS GNOME_KEYRING_CONTROL
fi

ensure_keyring_pass
mkdir -p "$HOME/.local/share/keyrings"
chmod 700 "$HOME/.local/share/keyrings"
# shellcheck source=docker/host-user.sh
. /opt/qgate/host-user.sh
# shellcheck disable=SC2016
run_as_known_user dbus-run-session -- bash -c '
  set -euo pipefail
  unset LD_PRELOAD
  agy_bin="$1"
  pass_file="$2"
  shift 2
  eval "$(gnome-keyring-daemon --unlock --components=secrets <"$pass_file" 2>/dev/null || true)"
  export GNOME_KEYRING_CONTROL
  exec "$agy_bin" login --no-browser "$@"
' _ "$AGY_BIN" "$PASS_FILE" "$@"
