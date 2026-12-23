#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};

use qgate_sandbox::application::{ExecBackend, ExecRequest};
use qgate_sandbox::infrastructure::{SupervisedBackend, can_protect_folders};

const TAKE_SOCKET: &str = "
    rm -f ../.runner/runner.sock && echo removed
    mv ../.runner ../moved && echo moved
    echo x > ../.runner/planted && echo planted
    ln -s ../.runner link; echo x > link/planted && echo planted through a link
    sh -c 'echo x > ../.runner/planted' && echo planted by a child
    mkdir -p a b && echo data > a/file && mv a/file b/file && cat b/file
    echo scratch > \"$TMPDIR/scratch\" && cat \"$TMPDIR/scratch\"
    echo x > /dev/null && echo done";

#[tokio::test]
async fn a_job_cannot_change_the_socket_folder_but_works_everywhere_else() {
    if !can_protect_folders() {
        assert!(std::env::var_os("CI").is_none(), "CI must run this test on a kernel with Landlock");
        eprintln!("skipped: this kernel has no Landlock");
        return;
    }
    let (work, scratch) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (runner, snapshot) = (work.path().join(".runner"), work.path().join("snapshot"));
    std::fs::create_dir(&runner).unwrap();
    std::fs::create_dir(&snapshot).unwrap();
    std::fs::write(runner.join("runner.sock"), "socket").unwrap();
    let backend = SupervisedBackend::new(PathBuf::from(env!("CARGO_BIN_EXE_qgate"))).protecting(runner.clone());

    let result = backend.execute(request(&snapshot, scratch.path())).await;

    assert_eq!(result.exit_code, Some(0), "{}", result.output_tail);
    assert_eq!(result.stdout, "data\nscratch\ndone\n", "{}", result.output_tail);
    let left: Vec<_> = std::fs::read_dir(&runner).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(left, ["runner.sock"]);
}

fn request(cwd: &Path, scratch: &Path) -> ExecRequest {
    ExecRequest {
        argv: vec!["sh".into(), "-c".into(), TAKE_SOCKET.into()],
        cwd: cwd.to_path_buf(),
        env: [("TMPDIR".to_string(), scratch.display().to_string())].into(),
        timeout_ms: 30_000,
        max_output_bytes: 8 * 1024,
        capture_stdout: true,
        ..ExecRequest::default()
    }
}
