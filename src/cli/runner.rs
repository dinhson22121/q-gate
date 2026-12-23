use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};

use super::args::RunnerArgs;
use super::serve::wait_for_termination;
use super::{EXIT_ERROR, EXIT_OK};
use qgate_sandbox::application::{ExecBackend, RunConfined};
use qgate_sandbox::infrastructure::{ENV_WORK_DIR, RemoteBackend, RunnerServer, bind_socket, has_default_route};

const DEFAULT_WORK_ROOT: &str = "/work";
const OPEN_NETWORK: &str = "refusing to start: this container has a route to other networks, so untrusted code could \
     reach the dashboard, which has no login. Attach qgate-runner only to an internal Docker network, as in \
     docker/compose.qgate.yml, or set QGATE_RUNNER_NETWORK=none";

#[cfg(target_os = "linux")]
pub fn supervise_if_asked() {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|name| name == qgate_sandbox::infrastructure::SUPERVISE_COMMAND) {
        std::process::exit(qgate_sandbox::infrastructure::supervise(&args.collect::<Vec<_>>()));
    }
}

#[cfg(target_os = "linux")]
fn job_backend(socket: &Path) -> Result<Arc<dyn ExecBackend>> {
    let qgate = std::env::current_exe().context("cannot find the qgate program")?;
    let backend = qgate_sandbox::infrastructure::SupervisedBackend::new(qgate)
        .stopping_orphans()
        .context("cannot adopt the processes that jobs leave behind")?;
    let folder = socket.parent().filter(|_| qgate_sandbox::infrastructure::can_protect_folders());
    let Some(folder) = folder else {
        eprintln!("qgate: warning: this kernel has no Landlock, so jobs can write to the runner socket folder");
        return Ok(Arc::new(backend));
    };
    Ok(Arc::new(backend.protecting(folder.to_path_buf())))
}

#[cfg(not(target_os = "linux"))]
fn job_backend(_socket: &Path) -> Result<Arc<dyn ExecBackend>> {
    Ok(Arc::new(qgate_sandbox::infrastructure::LocalBackend))
}

pub async fn runner(args: &RunnerArgs) -> Result<ExitCode> {
    if args.check {
        return Ok(match RemoteBackend::new(&args.socket).ping().await {
            Ok(()) => ExitCode::from(EXIT_OK),
            Err(e) => {
                eprintln!("qgate runner: {e}");
                ExitCode::from(EXIT_ERROR)
            }
        });
    }
    let root = work_root(args.work_root.as_deref(), |name| std::env::var(name).ok());
    let use_case = RunConfined::new(job_backend(&args.socket)?, &root)
        .with_context(|| format!("work root {} does not exist", root.display()))?;
    ensure!(!has_default_route(), OPEN_NETWORK);
    let listener = bind_socket(&args.socket)?;
    eprintln!(
        "qgate runner: listening on {} (work root {}, {} jobs at a time)",
        args.socket.display(),
        use_case.root().display(),
        args.max_jobs.max(1)
    );
    let served = RunnerServer::new(Arc::new(use_case), args.max_jobs).serve(listener, wait_for_termination()).await;
    let _ = std::fs::remove_file(&args.socket);
    served.map(|()| ExitCode::from(EXIT_OK))
}

fn work_root(flag: Option<&Path>, env: impl Fn(&str) -> Option<String>) -> PathBuf {
    flag.map(Path::to_path_buf)
        .or_else(|| env(ENV_WORK_DIR).filter(|v| !v.trim().is_empty()).map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from(DEFAULT_WORK_ROOT))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_root_prefers_flag_then_env_then_default() {
        let env = |value: &'static str| move |_: &str| Some(value.to_string());
        assert_eq!(work_root(Some(Path::new("/w")), env("/e")), PathBuf::from("/w"));
        assert_eq!(work_root(None, env("/e")), PathBuf::from("/e"));
        assert_eq!(work_root(None, env(" ")), PathBuf::from(DEFAULT_WORK_ROOT));
        assert_eq!(work_root(None, |_: &str| None), PathBuf::from(DEFAULT_WORK_ROOT));
    }

    #[tokio::test]
    async fn check_fails_without_a_runner_and_serving_needs_the_work_root() {
        let dir = tempfile::Builder::new().prefix("qr").tempdir_in("/tmp").unwrap();
        let args = RunnerArgs { socket: dir.path().join("s.sock"), work_root: None, max_jobs: 1, check: true };
        assert_eq!(runner(&args).await.unwrap(), ExitCode::from(EXIT_ERROR));
        let args = RunnerArgs { work_root: Some(dir.path().join("missing")), check: false, ..args };
        assert!(runner(&args).await.unwrap_err().to_string().contains("does not exist"));
    }
}
