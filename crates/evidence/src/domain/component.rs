use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceComponentState {
    #[default]
    Off,
    Downloading,
    Verifying,
    Ready,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceManifest {
    pub node_version: String,
    pub playwright_version: String,
    pub arch: String,
    #[serde(default)]
    pub fingerprint: String,
    pub ready: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EvidenceComponentStatus {
    pub state: EvidenceComponentState,
    pub stage: Option<String>,
    pub message: Option<String>,
    pub node_version: Option<String>,
    pub playwright_version: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceRuntime {
    pub node_bin: PathBuf,
    pub flow_runner_main: PathBuf,
    pub node_path: Option<PathBuf>,
    pub browsers_dir: Option<PathBuf>,
    pub ld_library_path: Option<String>,
    pub fontconfig_file: Option<PathBuf>,
    pub in_container: bool,
    pub manifest: Option<EvidenceManifest>,
}

impl EvidenceRuntime {
    pub fn from_component_dir(component_dir: &Path, flow_runner_main: PathBuf, in_container: bool) -> Self {
        let node_bin = component_dir.join("node/bin/node");
        let node_path = Some(component_dir.join("runner/node_modules"));
        let browsers_dir = Some(component_dir.join("browsers"));
        let libs_root = component_dir.join("libs");
        let ld_library_path = build_ld_library_path(&libs_root);
        let fonts_conf = libs_root.join("etc/fonts/qgate-fonts.conf");
        let fontconfig_file = fonts_conf.is_file().then_some(fonts_conf);
        let manifest = std::fs::read_to_string(component_dir.join("manifest.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<EvidenceManifest>(&text).ok());
        Self {
            node_bin,
            flow_runner_main,
            node_path,
            browsers_dir,
            ld_library_path,
            fontconfig_file,
            in_container,
            manifest,
        }
    }

    pub fn env_vars(&self) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        if let Some(node_path) = &self.node_path {
            env.insert("NODE_PATH".into(), node_path.to_string_lossy().into_owned());
        }
        if let Some(browsers) = &self.browsers_dir {
            env.insert("PLAYWRIGHT_BROWSERS_PATH".into(), browsers.to_string_lossy().into_owned());
        }
        if let Some(ld) = &self.ld_library_path {
            env.insert("LD_LIBRARY_PATH".into(), ld.clone());
        }
        if let Some(fc) = &self.fontconfig_file {
            env.insert("FONTCONFIG_FILE".into(), fc.to_string_lossy().into_owned());
        }
        if self.in_container {
            env.insert("FLOW_RUNNER_IN_CONTAINER".into(), "1".into());
        }
        env
    }
}

pub fn build_ld_library_path(libs_root: &Path) -> Option<String> {
    if !libs_root.is_dir() {
        return None;
    }
    let mut dirs = Vec::new();
    for rel in [
        "usr/lib/x86_64-linux-gnu",
        "usr/lib/x86_64-linux-gnu/nss",
        "lib/x86_64-linux-gnu",
        "usr/lib/aarch64-linux-gnu",
        "usr/lib/aarch64-linux-gnu/nss",
        "lib/aarch64-linux-gnu",
        "usr/lib",
        "lib",
    ] {
        let candidate = libs_root.join(rel);
        if candidate.is_dir() {
            dirs.push(candidate.to_string_lossy().into_owned());
        }
    }
    (!dirs.is_empty()).then(|| dirs.join(":"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_builds_ld_library_path_and_env_from_component_dir() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("libs/usr/lib/aarch64-linux-gnu/nss")).unwrap();
        std::fs::create_dir_all(root.join("libs/etc/fonts")).unwrap();
        std::fs::write(root.join("libs/etc/fonts/qgate-fonts.conf"), "<fontconfig/>").unwrap();
        std::fs::write(
            root.join("manifest.json"),
            r#"{"node_version":"22.14.0","playwright_version":"1.66.0","arch":"arm64","ready":true}"#,
        )
        .unwrap();

        let runtime =
            EvidenceRuntime::from_component_dir(root, PathBuf::from("/opt/qgate/flow-runner/src/main.js"), true);
        let env = runtime.env_vars();
        assert_eq!(env.get("FLOW_RUNNER_IN_CONTAINER").map(String::as_str), Some("1"));
        assert!(env["LD_LIBRARY_PATH"].contains("usr/lib/aarch64-linux-gnu"));
        assert!(env["LD_LIBRARY_PATH"].contains("usr/lib/aarch64-linux-gnu/nss"));
        assert!(env["FONTCONFIG_FILE"].ends_with("libs/etc/fonts/qgate-fonts.conf"));
        assert_eq!(runtime.manifest.as_ref().unwrap().node_version, "22.14.0");
    }
}
