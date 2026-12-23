#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};

use qgate_sandbox::application::{ExecBackend, ExecRequest};
use qgate_sandbox::infrastructure::SupervisedBackend;

const KILL_SUPERVISOR: &str = "setsid sh -c 'echo $$ > escaped.tmp; mv escaped.tmp escaped; exec sleep 300' & \
     while [ ! -f escaped ]; do sleep 0.05; done; kill -9 $PPID; sleep 300";

fn shell(cwd: &Path, script: &str) -> ExecRequest {
    ExecRequest {
        argv: vec!["sh".into(), "-c".into(), script.into()],
        cwd: cwd.to_path_buf(),
        timeout_ms: 30_000,
        max_output_bytes: 8 * 1024,
        ..ExecRequest::default()
    }
}

// One test per binary: the backend stops every child of this process that it did not start.
#[tokio::test]
async fn a_job_that_kills_its_supervisor_leaves_nothing_behind_and_other_jobs_go_on() {
    let backend = SupervisedBackend::new(PathBuf::from(env!("CARGO_BIN_EXE_qgate"))).stopping_orphans().unwrap();
    let (hostile, honest) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());

    let (killed, other) = tokio::join!(
        backend.execute(shell(hostile.path(), KILL_SUPERVISOR)),
        backend.execute(shell(honest.path(), "sleep 3; exit 7")),
    );

    assert_eq!(killed.exit_code, None, "{killed:?}");
    let escaped = std::fs::read_to_string(hostile.path().join("escaped")).unwrap();
    assert!(!Path::new("/proc").join(escaped.trim()).exists(), "the detached process kept running");
    assert_eq!(other.exit_code, Some(7), "{other:?}");
    assert!(backend.execute(shell(honest.path(), "exit 0")).await.success());
}
