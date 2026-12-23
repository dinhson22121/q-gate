use std::collections::HashMap;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, ExitStatus};
use std::time::{Duration, Instant};

use super::local::{PROTECT_OPTION, SUPERVISE_COMMAND};
use super::write_guard;

const CANNOT_START: i32 = 126;
const STOPPED: i32 = 143;
const CLEANUP_LIMIT: Duration = Duration::from_secs(5);
const CLEANUP_PAUSE: Duration = Duration::from_millis(10);

enum Wake {
    Stop,
    ChildChanged,
}

pub fn supervise(argv: &[OsString]) -> i32 {
    let (protected, argv) = match argv {
        [option, folder, job @ ..] if option == PROTECT_OPTION => (Some(Path::new(folder)), job),
        job => (None, job),
    };
    let Some((program, args)) = argv.split_first() else {
        eprintln!("{SUPERVISE_COMMAND}: no command given");
        return CANNOT_START;
    };
    if let Err(e) = adopt_orphans() {
        eprintln!("{SUPERVISE_COMMAND}: cannot adopt orphaned processes: {e}");
        return CANNOT_START;
    }
    if let Some(folder) = protected
        && let Err(e) = write_guard::protect(folder)
    {
        eprintln!("{SUPERVISE_COMMAND}: cannot protect {}: {e}", folder.display());
        return CANNOT_START;
    }
    let signals = blocked_signals();
    let mut command = Command::new(program);
    command.args(args).process_group(0);
    // SAFETY: `prepare_job` only makes async-signal-safe syscalls and does not allocate.
    unsafe { command.pre_exec(prepare_job) };
    let job = match command.spawn() {
        Ok(child) => child.id().cast_signed(),
        Err(e) => {
            eprintln!("failed to start '{}': {e}", program.to_string_lossy());
            return CANNOT_START;
        }
    };
    let status = wait_for(job, &signals);
    if !stop_children() {
        eprintln!("{SUPERVISE_COMMAND}: some processes of this job could not be stopped");
    }
    match status {
        None => STOPPED,
        Some(status) => status.code().unwrap_or_else(|| die_by_signal()),
    }
}

fn prepare_job() -> std::io::Result<()> {
    // SAFETY: `none` is initialised by sigemptyset before use; the other calls take no memory arguments.
    let failed = unsafe {
        let mut none = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut()) != 0
            || libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0
    };
    if failed { Err(std::io::Error::last_os_error()) } else { Ok(()) }
}

pub(super) fn adopt_orphans() -> std::io::Result<()> {
    // SAFETY: plain syscall without memory arguments.
    match unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

fn blocked_signals() -> libc::sigset_t {
    // SAFETY: `set` is initialised by sigemptyset before any other use and outlives the calls.
    unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGCHLD] {
            libc::sigaddset(&mut set, signal);
        }
        libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    }
}

fn next_signal(signals: &libc::sigset_t) -> Wake {
    loop {
        // SAFETY: `signals` is a valid set; a null info pointer is allowed.
        match unsafe { libc::sigwaitinfo(signals, std::ptr::null_mut()) } {
            libc::SIGCHLD => return Wake::ChildChanged,
            libc::SIGTERM | libc::SIGINT => return Wake::Stop,
            _ => {}
        }
    }
}

fn wait_for(job: libc::pid_t, signals: &libc::sigset_t) -> Option<ExitStatus> {
    loop {
        if let Wake::Stop = next_signal(signals) {
            return None;
        }
        while let Reaped::Child(pid, status) = reap() {
            if pid == job {
                return Some(status);
            }
        }
    }
}

enum Reaped {
    Child(libc::pid_t, ExitStatus),
    StillRunning,
    NoChildren,
}

fn reap() -> Reaped {
    let mut status = 0;
    loop {
        // SAFETY: `status` is a valid pointer for the duration of the call.
        match unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) } {
            0 => return Reaped::StillRunning,
            pid if pid > 0 => return Reaped::Child(pid, ExitStatus::from_raw(status)),
            _ if std::io::Error::last_os_error().kind() == ErrorKind::Interrupted => {}
            _ => return Reaped::NoChildren,
        }
    }
}

fn stop_children() -> bool {
    let started = Instant::now();
    while started.elapsed() < CLEANUP_LIMIT {
        kill_trees(&children());
        loop {
            match reap() {
                Reaped::Child(..) => {}
                Reaped::StillRunning => break,
                Reaped::NoChildren => return true,
            }
        }
        std::thread::sleep(CLEANUP_PAUSE);
    }
    false
}

pub(super) fn children() -> Vec<libc::pid_t> {
    let me = std::process::id().cast_signed();
    processes().into_iter().filter(|&(_, parent)| parent == me).map(|(pid, _)| pid).collect()
}

/// Kills these processes with everything below them, so a long chain does not need one sweep per level.
pub(super) fn kill_trees(roots: &[libc::pid_t]) {
    for pid in with_descendants(roots, &processes()) {
        // SAFETY: plain syscall without memory arguments.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
}

fn processes() -> Vec<(libc::pid_t, libc::pid_t)> {
    let Ok(entries) = std::fs::read_dir("/proc") else { return Vec::new() };
    entries
        .flatten()
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse().ok()?;
            Some((pid, parent_of(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)?))
        })
        .collect()
}

/// True when the runner started this process, directly or through other processes. A process that is already gone
/// counts as one of its jobs, because nobody can tell where it came from.
pub(super) fn started_by_me(pid: libc::pid_t) -> bool {
    descends_from(pid, std::process::id().cast_signed(), |pid| {
        parent_of(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
    })
}

fn descends_from(pid: libc::pid_t, ancestor: libc::pid_t, parent: impl Fn(libc::pid_t) -> Option<libc::pid_t>) -> bool {
    let mut current = pid;
    while current != ancestor {
        match parent(current) {
            None => return true,
            Some(0) => return false,
            Some(above) if above == ancestor => return true,
            Some(above) => current = above,
        }
    }
    false
}

fn with_descendants(roots: &[libc::pid_t], processes: &[(libc::pid_t, libc::pid_t)]) -> Vec<libc::pid_t> {
    let mut children: HashMap<libc::pid_t, Vec<libc::pid_t>> = HashMap::new();
    for &(pid, parent) in processes {
        children.entry(parent).or_default().push(pid);
    }
    let mut found = roots.to_vec();
    let mut next = 0;
    while let Some(pid) = found.get(next).copied() {
        found.extend(children.remove(&pid).unwrap_or_default());
        next += 1;
    }
    found
}

fn parent_of(stat: &str) -> Option<libc::pid_t> {
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

fn die_by_signal() -> ! {
    // SAFETY: plain syscall on the calling process; SIGKILL cannot be blocked, so it does not return.
    unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
    std::process::abort()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_parent_is_read_after_the_last_parenthesis_of_the_name() {
        assert_eq!(parent_of("42 (sh) S 7 42 42 0"), Some(7));
        assert_eq!(parent_of("42 (a) S 1 (b)) R 9 42"), Some(9));
        assert_eq!(parent_of("broken"), None);
    }

    #[test]
    fn a_tree_is_found_with_every_level_and_nothing_else() {
        let processes = [(10, 1), (11, 10), (12, 11), (13, 10), (20, 1), (21, 20)];
        let mut found = with_descendants(&[10], &processes);
        found.sort_unstable();
        assert_eq!(found, [10, 11, 12, 13]);
        assert!(with_descendants(&[], &processes).is_empty());
    }

    #[test]
    fn jobs_are_recognised_by_their_ancestors() {
        let parent =
            |pid| [(1, 0), (5, 1), (10, 5), (11, 10), (20, 0), (30, 29)].iter().find(|p| p.0 == pid).map(|p| p.1);
        assert!(descends_from(10, 5, parent) && descends_from(11, 5, parent));
        assert!(!descends_from(5, 5, parent), "the runner itself is not a job");
        assert!(!descends_from(1, 5, parent) && !descends_from(20, 5, parent));
        assert!(descends_from(30, 5, parent) && descends_from(99, 5, parent), "a process that is gone counts as a job");
    }

    #[test]
    fn a_missing_command_is_refused() {
        assert_eq!(supervise(&[]), CANNOT_START);
        assert_eq!(supervise(&[PROTECT_OPTION.into(), "/tmp".into()]), CANNOT_START);
    }
}
