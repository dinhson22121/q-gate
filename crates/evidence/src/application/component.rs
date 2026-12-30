use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;

use super::error::EvidenceError;
use crate::domain::component::{EvidenceComponentState, EvidenceComponentStatus, EvidenceRuntime};

const OUTDATED: &str =
    "The Evidence runtime was installed by an older qgate. Click Enable to download the current one.";

pub type StageSink = Box<dyn Fn(String, String) + Send + Sync>;

pub trait ComponentInstaller: Send + Sync {
    fn detect(&self) -> Option<EvidenceRuntime>;
    fn is_outdated(&self) -> bool;
    fn refresh_runner(&self) -> Result<(), EvidenceError>;
    fn install(&self, on_stage: StageSink) -> BoxFuture<'_, Result<EvidenceRuntime, EvidenceError>>;
    fn uninstall(&self) -> Result<(), EvidenceError>;
}

pub struct EvidenceComponentManager {
    installer: Arc<dyn ComponentInstaller>,
    status: Mutex<EvidenceComponentStatus>,
    runtime: Mutex<Option<EvidenceRuntime>>,
}

impl EvidenceComponentManager {
    pub fn new(installer: Arc<dyn ComponentInstaller>) -> Arc<Self> {
        let refresh_error = installer.refresh_runner().err();
        let detected = installer.detect();
        let status = match &detected {
            Some(rt) => EvidenceComponentStatus {
                state: EvidenceComponentState::Ready,
                stage: Some("done".into()),
                message: Some("Evidence runtime ready".into()),
                node_version: rt.manifest.as_ref().map(|m| m.node_version.clone()),
                playwright_version: rt.manifest.as_ref().map(|m| m.playwright_version.clone()),
                last_error: refresh_error.map(|err| err.to_string()),
            },
            None => EvidenceComponentStatus {
                last_error: installer.is_outdated().then(|| OUTDATED.to_string()),
                ..EvidenceComponentStatus::default()
            },
        };
        Arc::new(Self { installer, status: Mutex::new(status), runtime: Mutex::new(detected) })
    }

    pub fn status(&self) -> EvidenceComponentStatus {
        self.status.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn runtime(&self) -> Option<EvidenceRuntime> {
        if let Some(rt) = self.runtime.lock().unwrap_or_else(PoisonError::into_inner).clone() {
            return Some(rt);
        }
        let detected = self.installer.detect();
        if let Some(rt) = &detected {
            *self.runtime.lock().unwrap_or_else(PoisonError::into_inner) = Some(rt.clone());
        }
        detected
    }

    pub fn enable(self: &Arc<Self>) -> EvidenceComponentStatus {
        {
            let mut st = self.status.lock().unwrap_or_else(PoisonError::into_inner);
            if matches!(
                st.state,
                EvidenceComponentState::Downloading | EvidenceComponentState::Verifying | EvidenceComponentState::Ready
            ) {
                return st.clone();
            }
            st.state = EvidenceComponentState::Downloading;
            st.stage = Some("starting".into());
            st.message = Some("Starting Evidence runtime download".into());
            st.last_error = None;
        }

        let manager = self.clone();
        tokio::spawn(async move {
            let progress_mgr = manager.clone();
            let sink: StageSink = Box::new(move |stage, msg| {
                let mut st = progress_mgr.status.lock().unwrap_or_else(PoisonError::into_inner);
                st.state = if stage == "verify" {
                    EvidenceComponentState::Verifying
                } else {
                    EvidenceComponentState::Downloading
                };
                st.stage = Some(stage);
                st.message = Some(msg);
            });
            match manager.installer.install(sink).await {
                Ok(rt) => {
                    *manager.runtime.lock().unwrap_or_else(PoisonError::into_inner) = Some(rt.clone());
                    let mut st = manager.status.lock().unwrap_or_else(PoisonError::into_inner);
                    st.state = EvidenceComponentState::Ready;
                    st.stage = Some("done".into());
                    st.message = Some("Evidence runtime ready".into());
                    st.node_version = rt.manifest.as_ref().map(|m| m.node_version.clone());
                    st.playwright_version = rt.manifest.as_ref().map(|m| m.playwright_version.clone());
                    st.last_error = None;
                }
                Err(err) => {
                    let mut st = manager.status.lock().unwrap_or_else(PoisonError::into_inner);
                    st.state = EvidenceComponentState::Error;
                    st.last_error = Some(err.to_string());
                }
            }
        });

        self.status()
    }

    pub fn disable(&self) -> Result<EvidenceComponentStatus, EvidenceError> {
        self.installer.uninstall()?;
        *self.runtime.lock().unwrap_or_else(PoisonError::into_inner) = None;
        let mut st = self.status.lock().unwrap_or_else(PoisonError::into_inner);
        *st = EvidenceComponentStatus::default();
        Ok(st.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::domain::component::EvidenceManifest;

    #[derive(Default)]
    struct FakeInstaller {
        outdated: bool,
        installed: AtomicBool,
        fail: bool,
    }

    impl FakeInstaller {
        fn runtime() -> EvidenceRuntime {
            EvidenceRuntime {
                node_bin: PathBuf::from("/toolchains/evidence/current/node/bin/node"),
                flow_runner_main: PathBuf::from("/opt/qgate/flow-runner/src/main.js"),
                node_path: None,
                browsers_dir: None,
                ld_library_path: None,
                fontconfig_file: None,
                in_container: false,
                manifest: Some(EvidenceManifest {
                    node_version: "22.14.0".into(),
                    playwright_version: "1.66.0".into(),
                    arch: "arm64".into(),
                    fingerprint: String::new(),
                    ready: true,
                }),
            }
        }
    }

    impl ComponentInstaller for FakeInstaller {
        fn detect(&self) -> Option<EvidenceRuntime> {
            self.installed.load(Ordering::SeqCst).then(Self::runtime)
        }

        fn is_outdated(&self) -> bool {
            self.outdated
        }

        fn refresh_runner(&self) -> Result<(), EvidenceError> {
            Ok(())
        }

        fn install(&self, on_stage: StageSink) -> BoxFuture<'_, Result<EvidenceRuntime, EvidenceError>> {
            Box::pin(async move {
                on_stage("node".into(), "downloading node".into());
                if self.fail {
                    return Err(EvidenceError::ComponentInstall("network down".into()));
                }
                on_stage("verify".into(), "verifying".into());
                self.installed.store(true, Ordering::SeqCst);
                Ok(Self::runtime())
            })
        }

        fn uninstall(&self) -> Result<(), EvidenceError> {
            self.installed.store(false, Ordering::SeqCst);
            Ok(())
        }
    }

    #[tokio::test]
    async fn enable_transitions_to_ready_and_disable_clears_it() {
        let mgr = EvidenceComponentManager::new(Arc::new(FakeInstaller::default()));
        assert_eq!(mgr.status().state, EvidenceComponentState::Off);
        mgr.enable();
        for _ in 0..50 {
            if mgr.status().state == EvidenceComponentState::Ready {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let st = mgr.status();
        assert_eq!(st.state, EvidenceComponentState::Ready);
        assert_eq!(st.node_version.as_deref(), Some("22.14.0"));
        assert!(mgr.runtime().is_some());

        let after = mgr.disable().unwrap();
        assert_eq!(after.state, EvidenceComponentState::Off);
        assert!(mgr.runtime().is_none());
    }

    #[test]
    fn a_runtime_of_an_older_qgate_is_off_and_says_why() {
        let mgr = EvidenceComponentManager::new(Arc::new(FakeInstaller { outdated: true, ..FakeInstaller::default() }));

        assert_eq!(mgr.status().state, EvidenceComponentState::Off);
        assert!(mgr.status().last_error.unwrap().contains("older qgate"));
        assert!(mgr.runtime().is_none());
    }

    #[tokio::test]
    async fn failed_install_records_error_state() {
        let mgr = EvidenceComponentManager::new(Arc::new(FakeInstaller { fail: true, ..FakeInstaller::default() }));
        mgr.enable();
        for _ in 0..50 {
            if mgr.status().state == EvidenceComponentState::Error {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(mgr.status().state, EvidenceComponentState::Error);
        assert!(mgr.status().last_error.unwrap().contains("network down"));
    }
}
