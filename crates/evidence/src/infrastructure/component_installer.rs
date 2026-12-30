use std::path::{Path, PathBuf};
use std::process::Stdio;

use futures::future::BoxFuture;
use sha2::{Digest, Sha256};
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

    fn installed_manifest(&self) -> Option<EvidenceManifest> {
        let text = std::fs::read_to_string(self.component_current_dir().join("manifest.json")).ok()?;
        serde_json::from_str::<EvidenceManifest>(&text).ok().filter(|manifest| manifest.ready)
    }

    fn expected_fingerprint(&self) -> Option<String> {
        let mut hasher = Sha256::new();
        for file in [self.installer_script.clone(), self.flow_runner_dir.join("package-lock.json")] {
            hasher.update(std::fs::read(file).ok()?);
        }
        Some(hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
    }

    fn is_current(&self, manifest: &EvidenceManifest) -> bool {
        self.expected_fingerprint().is_none_or(|expected| expected == manifest.fingerprint)
    }
}

impl ComponentInstaller for ScriptComponentInstaller {
    fn detect(&self) -> Option<EvidenceRuntime> {
        let current = self.component_current_dir();
        self.installed_manifest().filter(|manifest| self.is_current(manifest))?;
        let runtime = EvidenceRuntime::from_component_dir(&current, self.flow_runner_main(), self.in_container);
        if !runtime.node_bin.is_file() || !runtime.flow_runner_main.is_file() {
            return None;
        }
        Some(runtime)
    }

    fn is_outdated(&self) -> bool {
        self.installed_manifest().is_some_and(|manifest| !self.is_current(&manifest))
    }

    fn refresh_runner(&self) -> Result<(), EvidenceError> {
        let bundled = self.flow_runner_dir.join("src");
        let runner = self.component_current_dir().join("runner");
        if !bundled.is_dir() || !runner.is_dir() {
            return Ok(());
        }
        replace_dir(&bundled, &runner.join("src"))
            .map_err(|e| EvidenceError::ComponentInstall(format!("cannot update the flow runner: {e}")))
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

fn replace_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    let staged = to.with_extension("new");
    if staged.exists() {
        std::fs::remove_dir_all(&staged)?;
    }
    copy_dir(from, &staged)?;
    if to.exists() {
        std::fs::remove_dir_all(to)?;
    }
    std::fs::rename(&staged, to)
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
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

    fn write(path: PathBuf, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn installed(root: &Path, fingerprint: &str) -> ScriptComponentInstaller {
        let current = root.join("toolchains/evidence/current");
        write(root.join("evidence.sh"), "script");
        write(root.join("flow-runner/package-lock.json"), "lock");
        write(root.join("flow-runner/src/infrastructure/proxy.js"), "new");
        write(root.join("flow-runner/src/main.js"), "new");
        write(current.join("runner/src/main.js"), "old");
        write(current.join("runner/src/gone.js"), "old");
        write(current.join("node/bin/node"), "");
        let manifest = format!(
            r#"{{"node_version":"22","playwright_version":"1.66.0","arch":"x64","ready":true,"fingerprint":"{fingerprint}"}}"#
        );
        write(current.join("manifest.json"), &manifest);
        ScriptComponentInstaller::new(root.join("toolchains"), root.join("evidence.sh"), root.join("flow-runner"), true)
    }

    #[test]
    fn the_runner_code_follows_the_running_qgate() {
        let dir = tempfile::tempdir().unwrap();
        let installer = installed(dir.path(), "");
        let src = dir.path().join("toolchains/evidence/current/runner/src");

        installer.refresh_runner().unwrap();

        assert_eq!(std::fs::read_to_string(src.join("main.js")).unwrap(), "new");
        assert!(src.join("infrastructure/proxy.js").is_file());
        assert!(!src.join("gone.js").exists());
    }

    #[test]
    fn only_a_runtime_of_the_same_script_and_lock_file_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let installer = installed(dir.path(), "");
        assert!(installer.is_outdated());
        assert!(installer.detect().is_none());

        let expected = installer.expected_fingerprint().unwrap();
        let installer = installed(dir.path(), &expected);
        assert!(!installer.is_outdated());
        assert!(installer.detect().is_some());
    }
}
