use tokio::process::Command;

pub(super) const AGY_ENV_ALLOWLIST: [&str; 18] = [
    "HOME",
    "PATH",
    "USER",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "GNOME_KEYRING_CONTROL",
    "XDG_DATA_HOME",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_RUNTIME_DIR",
    "AGY_ADC_AUTH",
    "AGY_CLI_DISABLE_AUTO_UPDATE",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
    "SSL_CERT_FILE",
];

pub fn scrub_agy_env(command: &mut Command) -> &mut Command {
    let allowed = AGY_ENV_ALLOWLIST.iter().filter_map(|name| std::env::var_os(name).map(|value| (*name, value)));
    command.env_clear().envs(allowed).env("AGY_CLI_DISABLE_AUTO_UPDATE", "1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scrub_agy_env_disables_agy_auto_updater() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "printf '%s' \"$AGY_CLI_DISABLE_AUTO_UPDATE\""]);
        scrub_agy_env(&mut cmd);
        let out = cmd.output().await.unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "1");
    }
}
