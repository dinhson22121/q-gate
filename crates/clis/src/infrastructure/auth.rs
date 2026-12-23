use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::process::Command;

use crate::application::{AuthProbe, BoxFuture};
use crate::domain::{AuthStatus, CliKind};

const DEFAULT_DBUS_ENV_PATH: &str = "/tmp/qgate-dbus.env";
const DEFAULT_AUTH_TIMEOUT: Duration = Duration::from_secs(5);

pub struct DefaultAuthProbe {
    dbus_env_path: PathBuf,
    timeout: Duration,
}

impl DefaultAuthProbe {
    pub fn new(dbus_env_path: PathBuf, timeout: Duration) -> Self {
        Self { dbus_env_path, timeout }
    }

    pub fn from_env() -> Self {
        Self { dbus_env_path: PathBuf::from(DEFAULT_DBUS_ENV_PATH), timeout: DEFAULT_AUTH_TIMEOUT }
    }

    fn read_dbus_env(&self) -> Vec<(String, String)> {
        let Ok(content) = std::fs::read_to_string(&self.dbus_env_path) else {
            return Vec::new();
        };
        let mut pairs = Vec::new();
        for line in content.lines() {
            let trimmed = line.trim().strip_prefix("export ").unwrap_or(line.trim());
            let Some((k, v)) = trimmed.split_once('=') else {
                continue;
            };
            let key = k.trim();
            if key == "DBUS_SESSION_BUS_ADDRESS" || key == "GNOME_KEYRING_CONTROL" {
                let val = v.trim().trim_matches('\'').trim_matches('"');
                if !val.is_empty() {
                    pairs.push((key.to_string(), val.to_string()));
                }
            }
        }
        pairs
    }

    async fn check_agy(&self, binary: Option<&Path>) -> AuthStatus {
        let Some(bin) = binary else {
            return AuthStatus::unknown("CLI not installed");
        };
        if !bin.is_file() {
            return AuthStatus::unknown("CLI binary not found");
        }

        let mut cmd = Command::new(bin);
        cmd.args(["login", "--status"]).env_clear().kill_on_drop(true);
        for key in ["PATH", "HOME", "USER", "TMPDIR", "LANG", "LC_ALL", "DBUS_SESSION_BUS_ADDRESS"] {
            if let Some(val) = std::env::var_os(key) {
                cmd.env(key, val);
            }
        }
        for (k, v) in self.read_dbus_env() {
            cmd.env(k, v);
        }
        let (k, v) = CliKind::Agy.self_update_disable_env();
        cmd.env(k, v);

        match tokio::time::timeout(self.timeout, cmd.output()).await {
            Ok(Ok(output)) if output.status.success() => AuthStatus::ready("Signed in"),
            Ok(Ok(_)) => AuthStatus::missing("Not signed in: run qgate-agy-login"),
            Ok(Err(_)) | Err(_) => AuthStatus::unknown("Could not check sign-in status"),
        }
    }
}

impl AuthProbe for DefaultAuthProbe {
    fn check<'a>(&'a self, cli: CliKind, binary: Option<&'a Path>) -> BoxFuture<'a, AuthStatus> {
        Box::pin(async move {
            match cli {
                CliKind::Claude => {
                    let has_token =
                        std::env::var("CLAUDE_CODE_OAUTH_TOKEN").map(|v| !v.trim().is_empty()).unwrap_or(false);
                    if has_token {
                        AuthStatus::ready("Token found in qgate.env")
                    } else {
                        AuthStatus::missing("CLAUDE_CODE_OAUTH_TOKEN not set")
                    }
                }
                CliKind::Agy => self.check_agy(binary).await,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::domain::AuthState;

    fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[tokio::test]
    async fn agy_auth_probe_runs_login_status_and_passes_dbus_env() {
        let dir = tempfile::tempdir().unwrap();
        let dbus_file = dir.path().join("dbus.env");
        std::fs::write(&dbus_file, "export DBUS_SESSION_BUS_ADDRESS='unix:path=/tmp/test-bus'\n").unwrap();
        let probe = DefaultAuthProbe::new(dbus_file, Duration::from_secs(10));

        assert_eq!(probe.check(CliKind::Agy, None).await.status, AuthState::Unknown);

        let signed_in = write_script(
            dir.path(),
            "agy-ok",
            "#!/bin/sh\nif [ \"$1\" = \"login\" ] && [ \"$2\" = \"--status\" ] && [ \"$DBUS_SESSION_BUS_ADDRESS\" = \"unix:path=/tmp/test-bus\" ]; then exit 0; else exit 2; fi\n",
        );
        assert_eq!(probe.check(CliKind::Agy, Some(&signed_in)).await.status, AuthState::Ready);

        let signed_out = write_script(dir.path(), "agy-out", "#!/bin/sh\nexit 1\n");
        let res = probe.check(CliKind::Agy, Some(&signed_out)).await;
        assert_eq!(res.status, AuthState::Missing);
        assert!(res.detail.contains("qgate-agy-login"));
    }

    #[tokio::test]
    async fn agy_auth_probe_returns_unknown_on_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let probe = DefaultAuthProbe::new(dir.path().join("missing.env"), Duration::from_millis(80));
        let slow = write_script(dir.path(), "agy-slow", "#!/bin/sh\nsleep 5\n");
        assert_eq!(probe.check(CliKind::Agy, Some(&slow)).await.status, AuthState::Unknown);

        let marker = dir.path().join("survived");
        let late = write_script(dir.path(), "late", &format!("#!/bin/sh\nsleep 1\ntouch '{}'\n", marker.display()));
        assert_eq!(probe.check(CliKind::Agy, Some(&late)).await.status, AuthState::Unknown);
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(!marker.exists(), "a timed-out probe must be stopped");
    }
}
