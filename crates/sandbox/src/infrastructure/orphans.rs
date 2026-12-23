use std::collections::HashSet;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::process::{Child, Command};

use super::supervisor::{adopt_orphans, children};

const STOP_LIMIT: Duration = Duration::from_secs(5);
const STOP_PAUSE: Duration = Duration::from_millis(10);

type LivePids = Arc<Mutex<HashSet<libc::pid_t>>>;

#[derive(Debug, Clone)]
pub(super) struct OrphanKeeper {
    supervisors: LivePids,
}

pub(super) struct Registration {
    supervisors: LivePids,
    pid: Option<libc::pid_t>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        if let Some(pid) = self.pid {
            lock(&self.supervisors).remove(&pid);
        }
    }
}

impl OrphanKeeper {
    pub(super) fn new() -> io::Result<Self> {
        adopt_orphans()?;
        Ok(Self { supervisors: LivePids::default() })
    }

    pub(super) fn spawn(&self, command: &mut Command) -> io::Result<(Child, Registration)> {
        // Held across the spawn, so a sweep never sees a supervisor that is not registered yet.
        let mut supervisors = lock(&self.supervisors);
        let child = command.spawn()?;
        let pid = child.id().map(u32::cast_signed);
        supervisors.extend(pid);
        Ok((child, Registration { supervisors: self.supervisors.clone(), pid }))
    }

    pub(super) async fn stop_orphans(&self) {
        let started = Instant::now();
        while self.kill_orphans() {
            if started.elapsed() > STOP_LIMIT {
                eprintln!("qgate runner: some processes left by a job could not be stopped");
                return;
            }
            tokio::time::sleep(STOP_PAUSE).await;
        }
    }

    fn kill_orphans(&self) -> bool {
        let supervisors = lock(&self.supervisors);
        let orphans: Vec<_> = children().into_iter().filter(|pid| !supervisors.contains(pid)).collect();
        for &pid in &orphans {
            // SAFETY: plain syscalls; an unreaped child keeps its pid, and a null status pointer is allowed.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
                libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG);
            }
        }
        !orphans.is_empty()
    }
}

fn lock(supervisors: &LivePids) -> MutexGuard<'_, HashSet<libc::pid_t>> {
    supervisors.lock().unwrap_or_else(PoisonError::into_inner)
}
