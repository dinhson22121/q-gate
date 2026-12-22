use std::path::{Path, PathBuf};
use std::process::Stdio;

use futures::future::BoxFuture;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::application::component::{ComponentInstaller, StageSink};
use crate::application::error::EvidenceError;
use crate::domain::component::{EvidenceManifest, EvidenceRuntime};

pub const DEFAULT_INSTALLER_SCRIPT: &str = "/opt/qgate/toolchains/evidence.sh";
pub const DEFAULT_FLOW_RUNNER_DIR: &str = "/opt/qgate/flow-runner";

pub struct ScriptComponentInstaller {
    toolchains_dir: PathBuf,
    installer_script: PathBuf,
    flow_runner_dir: PathBuf,
    in_container: bool,
}

impl ScriptComponentInstaller {
    pub fn new(
        toolchains_dir: PathBuf,
        installer_script: PathBuf,
        flow_runner_dir: PathBuf,
        in_container: bool,
    ) -> Self {
        Self { toolchains_dir, installer_script, flow_runner_dir, in_container }
    }

    fn component_current_dir(&self) -> PathBuf {
        self.toolchains_dir.join("evidence/current")
    }

    fn flow_runner_main(&self) -> PathBuf {
        let bundled = self.component_current_dir().join("runner/src/main.js");
        if bundled.is_file() { bundled } else { self.flow_runner_dir.join("src/main.js") }
    }
}

impl ComponentInstaller for ScriptComponentInstaller {
    fn detect(&self) -> Option<EvidenceRuntime> {
        let current = self.component_current_dir();
        let manifest_path = current.join("manifest.json");
        let text = std::fs::read_to_string(&manifest_path).ok()?;
        let manifest = serde_json::from_str::<EvidenceManifest>(&text).ok()?;
        if !manifest.ready {
            return None;
        }
        let runtime = EvidenceRuntime::from_component_dir(&current, self.flow_runner_main(), self.in_container);
        if !runtime.node_bin.is_file() || !runtime.flow_runner_main.is_file() {
            return None;
        }
        Some(runtime)
    }

    fn install(&self, on_stage: StageSink) -> BoxFuture<'_, Result<EvidenceRuntime, EvidenceError>> {
        Box::pin(async move {
            if !self.installer_script.is_file() {
                return Err(EvidenceError::ComponentInstall(format!(
                    "installer script not found at {}",
                    self.installer_script.display()
                )));
            }
            let mut child = Command::new("bash")
                .arg(&self.installer_script)
                .env("QGATE_TOOLCHAINS_DIR", &self.toolchains_dir)
                .env("QGATE_FLOW_RUNNER_SRC", &self.flow_runner_dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| EvidenceError::ComponentInstall(format!("cannot spawn installer: {e}")))?;

            let mut last_lines = Vec::new();
            if let Some(stderr) = child.stderr.take() {
                let mut reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    if let Some((stage, msg)) = parse_stage_line(&line) {
                        on_stage(stage, msg);
                    }
                    if last_lines.len() >= 20 {
                        last_lines.remove(0);
                    }
                    last_lines.push(line);
                }
            }

            let status = child
                .wait()
                .await
                .map_err(|e| EvidenceError::ComponentInstall(format!("installer wait failed: {e}")))?;
            if !status.success() {
                let tail = last_lines.join(" | ");
                return Err(EvidenceError::ComponentInstall(format!(
                    "installer exited with {:?}: {tail}",
                    status.code()
                )));
            }

            self.detect().ok_or_else(|| {
                EvidenceError::ComponentInstall("installer succeeded but component manifest is missing".into())
            })
        })
    }

    fn uninstall(&self) -> Result<(), EvidenceError> {
        let dir = self.toolchains_dir.join("evidence");
        if dir.exists() {
            remove_dir_safe(&dir)?;
        }
        Ok(())
    }
}

fn remove_dir_safe(dir: &Path) -> Result<(), EvidenceError> {
    std::fs::remove_dir_all(dir)
        .map_err(|e| EvidenceError::ComponentInstall(format!("cannot remove {}: {e}", dir.display())))
}

pub fn parse_stage_line(line: &str) -> Option<(String, String)> {
    let rest = line.trim().strip_prefix("[evidence] stage=")?;
    let (stage, msg) = rest.split_once(' ').unwrap_or((rest, ""));
    if stage.is_empty() {
        return None;
    }
    Some((stage.to_string(), msg.trim().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_installer_stage_lines() {
        assert_eq!(
            parse_stage_line("[evidence] stage=chromium downloading Playwright Chromium"),
            Some(("chromium".into(), "downloading Playwright Chromium".into()))
        );
        assert_eq!(parse_stage_line("plain log line"), None);
    }
}
