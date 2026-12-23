use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::Serialize;
use tokio::time::{MissedTickBehavior, interval};

use super::activity::RunActivity;
use super::ports::{AppliedChange, ChangeApplier, ChangeError, ChangeLimits, ChangeNotifier, JobStore};
use crate::domain::{Job, JobKind, JobStatus};

const TICK: Duration = Duration::from_secs(1);
const HISTORY_LIMIT_MAX: u32 = 100;
const APPLY_GRACE_SECS: i64 = 300;
const PERSIST_ATTEMPTS: u32 = 3;
const PERSIST_RETRY_DELAY: Duration = Duration::from_millis(200);
const INTERRUPTED: &str = "qgate stopped while applying this change; check the settings history for the result";

pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;
pub type Limits = Arc<dyn Fn() -> ChangeLimits + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangeStatus {
    pub job: Option<Job>,
    pub running: usize,
    pub queued: usize,
    pub waited_secs: u64,
    pub remaining_secs: u64,
}

pub struct ChangeoverService {
    store: Arc<dyn JobStore>,
    applier: Arc<dyn ChangeApplier>,
    notifier: Arc<dyn ChangeNotifier>,
    activity: Arc<RunActivity>,
    now: Clock,
    limits: Limits,
    queue_gate: Mutex<()>,
}

pub struct ChangeRequest {
    pub kind: JobKind,
    pub requested_by: String,
    pub label: String,
    pub payload: String,
    pub confirm_loosening: bool,
    pub confirm_checks: bool,
}

fn storage(error: crate::domain::TransitionError) -> ChangeError {
    ChangeError::Storage(error.to_string())
}

impl ChangeoverService {
    pub fn new(
        store: Arc<dyn JobStore>,
        applier: Arc<dyn ChangeApplier>,
        notifier: Arc<dyn ChangeNotifier>,
        activity: Arc<RunActivity>,
        now: Clock,
        limits: Limits,
    ) -> Self {
        Self { store, applier, notifier, activity, now, limits, queue_gate: Mutex::new(()) }
    }

    pub fn activity(&self) -> &Arc<RunActivity> {
        &self.activity
    }

    pub fn recover(&self) -> Result<(), ChangeError> {
        let Some(mut job) = self.store.active()? else { return Ok(()) };
        if job.status == JobStatus::Applying {
            job.fail((self.now)(), INTERRUPTED).map_err(storage)?;
            self.store.transition(&job, JobStatus::Applying)?;
            return Ok(());
        }
        self.activity.pause();
        Ok(())
    }

    pub async fn request(&self, request: ChangeRequest) -> Result<Job, ChangeError> {
        let now = (self.now)();
        let limits = (self.limits)();
        if let Some(active) = self.store.active()? {
            return Err(ChangeError::Busy(format!(
                "a {} is already {}; wait for it or cancel it first",
                active.kind.as_str(),
                active.status.as_str()
            )));
        }
        if request.kind == JobKind::Restart {
            self.check_cooldown(now, limits.restart_cooldown_secs)?;
        }
        let mut job = Job::pending(
            request.kind,
            &request.requested_by,
            &request.label,
            request.payload,
            now,
            limits.drain_timeout_secs,
        );
        job.confirm_loosening = request.confirm_loosening;
        job.confirm_checks = request.confirm_checks;
        job.id = self.pause_and_insert(&job)?;
        self.notify(&job, "queued").await;
        Ok(job)
    }

    fn lock_queue(&self) -> MutexGuard<'_, ()> {
        self.queue_gate.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn pause_and_insert(&self, job: &Job) -> Result<i64, ChangeError> {
        let _gate = self.lock_queue();
        self.activity.pause();
        let inserted = self.store.insert(job);
        if inserted.is_err() && matches!(self.store.active(), Ok(None)) {
            self.activity.resume();
        }
        inserted
    }

    fn active_or_resume(&self) -> Result<Option<Job>, ChangeError> {
        let _gate = self.lock_queue();
        let active = self.store.active()?;
        if active.is_none() && self.activity.is_paused() {
            self.activity.resume();
        }
        Ok(active)
    }

    pub(super) fn resume_after(&self, finished: &Job) {
        let _gate = self.lock_queue();
        let another_is_active = matches!(self.store.active(), Ok(Some(active)) if active.id != finished.id);
        if !another_is_active {
            self.activity.resume();
        }
    }

    fn resume_unless_lost(&self, job: &Job, saved: &Result<bool, ChangeError>) {
        if !matches!(saved, Ok(false)) {
            self.resume_after(job);
        }
    }

    fn check_cooldown(&self, now: i64, cooldown_secs: u64) -> Result<(), ChangeError> {
        let Some(last) = self.store.last_finished(JobKind::Restart)? else { return Ok(()) };
        let elapsed = u64::try_from(now.saturating_sub(last.finished_at.unwrap_or(last.created_at))).unwrap_or(0);
        match cooldown_secs.checked_sub(elapsed).filter(|remaining| *remaining > 0) {
            Some(remaining_secs) => Err(ChangeError::Cooldown { remaining_secs }),
            None => Ok(()),
        }
    }

    pub async fn cancel(&self) -> Result<Job, ChangeError> {
        let Some(mut job) = self.store.active()? else {
            return Err(ChangeError::NotCancellable("there is no pending change to cancel".into()));
        };
        job.cancel((self.now)())
            .map_err(|_| ChangeError::NotCancellable("the change is already being applied".into()))?;
        if !self.store.transition(&job, JobStatus::Pending)? {
            return Err(ChangeError::NotCancellable("the change is already being applied".into()));
        }
        self.resume_after(&job);
        self.notify(&job, "cancelled").await;
        Ok(job)
    }

    pub fn status(&self) -> Result<ChangeStatus, ChangeError> {
        let now = (self.now)();
        let job = match self.store.active()? {
            Some(active) => Some(active),
            None => self.store.latest()?,
        };
        let pending = job.as_ref().filter(|j| j.status == JobStatus::Pending);
        let waited = pending.map_or(0, |j| now.saturating_sub(j.created_at));
        let remaining = pending.map_or(0, |j| j.deadline_at.saturating_sub(now));
        Ok(ChangeStatus {
            running: self.activity.running(),
            queued: self.activity.queued(),
            waited_secs: u64::try_from(waited).unwrap_or(0),
            remaining_secs: u64::try_from(remaining).unwrap_or(0),
            job,
        })
    }

    pub fn history(&self, limit: u32) -> Result<Vec<Job>, ChangeError> {
        self.store.recent(limit.clamp(1, HISTORY_LIMIT_MAX))
    }

    pub async fn tick(&self) -> Result<(), ChangeError> {
        let Some(mut job) = self.active_or_resume()? else { return Ok(()) };
        let now = (self.now)();
        if job.status == JobStatus::Applying {
            return self.expire_stuck(&mut job, now).await;
        }
        let running = self.activity.running();
        if running == 0 {
            return self.apply(&mut job).await;
        }
        if job.timed_out(now) {
            let reason = format!(
                "timed out after {}s: {running} review(s) were still running; the previous settings stay in force",
                (self.limits)().drain_timeout_secs
            );
            return self.finish_failed(&mut job, &reason).await;
        }
        Ok(())
    }

    async fn expire_stuck(&self, job: &mut Job, now: i64) -> Result<(), ChangeError> {
        if now < job.deadline_at.saturating_add(APPLY_GRACE_SECS) {
            return Ok(());
        }
        self.finish_failed(job, INTERRUPTED).await
    }

    async fn apply(&self, job: &mut Job) -> Result<(), ChangeError> {
        job.start_applying().map_err(storage)?;
        if !self.store.transition(job, JobStatus::Pending)? {
            return Ok(());
        }
        match self.applier.apply(job).await {
            Ok(AppliedChange { version }) => {
                job.succeed((self.now)(), version).map_err(storage)?;
                let saved = self.persist(job, JobStatus::Applying).await;
                self.resume_unless_lost(job, &saved);
                if saved? {
                    self.notify(job, "applied").await;
                }
                Ok(())
            }
            Err(reason) => self.finish_failed(job, &reason).await,
        }
    }

    async fn finish_failed(&self, job: &mut Job, reason: &str) -> Result<(), ChangeError> {
        let expected = job.status;
        job.fail((self.now)(), reason).map_err(storage)?;
        let saved = self.persist(job, expected).await;
        self.resume_unless_lost(job, &saved);
        if saved? {
            self.notify(job, "failed").await;
        }
        Ok(())
    }

    async fn persist(&self, job: &Job, expected: JobStatus) -> Result<bool, ChangeError> {
        let mut attempt = 1;
        loop {
            match self.store.transition(job, expected) {
                Err(error) if attempt >= PERSIST_ATTEMPTS => return Err(error),
                Err(_) => {
                    attempt += 1;
                    tokio::time::sleep(PERSIST_RETRY_DELAY).await;
                }
                done => return done,
            }
        }
    }

    async fn notify(&self, job: &Job, outcome: &str) {
        let title = format!("qgate: {} {outcome}", job.kind.as_str());
        let detail = job.reason.clone().map(|r| format!(" ({r})")).unwrap_or_default();
        self.notifier.notify(&title, &format!("{} requested by {}{detail}", job.label, job.requested_by)).await;
    }

    pub async fn run(&self, stop: impl Future<Output = ()>) {
        let mut ticker = interval(TICK);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        tokio::pin!(stop);
        loop {
            tokio::select! {
                biased;
                () = &mut stop => return,
                _ = ticker.tick() => {}
            }
            if let Err(error) = self.tick().await {
                eprintln!("qgate changes: {error}");
            }
        }
    }
}
