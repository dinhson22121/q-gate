use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

use crate::application::EvalError;

const GIT: &str = "git";
const GIT_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_OUTPUT_BYTES: u64 = 256 * 1024 * 1024;
const IDENTITY_ARGS: &[&str] = &[
    "-c",
    "user.name=qgate-eval",
    "-c",
    "user.email=eval@qgate.invalid",
    "-c",
    "commit.gpgsign=false",
    "-c",
    "core.autocrlf=false",
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "protocol.allow=never",
    "-c",
    "core.sshCommand=false",
];
const ISOLATION_ENV: &[(&str, &str)] = &[
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_OPTIONAL_LOCKS", "0"),
    ("GIT_PAGER", "cat"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
];

pub(super) fn safe_directory_args(repo: &Path) -> Vec<String> {
    let canonical = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
    vec!["-c".to_string(), format!("safe.directory={}", canonical.display())]
}

pub(super) async fn git_bytes(cwd: &Path, args: &[&str]) -> Result<Vec<u8>, EvalError> {
    run_git(cwd, &[], args).await
}

pub(super) async fn user_repo_bytes(repo: &Path, args: &[&str]) -> Result<Vec<u8>, EvalError> {
    run_git(repo, &safe_directory_args(repo), args).await
}

pub(super) async fn user_repo_text(repo: &Path, args: &[&str]) -> Result<String, EvalError> {
    let bytes = user_repo_bytes(repo, args).await?;
    Ok(String::from_utf8_lossy(&bytes).trim().to_string())
}

pub(super) async fn user_repo_bytes_with_stdin(repo: &Path, args: &[&str], stdin: &[u8]) -> Result<Vec<u8>, EvalError> {
    run_git_with_input(repo, &safe_directory_args(repo), args, Some(stdin)).await
}

async fn run_git(cwd: &Path, extra_config: &[String], args: &[&str]) -> Result<Vec<u8>, EvalError> {
    run_git_with_input(cwd, extra_config, args, None).await
}

async fn run_git_with_input(
    cwd: &Path,
    extra_config: &[String],
    args: &[&str],
    input: Option<&[u8]>,
) -> Result<Vec<u8>, EvalError> {
    let mut child = Command::new(GIT)
        .args(IDENTITY_ARGS)
        .args(extra_config)
        .args(args)
        .envs(ISOLATION_ENV.iter().copied())
        .current_dir(cwd)
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| EvalError::Workspace(format!("cannot run git: {e}")))?;
    let writer = match (input, child.stdin.take()) {
        (Some(bytes), Some(mut pipe)) => {
            let bytes = bytes.to_vec();
            Some(tokio::spawn(async move { pipe.write_all(&bytes).await }))
        }
        _ => None,
    };
    let output = tokio::time::timeout(GIT_TIMEOUT, output_up_to(&mut child, MAX_OUTPUT_BYTES))
        .await
        .map_err(|_| EvalError::Workspace(format!("git {} timed out", args.join(" "))))?
        .map_err(|e| EvalError::Workspace(format!("cannot run git: {e}")))?;
    let written = match writer {
        Some(writer) => writer.await.map_err(|e| EvalError::Workspace(format!("cannot feed git: {e}")))?,
        None => Ok(()),
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(EvalError::Workspace(format!("git {} failed: {}", args.join(" "), stderr.trim())));
    }
    written.map_err(|e| EvalError::Workspace(format!("cannot feed git: {e}")))?;
    Ok(output.stdout)
}

async fn output_up_to(child: &mut Child, max_bytes: u64) -> std::io::Result<Output> {
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let (stdout, stderr) = tokio::try_join!(read_up_to(stdout, max_bytes), read_up_to(stderr, max_bytes))?;
    Ok(Output { status: child.wait().await?, stdout, stderr })
}

async fn read_up_to(stream: Option<impl AsyncRead + Unpin>, max_bytes: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(stream) = stream {
        stream.take(max_bytes + 1).read_to_end(&mut bytes).await?;
    }
    if bytes.len() as u64 > max_bytes {
        let message = format!("git printed more than {max_bytes} bytes");
        return Err(std::io::Error::new(std::io::ErrorKind::FileTooLarge, message));
    }
    Ok(bytes)
}

pub(super) async fn git_text(cwd: &Path, args: &[&str]) -> Result<String, EvalError> {
    let bytes = git_bytes(cwd, args).await?;
    Ok(String::from_utf8_lossy(&bytes).trim().to_string())
}

pub(super) fn is_safe_rev(rev: &str) -> bool {
    !rev.is_empty()
        && !rev.starts_with('-')
        && rev.len() <= 200
        && rev
            .chars()
            .all(|c| !c.is_control() && !c.is_whitespace() && !matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\'))
}
