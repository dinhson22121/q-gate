use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use tokio::process::Command;

use crate::application::{BoxFuture, SmokeChecker};
use crate::domain::{CliError, CliKind};

const DEFAULT_SMOKE_TIMEOUT: Duration = Duration::from_secs(10);

pub struct ProcessSmokeChecker {
    required_flags: HashMap<CliKind, Vec<String>>,
    timeout: Duration,
}

impl ProcessSmokeChecker {
    pub fn new(required_flags: HashMap<CliKind, Vec<String>>) -> Self {
        Self { required_flags, timeout: DEFAULT_SMOKE_TIMEOUT }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    async fn run_cmd(&self, cli: CliKind, binary: &Path, arg: &str) -> Result<String, CliError> {
        let mut cmd = Command::new(binary);
        cmd.arg(arg).env_clear().kill_on_drop(true);
        for key in ["PATH", "HOME", "TMPDIR", "LANG", "LC_ALL"] {
            if let Some(val) = std::env::var_os(key) {
                cmd.env(key, val);
            }
        }
        let (k, v) = cli.self_update_disable_env();
        cmd.env(k, v);

        let output = tokio::time::timeout(self.timeout, cmd.output())
            .await
            .map_err(|_| CliError::SmokeCheckFailed(format!("{cli} {arg} timed out")))?
            .map_err(|e| CliError::SmokeCheckFailed(format!("cannot execute {cli}: {e}")))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(CliError::SmokeCheckFailed(format!(
                "{cli} {arg} exited with {}: {}",
                output.status,
                stderr.trim()
            )));
        }

        let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
        if !output.stderr.is_empty() {
            combined.push('\n');
            combined.push_str(&String::from_utf8_lossy(&output.stderr));
        }
        Ok(combined)
    }
}

impl SmokeChecker for ProcessSmokeChecker {
    fn verify<'a>(&'a self, cli: CliKind, binary: &'a Path) -> BoxFuture<'a, Result<String, CliError>> {
        Box::pin(async move {
            let version_out = self.run_cmd(cli, binary, "--version").await?;
            let version = version_out
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .ok_or_else(|| CliError::SmokeCheckFailed(format!("{cli} --version returned empty output")))?
                .to_string();

            if let Some(flags) = self.required_flags.get(&cli)
                && !flags.is_empty()
            {
                let help_out = self.run_cmd(cli, binary, "--help").await?;
                for flag in flags {
                    if !help_out.contains(flag.as_str()) {
                        return Err(CliError::SmokeCheckFailed(format!("{cli} --help missing required flag '{flag}'")));
                    }
                }
            }
            Ok(version)
        })
    }

    fn probe_version<'a>(&'a self, cli: CliKind, binary: &'a Path) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let out = self.run_cmd(cli, binary, "--version").await.ok()?;
            out.lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_string)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn write_script(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[tokio::test]
    async fn smoke_check_verifies_version_and_required_flags() {
        let dir = tempfile::tempdir().unwrap();
        let good = write_script(
            dir.path(),
            "claude",
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '2.1.114 (Claude Code)'; else echo '--json-schema --tools'; fi\n",
        );
        let mut flags = HashMap::new();
        flags.insert(CliKind::Claude, vec!["--json-schema".to_string(), "--tools".to_string()]);
        let checker = ProcessSmokeChecker::new(flags);

        let ver = checker.verify(CliKind::Claude, &good).await.unwrap();
        assert!(ver.contains("2.1.114"));
        assert_eq!(checker.probe_version(CliKind::Claude, &good).await.as_deref(), Some("2.1.114 (Claude Code)"));

        let missing = write_script(
            dir.path(),
            "claude-bad",
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '2.1.114'; else echo '--tools'; fi\n",
        );
        let err = checker.verify(CliKind::Claude, &missing).await.unwrap_err();
        assert!(err.to_string().contains("--json-schema"));
    }

    #[tokio::test]
    async fn smoke_check_fails_on_timeout_and_nonzero_exit() {
        let dir = tempfile::tempdir().unwrap();
        let slow = write_script(dir.path(), "slow", "#!/bin/sh\nsleep 5\n");
        let fast_timeout = ProcessSmokeChecker::new(HashMap::new()).with_timeout(Duration::from_millis(100));
        let err = fast_timeout.verify(CliKind::Agy, &slow).await.unwrap_err();
        assert!(err.to_string().contains("timed out"));

        let marker = dir.path().join("survived");
        let late = write_script(dir.path(), "late", &format!("#!/bin/sh\nsleep 1\ntouch '{}'\n", marker.display()));
        assert!(fast_timeout.probe_version(CliKind::Agy, &late).await.is_none());
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(!marker.exists(), "a timed-out probe must be stopped");

        let fail = write_script(dir.path(), "fail", "#!/bin/sh\necho bad >&2\nexit 1\n");
        let checker = ProcessSmokeChecker::new(HashMap::new());
        let err = checker.verify(CliKind::Agy, &fail).await.unwrap_err();
        assert!(err.to_string().contains("bad"));
    }
}
