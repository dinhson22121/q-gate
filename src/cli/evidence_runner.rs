use std::path::PathBuf;
use std::sync::Arc;

use qgate_sandbox::application::ExecBackend;
use qgate_sandbox::infrastructure::{ENV_RUNNER_SOCKET, UnavailableBackend, backend_from_env, runner_socket};

const ENV_EVIDENCE_RUNNER_SOCKET: &str = "QGATE_EVIDENCE_RUNNER_SOCKET";
const ENV_EVIDENCE_WORK_DIR: &str = "QGATE_EVIDENCE_WORK_DIR";
const RUNNER_MISSING: &str = "Evidence needs its own container, qgate-evidence-runner, so that reviewed code never runs \
     next to test account passwords. Your compose.yml is older than this version: run install.sh again (or update the \
     repository), then start qgate again";

pub struct EvidenceRunner {
    pub backend: Arc<dyn ExecBackend>,
    pub work_dir: PathBuf,
}

pub fn evidence_runner(env: impl Fn(&str) -> Option<String>, review_work_dir: PathBuf) -> EvidenceRunner {
    let value = |name: &str| env(name).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    if let (Some(socket), Some(work_dir)) = (value(ENV_EVIDENCE_RUNNER_SOCKET), value(ENV_EVIDENCE_WORK_DIR)) {
        let backend = backend_from_env(|name| (name == ENV_RUNNER_SOCKET).then(|| socket.clone()));
        return EvidenceRunner { backend, work_dir: work_dir.into() };
    }
    let backend: Arc<dyn ExecBackend> = match runner_socket(&env) {
        Some(_) => Arc::new(UnavailableBackend::new(RUNNER_MISSING)),
        None => backend_from_env(&env),
    };
    EvidenceRunner { backend, work_dir: review_work_dir }
}

#[cfg(all(test, unix))]
mod tests {
    use std::path::Path;

    use qgate_sandbox::application::{ExecRequest, ExecResult, FailureKind};

    use super::*;

    async fn run_with(pairs: &[(&str, &str)], cwd: &Path) -> (ExecResult, PathBuf) {
        let env = |name: &str| pairs.iter().find(|(n, _)| *n == name).map(|(_, v)| (*v).to_string());
        let runner = evidence_runner(env, "/work".into());
        let request = ExecRequest {
            argv: vec!["sh".into(), "-c".into(), "touch ran".into()],
            cwd: cwd.to_path_buf(),
            timeout_ms: 5_000,
            max_output_bytes: 100,
            ..ExecRequest::default()
        };
        (runner.backend.execute(request).await, runner.work_dir)
    }

    #[tokio::test]
    async fn an_older_compose_file_is_refused_instead_of_using_the_review_runner() {
        let dir = tempfile::tempdir().unwrap();
        for pairs in [
            vec![(ENV_RUNNER_SOCKET, "/work/r.sock")],
            vec![(ENV_RUNNER_SOCKET, "/work/r.sock"), (ENV_EVIDENCE_RUNNER_SOCKET, "/evidence-work/r.sock")],
            vec![(ENV_RUNNER_SOCKET, "/work/r.sock"), (ENV_EVIDENCE_WORK_DIR, "/evidence-work")],
        ] {
            let (result, _) = run_with(&pairs, dir.path()).await;
            let failure = result.failure.expect("must be refused");
            assert_eq!(failure.kind, FailureKind::Unavailable);
            assert!(failure.message.contains("qgate-evidence-runner"), "{}", failure.message);
        }
        assert!(!dir.path().join("ran").exists());
    }

    #[tokio::test]
    async fn evidence_uses_its_own_socket_and_work_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (result, work_dir) = run_with(
            &[
                (ENV_RUNNER_SOCKET, "/work/r.sock"),
                (ENV_EVIDENCE_RUNNER_SOCKET, "/nonexistent/evidence.sock"),
                (ENV_EVIDENCE_WORK_DIR, "/evidence-work"),
            ],
            dir.path(),
        )
        .await;
        assert_eq!(work_dir, Path::new("/evidence-work"));
        let failure = result.failure.expect("nothing listens on this socket");
        assert!(failure.message.contains("/nonexistent/evidence.sock"), "{}", failure.message);
        assert!(!dir.path().join("ran").exists());
    }

    #[tokio::test]
    async fn without_containers_evidence_runs_on_this_machine() {
        let dir = tempfile::tempdir().unwrap();
        let (result, work_dir) = run_with(&[], dir.path()).await;
        assert!(result.success());
        assert_eq!(work_dir, Path::new("/work"));
        assert!(dir.path().join("ran").exists());
    }
}
