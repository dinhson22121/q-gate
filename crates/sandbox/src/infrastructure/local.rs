use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

#[cfg(target_os = "linux")]
use super::orphans::{OrphanKeeper, Registration};
use crate::application::ExecBackend;
use crate::domain::{ExecRequest, ExecResult, FailureKind, INHERITED_ENV_VARS, OutputTail, validate};

const READ_CHUNK_BYTES: usize = 4096;
const DRAIN_GRACE: Duration = Duration::from_secs(2);
const HOMES_DROPPED_WHEN_MISSING: &[&str] = &["JAVA_HOME", "MAVEN_HOME"];
pub const SUPERVISE_COMMAND: &str = "supervise-job";
pub const PROTECT_OPTION: &str = "--protect";
const SUPERVISOR_STOP_GRACE: Duration = Duration::from_secs(10);
const SCRATCH_HOME_PREFIX: &str = "qgate-exec-home-";

#[derive(Debug, Clone, Copy, Default)]
pub struct LocalBackend;

impl ExecBackend for LocalBackend {
    fn execute(&self, request: ExecRequest) -> BoxFuture<'_, ExecResult> {
        Box::pin(run(request, None))
    }
}

#[cfg(target_os = "linux")]
#[derive(Debug, Clone)]
pub struct SupervisedBackend {
    supervisor: PathBuf,
    orphans: Option<OrphanKeeper>,
    protected: Option<PathBuf>,
}

#[cfg(target_os = "linux")]
impl SupervisedBackend {
    pub fn new(supervisor: PathBuf) -> Self {
        Self { supervisor, orphans: None, protected: None }
    }

    /// Keeps jobs from changing this folder. The kernel must support it, see `can_protect_folders`.
    pub fn protecting(self, folder: PathBuf) -> Self {
        Self { protected: Some(folder), ..self }
    }

    /// Turns the calling process into the parent of orphaned processes and stops every child it did not start
    /// here. Only for a process that runs nothing but jobs.
    pub fn stopping_orphans(self) -> std::io::Result<Self> {
        Ok(Self { orphans: Some(OrphanKeeper::new()?), ..self })
    }
}

#[cfg(target_os = "linux")]
impl ExecBackend for SupervisedBackend {
    fn execute(&self, request: ExecRequest) -> BoxFuture<'_, ExecResult> {
        Box::pin(async move {
            let supervision = Supervision {
                program: &self.supervisor,
                orphans: self.orphans.as_ref(),
                protected: self.protected.as_deref(),
            };
            let Some(orphans) = &self.orphans else { return run(request, Some(&supervision)).await };
            orphans.stop_orphans().await;
            let result = run(request, Some(&supervision)).await;
            orphans.stop_orphans().await;
            result
        })
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct Supervision<'a> {
    program: &'a Path,
    #[cfg(target_os = "linux")]
    orphans: Option<&'a OrphanKeeper>,
    protected: Option<&'a Path>,
}

async fn run(request: ExecRequest, supervisor: Option<&Supervision<'_>>) -> ExecResult {
    let started = Instant::now();
    let mut result = run_unmeasured(&request, supervisor).await;
    result.duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    result
}

async fn run_unmeasured(request: &ExecRequest, supervisor: Option<&Supervision<'_>>) -> ExecResult {
    if let Err(reason) = validate(request) {
        return ExecResult::failed(FailureKind::Rejected, reason);
    }
    let (program, args) = request.argv.split_first().expect("validated: argv is not empty");
    let env = child_env(inherited_env(), &request.env);
    let scratch_home = match scratch_home_if_missing(&env) {
        Ok(home) => home,
        Err(e) => return ExecResult::failed(FailureKind::SpawnFailed, format!("cannot create a HOME directory: {e}")),
    };
    let path = program_path(&request.cwd, program);
    if supervisor.is_some()
        && let Err(kind) = find_program(&path, env.get("PATH"))
    {
        return ExecResult::failed(kind, format!("failed to start '{program}': not found or not executable"));
    }
    let mut command = job_command(&path, supervisor);
    command
        .args(args)
        .env_clear()
        .envs(&env)
        .current_dir(&request.cwd)
        .stdin(if request.stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(supervisor.is_none());
    if let Some(home) = &scratch_home {
        command.env("HOME", home.path());
    }
    #[cfg(unix)]
    command.process_group(0);
    let (mut child, _registration) = match spawn(&mut command, supervisor) {
        Ok(started) => started,
        Err(e) => {
            let kind =
                if e.kind() == std::io::ErrorKind::NotFound { FailureKind::NotFound } else { FailureKind::SpawnFailed };
            return ExecResult::failed(kind, format!("failed to start '{program}': {e}"));
        }
    };
    if let (Some(payload), Some(mut stdin)) = (request.stdin.clone(), child.stdin.take()) {
        tokio::spawn(async move {
            let _ = stdin.write_all(payload.as_bytes()).await;
            let _ = stdin.shutdown().await;
        });
    }
    let mut job = RunningJob::of(&child, supervisor.is_some());
    let mut tail = OutputTail::new(request.max_output_bytes);
    let mut stdout_tail = request.capture_stdout.then(|| OutputTail::new(request.max_output_bytes));
    let timeout = Duration::from_millis(request.timeout_ms);
    let waited = tokio::time::timeout(timeout, collect(&mut child, &mut tail, stdout_tail.as_mut())).await;
    let stdout = stdout_tail.map(|t| t.render()).unwrap_or_default();
    match waited {
        Ok(Ok(status)) => {
            job.ended();
            ExecResult { exit_code: status.code(), output_tail: tail.render(), stdout, ..ExecResult::default() }
        }
        Ok(Err(e)) => ExecResult {
            output_tail: tail.render(),
            stdout,
            ..ExecResult::failed(FailureKind::SpawnFailed, format!("failed to wait for '{program}': {e}"))
        },
        Err(_) => {
            job.stop();
            if supervisor.is_none() || tokio::time::timeout(SUPERVISOR_STOP_GRACE, child.wait()).await.is_err() {
                let _ = child.kill().await;
            }
            ExecResult { timed_out: true, output_tail: tail.render(), stdout, ..ExecResult::default() }
        }
    }
}

#[cfg(target_os = "linux")]
fn spawn(
    command: &mut Command,
    supervisor: Option<&Supervision<'_>>,
) -> std::io::Result<(Child, Option<Registration>)> {
    match supervisor.and_then(|s| s.orphans) {
        Some(orphans) => orphans.spawn(command).map(|(child, registration)| (child, Some(registration))),
        None => command.spawn().map(|child| (child, None)),
    }
}

#[cfg(not(target_os = "linux"))]
fn spawn(command: &mut Command, _supervisor: Option<&Supervision<'_>>) -> std::io::Result<(Child, ())> {
    command.spawn().map(|child| (child, ()))
}

fn job_command(path: &Path, supervisor: Option<&Supervision<'_>>) -> Command {
    let Some(supervisor) = supervisor else { return Command::new(path) };
    let mut command = Command::new(supervisor.program);
    command.arg(SUPERVISE_COMMAND);
    if let Some(folder) = supervisor.protected {
        command.arg(PROTECT_OPTION).arg(folder);
    }
    command.arg(path);
    command
}

fn find_program(program: &Path, search_path: Option<&String>) -> Result<(), FailureKind> {
    if program.is_absolute() || program.components().count() > 1 {
        return match program {
            missing if !missing.is_file() => Err(FailureKind::NotFound),
            file if !is_executable(file) => Err(FailureKind::SpawnFailed),
            _ => Ok(()),
        };
    }
    let found = search_path.is_some_and(|dirs| {
        std::env::split_paths(dirs).map(|dir| dir.join(program)).any(|file| file.is_file() && is_executable(&file))
    });
    if found { Ok(()) } else { Err(FailureKind::NotFound) }
}

#[cfg(unix)]
fn is_executable(file: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    const ANY_EXECUTE_BIT: u32 = 0o111;
    file.metadata().is_ok_and(|m| m.permissions().mode() & ANY_EXECUTE_BIT != 0)
}

#[cfg(not(unix))]
fn is_executable(_file: &Path) -> bool {
    true
}

fn program_path(cwd: &Path, program: &str) -> PathBuf {
    if program.starts_with("./") || program.starts_with("../") { cwd.join(program) } else { PathBuf::from(program) }
}

fn child_env(inherited: Vec<(String, String)>, extra: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = inherited
        .into_iter()
        .filter(|(name, value)| !HOMES_DROPPED_WHEN_MISSING.contains(&name.as_str()) || Path::new(value).is_dir())
        .collect();
    env.extend(extra.iter().map(|(name, value)| (name.clone(), value.clone())));
    env
}

fn inherited_env() -> Vec<(String, String)> {
    INHERITED_ENV_VARS
        .iter()
        .filter_map(|name| std::env::var(name).ok().map(|value| ((*name).to_string(), value)))
        .collect()
}

fn scratch_home_if_missing(env: &BTreeMap<String, String>) -> std::io::Result<Option<tempfile::TempDir>> {
    if env.contains_key("HOME") {
        return Ok(None);
    }
    tempfile::Builder::new().prefix(SCRATCH_HOME_PREFIX).tempdir().map(Some)
}

struct RunningJob {
    #[cfg(unix)]
    pid: Option<libc::pid_t>,
    supervised: bool,
}

impl RunningJob {
    #[cfg(unix)]
    fn of(child: &Child, supervised: bool) -> Self {
        Self { pid: child.id().and_then(|id| libc::pid_t::try_from(id).ok()), supervised }
    }

    #[cfg(not(unix))]
    fn of(_child: &Child, supervised: bool) -> Self {
        Self { supervised }
    }

    fn ended(&mut self) {
        if self.supervised {
            #[cfg(unix)]
            self.pid.take();
        } else {
            self.stop();
        }
    }

    fn stop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.pid.take() {
            // SAFETY: plain syscalls without memory arguments; `pid` is the child and group created at spawn.
            unsafe {
                if self.supervised {
                    libc::kill(pid, libc::SIGTERM);
                } else {
                    libc::killpg(pid, libc::SIGKILL);
                }
            }
        }
    }
}

impl Drop for RunningJob {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn collect(
    child: &mut Child,
    tail: &mut OutputTail,
    stdout_tail: Option<&mut OutputTail>,
) -> std::io::Result<ExitStatus> {
    let reading = read_streams(child.stdout.take(), child.stderr.take(), tail, stdout_tail);
    tokio::pin!(reading);
    tokio::select! {
        () = &mut reading => child.wait().await,
        status = child.wait() => {
            let _ = tokio::time::timeout(DRAIN_GRACE, reading).await;
            status
        }
    }
}

async fn read_streams<A: AsyncRead + Unpin, B: AsyncRead + Unpin>(
    mut stdout: Option<A>,
    mut stderr: Option<B>,
    tail: &mut OutputTail,
    mut stdout_tail: Option<&mut OutputTail>,
) {
    let mut out_buf = [0u8; READ_CHUNK_BYTES];
    let mut err_buf = [0u8; READ_CHUNK_BYTES];
    while stdout.is_some() || stderr.is_some() {
        tokio::select! {
            read = read_some(&mut stdout, &mut out_buf) => consume(tail, stdout_tail.as_deref_mut(), read, &out_buf, &mut stdout),
            read = read_some(&mut stderr, &mut err_buf) => consume(tail, None, read, &err_buf, &mut stderr),
        }
    }
}

async fn read_some<R: AsyncRead + Unpin>(reader: &mut Option<R>, buf: &mut [u8]) -> std::io::Result<usize> {
    match reader {
        Some(reader) => reader.read(buf).await,
        None => std::future::pending().await,
    }
}

fn consume<R>(
    tail: &mut OutputTail,
    extra: Option<&mut OutputTail>,
    read: std::io::Result<usize>,
    buf: &[u8],
    stream: &mut Option<R>,
) {
    match read {
        Ok(n) if n > 0 => {
            tail.push(&buf[..n]);
            if let Some(extra) = extra {
                extra.push(&buf[..n]);
            }
        }
        _ => *stream = None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(cwd: &Path, argv: &[&str], timeout_ms: u64) -> ExecRequest {
        ExecRequest {
            argv: argv.iter().map(|s| s.to_string()).collect(),
            cwd: cwd.to_path_buf(),
            env: BTreeMap::new(),
            timeout_ms,
            max_output_bytes: 8 * 1024,
            ..ExecRequest::default()
        }
    }

    async fn exec(request: ExecRequest) -> ExecResult {
        LocalBackend.execute(request).await
    }

    #[cfg(unix)]
    async fn exec_freshly_written(request: ExecRequest) -> ExecResult {
        const ATTEMPTS: u32 = 100;
        let mut result = exec(request.clone()).await;
        for _ in 1..ATTEMPTS {
            let busy = result.failure.as_ref().is_some_and(|f| f.message.contains("ext file busy"));
            if !busy {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            result = exec(request.clone()).await;
        }
        result
    }

    #[cfg(unix)]
    async fn group_is_gone(pgid: libc::pid_t) -> bool {
        for _ in 0..50 {
            // SAFETY: signal 0 only checks for existence.
            let alive = unsafe { libc::kill(-pgid, 0) } == 0;
            if !alive && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    }

    #[cfg(unix)]
    fn read_pgid(path: &Path) -> libc::pid_t {
        std::fs::read_to_string(path).unwrap().trim().parse().unwrap()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn captures_exit_code_and_interleaved_output() {
        let dir = tempfile::tempdir().unwrap();
        let result = exec(request(dir.path(), &["sh", "-c", "echo out; echo err >&2; exit 3"], 10_000)).await;
        assert_eq!(result.exit_code, Some(3));
        assert!(result.output_tail.contains("out") && result.output_tail.contains("err"));
        assert!(!result.timed_out && result.failure.is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn delivers_stdin_and_captures_stdout_separately_from_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let mut req = request(dir.path(), &["sh", "-c", "cat; echo diag >&2"], 10_000);
        req.stdin = Some("{\"ok\":true}\n".into());
        req.capture_stdout = true;
        let result = exec(req).await;
        assert!(result.success(), "{result:?}");
        assert_eq!(result.stdout, "{\"ok\":true}\n");
        assert!(result.output_tail.contains("diag"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_kills_the_whole_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("grandchild-survived");
        let script = format!("echo $$ > pgid; (sleep 2; touch '{}') & sleep 100 & sleep 100", marker.display());
        let started = Instant::now();
        let result = exec(request(dir.path(), &["sh", "-c", &script], 1000)).await;
        assert!(result.timed_out && result.exit_code.is_none());
        assert!(started.elapsed() < Duration::from_secs(10), "did not wait for the grandchildren");
        assert!(group_is_gone(read_pgid(&dir.path().join("pgid"))).await, "a process of the group survived");
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(!marker.exists(), "the background grandchild kept running");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelling_a_run_kills_the_whole_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let run = exec(request(dir.path(), &["sh", "-c", "echo $$ > pgid; sleep 100 & sleep 100"], 60_000));
        let cancelled = tokio::time::timeout(Duration::from_secs(1), run).await;
        assert!(cancelled.is_err(), "the run was cancelled");
        assert!(group_is_gone(read_pgid(&dir.path().join("pgid"))).await, "a process of the group survived the drop");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn background_processes_do_not_outlive_a_finished_run() {
        let dir = tempfile::tempdir().unwrap();
        let script = "echo $$ > pgid; sleep 100 >/dev/null 2>&1 & echo done";
        let result = exec(request(dir.path(), &["sh", "-c", script], 10_000)).await;
        assert!(result.success());
        assert!(group_is_gone(read_pgid(&dir.path().join("pgid"))).await);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn output_is_capped_to_the_requested_tail() {
        let dir = tempfile::tempdir().unwrap();
        let mut req =
            request(dir.path(), &["sh", "-c", "head -c 50000 /dev/zero | tr '\\0' 'a'; echo; echo end"], 10_000);
        req.max_output_bytes = 100;
        let result = exec(req).await;
        assert_eq!(result.output_tail, "end\n", "partial first line is dropped");
    }

    #[tokio::test]
    async fn missing_program_and_invalid_requests_are_failures() {
        let dir = tempfile::tempdir().unwrap();
        let result = exec(request(dir.path(), &["qgate-definitely-not-a-program"], 10_000)).await;
        let failure = result.failure.unwrap();
        assert_eq!(failure.kind, FailureKind::NotFound);
        assert!(failure.message.contains("failed to start 'qgate-definitely-not-a-program'"));
        let result = exec(request(dir.path(), &[], 10_000)).await;
        assert_eq!(result.failure.unwrap().kind, FailureKind::Rejected);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn environment_is_cleared_except_allow_list_and_request_vars() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: test-only; no other thread in this test reads this variable concurrently.
        unsafe { std::env::set_var("QGATE_SANDBOX_SECRET_SHOULD_NOT_LEAK", "s3cret") };
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("mvnw");
        std::fs::write(&script, "#!/bin/sh\nenv\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut req = request(dir.path(), &["./mvnw"], 30_000);
        req.env.insert("QGATE_EXTRA".into(), "given".into());
        let result = exec_freshly_written(req).await;
        assert!(result.success(), "{:?} {}", result.failure, result.output_tail);
        assert!(result.output_tail.contains("PATH=") && result.output_tail.contains("QGATE_EXTRA=given"));
        assert!(!result.output_tail.contains("s3cret"));
    }

    #[test]
    fn helpers() {
        assert_eq!(program_path(Path::new("/w"), "go"), PathBuf::from("go"));
        assert_eq!(program_path(Path::new("/w"), "../gradlew"), PathBuf::from("/w/../gradlew"));
        let inherited = vec![
            ("JAVA_HOME".to_string(), "/definitely/missing/java".to_string()),
            ("MAVEN_HOME".to_string(), std::env::temp_dir().display().to_string()),
            ("PATH".to_string(), "/bin".to_string()),
        ];
        let extra = BTreeMap::from([("PATH".to_string(), "/override".to_string())]);
        let env = child_env(inherited, &extra);
        assert!(!env.contains_key("JAVA_HOME") && env.contains_key("MAVEN_HOME"));
        assert_eq!(env["PATH"], "/override");
        assert!(scratch_home_if_missing(&BTreeMap::from([("HOME".into(), "/h".into())])).unwrap().is_none());
        assert!(scratch_home_if_missing(&BTreeMap::new()).unwrap().unwrap().path().is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn programs_are_found_like_the_system_does() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("tool");
        std::fs::write(&tool, "").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o644)).unwrap();
        let search_path = dir.path().to_string_lossy().into_owned();
        assert_eq!(find_program(&tool, None), Err(FailureKind::SpawnFailed));
        assert_eq!(find_program(Path::new("tool"), Some(&search_path)), Err(FailureKind::NotFound));
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(find_program(&tool, None), Ok(()));
        assert_eq!(find_program(Path::new("tool"), Some(&search_path)), Ok(()));
        assert_eq!(find_program(Path::new("tool"), None), Err(FailureKind::NotFound));
        assert_eq!(find_program(&dir.path().join("missing"), None), Err(FailureKind::NotFound));
    }
}
