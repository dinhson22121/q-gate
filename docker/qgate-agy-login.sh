#!/usr/bin/env bash
set -euo pipefail

DATA_DIR="${QGATE_DATA_DIR:-/data}"
PASS_FILE="$DATA_DIR/.keyring-pass"
DBUS_ENV_FILE="/tmp/qgate-dbus.env"

ensure_keyring_pass() {
  if [[ ! -f "$PASS_FILE" ]]; then
    umask 077
    od -An -tx1 -N32 /dev/urandom | tr -d ' \n' >"$PASS_FILE"
    chmod 600 "$PASS_FILE"
  fi
}

if [[ -f "$DBUS_ENV_FILE" ]]; then
  # shellcheck disable=SC1090
  . "$DBUS_ENV_FILE"
  export DBUS_SESSION_BUS_ADDRESS GNOME_KEYRING_CONTROL
  exec agy login --no-browser "$@"
fi

ensure_keyring_pass
mkdir -p "$HOME/.local/share/keyrings"
chmod 700 "$HOME/.local/share/keyrings"
# shellcheck disable=SC2016
exec dbus-run-session -- bash -c '
  set -euo pipefail
  eval "$(gnome-keyring-daemon --unlock --components=secrets <"$1" 2>/dev/null || true)"
  export GNOME_KEYRING_CONTROL
  shift
  exec agy login --no-browser "$@"
' _ "$PASS_FILE" "$@"
