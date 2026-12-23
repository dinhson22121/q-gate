#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use qgate_sandbox::application::{ExecBackend, ExecRequest, RunConfined};
use qgate_sandbox::infrastructure::{RemoteBackend, RunnerServer, SupervisedBackend, bind_socket};

const QGATE: &str = env!("CARGO_BIN_EXE_qgate");
const REFUSAL: &str = "does not take requests from its own jobs";

fn shell(cwd: &Path, script: String) -> ExecRequest {
    ExecRequest {
        argv: vec!["sh".into(), "-c".into(), script],
        cwd: cwd.to_path_buf(),
        timeout_ms: 30_000,
        max_output_bytes: 8 * 1024,
        ..ExecRequest::default()
    }
}

#[tokio::test]
async fn a_job_cannot_use_the_runner_socket() {
    let dir = tempfile::Builder::new().prefix("qr").tempdir_in("/tmp").unwrap();
    let job_dir = dir.path().join("job");
    std::fs::create_dir(&job_dir).unwrap();
    let socket = dir.path().join(".runner/s.sock");
    let use_case = RunConfined::new(Arc::new(SupervisedBackend::new(PathBuf::from(QGATE))), dir.path()).unwrap();
    let listener = bind_socket(&socket).unwrap();
    let server =
        tokio::spawn(
            async move { RunnerServer::new(Arc::new(use_case), 2).serve(listener, std::future::pending()).await },
        );
    let client = RemoteBackend::new(&socket);
    client.ping().await.unwrap();

    let check = format!("'{QGATE}' runner --check --socket '{}'", socket.display());
    let direct = client.execute(shell(&job_dir, check.clone())).await;
    assert!(!direct.success() && direct.output_tail.contains(REFUSAL), "{direct:?}");

    let detached = format!(
        "setsid sh -c \"{check} > answer 2>&1; mv answer refused\" & while [ ! -f refused ]; do sleep 0.05; done; cat refused"
    );
    let detached = client.execute(shell(&job_dir, detached)).await;
    assert!(detached.success() && detached.output_tail.contains(REFUSAL), "{detached:?}");

    client.ping().await.unwrap();
    server.abort();
}
