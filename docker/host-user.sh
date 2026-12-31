# Sourced. dbus refuses to start for a uid without a passwd entry (macOS users are 501 and up), and /etc is read-only.
run_as_known_user() {
  if getent passwd "$(id -u)" >/dev/null; then
    "$@"
    return
  fi
  local passwd_file=/tmp/qgate-passwd
  {
    cat /etc/passwd
    printf 'qgate-host:x:%s:%s::%s:/usr/sbin/nologin\n' "$(id -u)" "$(id -g)" "$HOME"
  } >"$passwd_file"
  LD_PRELOAD=libnss_wrapper.so NSS_WRAPPER_PASSWD="$passwd_file" NSS_WRAPPER_GROUP=/etc/group "$@"
}
