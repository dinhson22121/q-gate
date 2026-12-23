#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::time::Duration;

use qgate_sandbox::application::{ExecBackend, ExecRequest, ExecResult, FailureKind};
use qgate_sandbox::infrastructure::SupervisedBackend;

const ESCAPE: &str = "setsid sh -c 'echo $$ > escaped.tmp; mv escaped.tmp escaped; exec sleep 300' & \
     while [ ! -f escaped ]; do sleep 0.05; done; ";

fn backend() -> SupervisedBackend {
    SupervisedBackend::new(PathBuf::from(env!("CARGO_BIN_EXE_qgate")))
}

fn shell(cwd: &Path, script: &str, timeout_ms: u64) -> ExecRequest {
    ExecRequest {
        argv: vec!["sh".into(), "-c".into(), script.into()],
        cwd: cwd.to_path_buf(),
        timeout_ms,
        max_output_bytes: 8 * 1024,
        capture_stdout: true,
        ..ExecRequest::default()
    }
}

async fn run(script: &str) -> ExecResult {
    let dir = tempfile::tempdir().unwrap();
    backend().execute(shell(dir.path(), script, 30_000)).await
}

fn escaped_process(dir: &Path) -> Option<PathBuf> {
    let pid = std::fs::read_to_string(dir.join("escaped")).ok()?;
    Some(Path::new("/proc").join(pid.trim()))
}

async fn wait_until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting: {what}");
}

#[tokio::test]
async fn a_process_that_left_the_group_is_stopped_when_the_job_ends() {
    let dir = tempfile::tempdir().unwrap();
    let result = backend().execute(shell(dir.path(), &format!("{ESCAPE} exit 3"), 30_000)).await;
    assert_eq!(result.exit_code, Some(3), "{}", result.output_tail);
    assert!(!escaped_process(dir.path()).unwrap().exists());
}

#[tokio::test]
async fn a_process_that_left_the_group_is_stopped_on_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let result = backend().execute(shell(dir.path(), &format!("{ESCAPE} sleep 300"), 3_000)).await;
    assert!(result.timed_out);
    assert!(!escaped_process(dir.path()).unwrap().exists());
}

#[tokio::test]
async fn a_process_that_left_the_group_is_stopped_when_the_job_is_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let request = shell(dir.path(), &format!("{ESCAPE} sleep 300"), 60_000);
    let job = tokio::spawn(async move { backend().execute(request).await });
    wait_until("the job starts its background process", || escaped_process(dir.path()).is_some()).await;
    let escaped = escaped_process(dir.path()).unwrap();
    assert!(escaped.exists());
    job.abort();
    wait_until("the background process stops", || !escaped.exists()).await;
}

#[tokio::test]
async fn input_output_and_exit_status_pass_through() {
    let dir = tempfile::tempdir().unwrap();
    let mut request = shell(dir.path(), "cat; echo problem >&2; exit 7", 30_000);
    request.stdin = Some("hello".into());
    let result = backend().execute(request).await;
    assert_eq!((result.exit_code, result.stdout.as_str()), (Some(7), "hello"));
    assert!(result.output_tail.contains("problem"));
    assert_eq!(run("kill -9 $$").await.exit_code, None);
}

#[tokio::test]
async fn the_job_starts_with_no_blocked_signals() {
    let result = run("grep SigBlk /proc/self/status").await;
    assert_eq!(result.stdout.split_whitespace().last(), Some("0000000000000000"));
}

#[tokio::test]
async fn a_missing_program_is_reported_as_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let mut request = shell(dir.path(), "", 5_000);
    request.argv = vec!["qgate-no-such-program".into()];
    let result = backend().execute(request).await;
    assert_eq!(result.failure.map(|f| f.kind), Some(FailureKind::NotFound));
}

#[tokio::test]
async fn a_long_chain_of_processes_is_stopped_when_the_job_ends() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("chain.sh"),
        "echo $$ >> pids\n[ $1 -gt 0 ] && { sh chain.sh $(($1 - 1)) & }\n[ $1 -eq 0 ] && : > ready\nexec sleep 300\n",
    )
    .unwrap();
    let script = "sh chain.sh 400 & while [ ! -f ready ]; do sleep 0.05; done; exit 3";
    let result = backend().execute(shell(dir.path(), script, 60_000)).await;
    assert_eq!(result.exit_code, Some(3), "{}", result.output_tail);
    assert!(!result.output_tail.contains("could not be stopped"), "{}", result.output_tail);
    let pids = std::fs::read_to_string(dir.path().join("pids")).unwrap();
    assert_eq!(pids.lines().count(), 401);
    assert!(pids.lines().all(|pid| !Path::new("/proc").join(pid).exists()));
}
