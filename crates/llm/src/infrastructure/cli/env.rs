use tokio::process::Command;

pub(super) const CHILD_ENV_ALLOWLIST: [&str; 16] = [
    "HOME",
    "PATH",
    "USER",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "CLAUDE_CONFIG_DIR",
    "DISABLE_AUTOUPDATER",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
];

pub fn scrub_child_env(command: &mut Command) -> &mut Command {
    let allowed = CHILD_ENV_ALLOWLIST.iter().filter_map(|name| std::env::var_os(name).map(|value| (*name, value)));
    command.env_clear().envs(allowed).env("DISABLE_AUTOUPDATER", "1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scrub_child_env_disables_claude_auto_updater() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "printf '%s' \"$DISABLE_AUTOUPDATER\""]);
        scrub_child_env(&mut cmd);
        let out = cmd.output().await.unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "1");
    }
}
