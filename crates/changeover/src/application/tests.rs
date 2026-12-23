use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;

use super::*;
use crate::domain::{Job, JobKind, JobStatus};

type Hook = Box<dyn FnOnce(&MemoryJobs) + Send>;

#[derive(Default)]
struct MemoryJobs {
    jobs: Mutex<Vec<Job>>,
    fail_transition: Mutex<Option<(JobStatus, u32)>>,
    fail_insert: std::sync::atomic::AtomicBool,
    after_active: Mutex<Option<Hook>>,
}

impl MemoryJobs {
    fn force(&self, status: JobStatus) {
        let mut jobs = self.jobs.lock().unwrap();
        jobs.last_mut().unwrap().status = status;
    }
}

impl JobStore for MemoryJobs {
    fn insert(&self, job: &Job) -> Result<i64, ChangeError> {
        if self.fail_insert.load(Ordering::SeqCst) {
            return Err(ChangeError::Storage("disk full".into()));
        }
        let mut jobs = self.jobs.lock().unwrap();
        if jobs.iter().any(|j| j.status.is_active()) {
            return Err(ChangeError::Busy("busy".into()));
        }
        let id = jobs.len() as i64 + 1;
        jobs.push(Job { id, ..job.clone() });
        Ok(id)
    }

    fn transition(&self, job: &Job, expected: JobStatus) -> Result<bool, ChangeError> {
        if let Some((status, left)) = self.fail_transition.lock().unwrap().as_mut()
            && *status == job.status
            && *left > 0
        {
            *left -= 1;
            return Err(ChangeError::Storage("disk full".into()));
        }
        let mut jobs = self.jobs.lock().unwrap();
        let slot = jobs.iter_mut().find(|j| j.id == job.id).ok_or_else(|| ChangeError::Storage("gone".into()))?;
        if slot.status != expected {
            return Ok(false);
        }
        *slot = job.clone();
        Ok(true)
    }

    fn active(&self) -> Result<Option<Job>, ChangeError> {
        let found = self.jobs.lock().unwrap().iter().find(|j| j.status.is_active()).cloned();
        let hook = self.after_active.lock().unwrap().take();
        if let Some(hook) = hook {
            hook(self);
        }
        Ok(found)
    }

    fn latest(&self) -> Result<Option<Job>, ChangeError> {
        Ok(self.jobs.lock().unwrap().last().cloned())
    }

    fn last_finished(&self, kind: JobKind) -> Result<Option<Job>, ChangeError> {
        Ok(self.jobs.lock().unwrap().iter().rev().find(|j| j.kind == kind && !j.status.is_active()).cloned())
    }

    fn recent(&self, limit: u32) -> Result<Vec<Job>, ChangeError> {
        Ok(self.jobs.lock().unwrap().iter().rev().take(limit as usize).cloned().collect())
    }
}

struct Applier(Mutex<Result<AppliedChange, String>>, Mutex<Vec<(i64, bool)>>, Arc<RunActivity>);

impl ChangeApplier for Applier {
    fn apply<'a>(&'a self, job: &'a Job) -> BoxFuture<'a, Result<AppliedChange, String>> {
        Box::pin(async move {
            self.1.lock().unwrap().push((job.id, self.2.is_paused()));
            self.0.lock().unwrap().clone()
        })
    }
}

#[derive(Default)]
struct Notices(Mutex<Vec<String>>);

impl ChangeNotifier for Notices {
    fn notify<'a>(&'a self, title: &'a str, body: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.0.lock().unwrap().push(format!("{title} | {body}")) })
    }
}

struct Fixture {
    service: ChangeoverService,
    jobs: Arc<MemoryJobs>,
    activity: Arc<RunActivity>,
    applier: Arc<Applier>,
    notices: Arc<Notices>,
    clock: Arc<AtomicI64>,
}

fn fixture() -> Fixture {
    let jobs = Arc::new(MemoryJobs::default());
    let activity = RunActivity::new();
    let applier =
        Arc::new(Applier(Mutex::new(Ok(AppliedChange { version: Some(9) })), Mutex::default(), activity.clone()));
    let notices = Arc::new(Notices::default());
    let clock = Arc::new(AtomicI64::new(1_000));
    let ticking = clock.clone();
    let service = ChangeoverService::new(
        jobs.clone(),
        applier.clone(),
        notices.clone(),
        activity.clone(),
        Arc::new(move || ticking.load(Ordering::SeqCst)),
        Arc::new(|| ChangeLimits { drain_timeout_secs: 600, restart_cooldown_secs: 30 }),
    );
    Fixture { service, jobs, activity, applier, notices, clock }
}

fn import() -> ChangeRequest {
    ChangeRequest {
        kind: JobKind::Import,
        requested_by: "settings-page".into(),
        label: "team.json".into(),
        payload: "{}".into(),
        confirm_loosening: false,
        confirm_checks: false,
    }
}

fn restart() -> ChangeRequest {
    ChangeRequest { kind: JobKind::Restart, label: "reinitialise".into(), payload: String::new(), ..import() }
}

fn latest(f: &Fixture) -> Job {
    f.jobs.latest().unwrap().unwrap()
}

#[tokio::test]
async fn a_request_pauses_new_runs_and_waits_while_a_run_is_active() {
    let f = fixture();
    let guard = f.activity.begin().await;
    let job = f.service.request(import()).await.unwrap();
    assert_eq!((job.status, job.deadline_at), (JobStatus::Pending, 1_600));
    assert!(f.activity.is_paused());

    f.service.tick().await.unwrap();
    assert_eq!(latest(&f).status, JobStatus::Pending, "a running review is never cancelled");
    let status = f.service.status().unwrap();
    assert_eq!((status.running, status.waited_secs, status.remaining_secs), (1, 0, 600));
    drop(guard);
}

#[tokio::test]
async fn once_no_run_is_active_the_change_is_applied_and_the_queue_resumes() {
    let f = fixture();
    f.service.request(import()).await.unwrap();
    f.service.tick().await.unwrap();

    let job = latest(&f);
    assert_eq!((job.status, job.applied_version), (JobStatus::Succeeded, Some(9)));
    assert_eq!(f.applier.1.lock().unwrap().as_slice(), [(1, true)], "applied while the gate was closed");
    assert!(!f.activity.is_paused());
    let notes = f.notices.0.lock().unwrap().clone();
    assert!(notes[0].starts_with("qgate: import queued") && notes[1].starts_with("qgate: import applied"), "{notes:?}");
}

#[tokio::test]
async fn queued_runs_wait_during_the_change_and_start_after_it() {
    let f = fixture();
    f.service.request(import()).await.unwrap();
    let waiting = tokio::spawn({
        let activity = f.activity.clone();
        async move { activity.begin().await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert_eq!(f.service.status().unwrap().queued, 1);
    f.service.tick().await.unwrap();
    let _guard = tokio::time::timeout(std::time::Duration::from_secs(2), waiting).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_failed_apply_keeps_the_old_config_and_resumes_the_queue() {
    let f = fixture();
    *f.applier.0.lock().unwrap() = Err("llm.model: invalid".into());
    f.service.request(import()).await.unwrap();
    f.service.tick().await.unwrap();

    let job = latest(&f);
    assert_eq!((job.status, job.reason.as_deref()), (JobStatus::Failed, Some("llm.model: invalid")));
    assert!(!f.activity.is_paused());
    assert!(f.notices.0.lock().unwrap().last().unwrap().contains("failed"));
}

#[tokio::test]
async fn a_timeout_fails_the_change_without_touching_running_reviews() {
    let f = fixture();
    let guard = f.activity.begin().await;
    f.service.request(import()).await.unwrap();
    f.clock.store(1_599, Ordering::SeqCst);
    f.service.tick().await.unwrap();
    assert_eq!(latest(&f).status, JobStatus::Pending);

    f.clock.store(1_600, Ordering::SeqCst);
    f.service.tick().await.unwrap();
    let job = latest(&f);
    assert_eq!(job.status, JobStatus::Failed);
    assert!(job.reason.unwrap().contains("1 review(s) were still running"));
    assert!(!f.activity.is_paused());
    assert_eq!(f.activity.running(), 1, "the running review was left alone");
    assert!(f.applier.1.lock().unwrap().is_empty());
    drop(guard);
}

#[tokio::test]
async fn cancelling_resumes_the_queue_and_is_refused_once_applying() {
    let f = fixture();
    let guard = f.activity.begin().await;
    f.service.request(import()).await.unwrap();
    let cancelled = f.service.cancel().await.unwrap();
    assert_eq!(cancelled.status, JobStatus::Cancelled);
    assert!(!f.activity.is_paused());
    assert!(matches!(f.service.cancel().await, Err(ChangeError::NotCancellable(_))));

    f.service.request(import()).await.unwrap();
    let mut applying = latest(&f);
    applying.start_applying().unwrap();
    assert!(f.jobs.transition(&applying, JobStatus::Pending).unwrap());
    assert!(matches!(f.service.cancel().await, Err(ChangeError::NotCancellable(m)) if m.contains("already")));
    drop(guard);
}

#[tokio::test]
async fn only_one_change_can_be_active_at_a_time() {
    let f = fixture();
    f.service.request(import()).await.unwrap();
    assert!(matches!(f.service.request(restart()).await, Err(ChangeError::Busy(m)) if m.contains("import")));
}

#[tokio::test]
async fn restarts_respect_the_cooldown() {
    let f = fixture();
    f.service.request(restart()).await.unwrap();
    f.service.tick().await.unwrap();
    f.clock.store(1_010, Ordering::SeqCst);
    assert_eq!(f.service.request(restart()).await.unwrap_err(), ChangeError::Cooldown { remaining_secs: 20 });
    assert!(f.service.request(import()).await.is_ok(), "the cooldown only guards restarts");
    f.service.cancel().await.unwrap();
    f.clock.store(1_030, Ordering::SeqCst);
    assert!(f.service.request(restart()).await.is_ok());
}

#[tokio::test]
async fn after_a_restart_of_qgate_a_pending_change_pauses_the_queue_and_then_applies() {
    let f = fixture();
    f.service.request(import()).await.unwrap();
    let rebooted = ChangeoverService::new(
        f.jobs.clone(),
        f.applier.clone(),
        f.notices.clone(),
        RunActivity::new(),
        Arc::new(|| 1_100),
        Arc::new(|| ChangeLimits { drain_timeout_secs: 600, restart_cooldown_secs: 30 }),
    );
    assert!(!rebooted.activity().is_paused());
    rebooted.recover().unwrap();
    assert!(rebooted.activity().is_paused());
    rebooted.tick().await.unwrap();
    assert_eq!(latest(&f).status, JobStatus::Succeeded);
    assert!(!rebooted.activity().is_paused());
}

#[tokio::test]
async fn a_change_interrupted_while_applying_is_reported_failed_on_recovery() {
    let f = fixture();
    f.service.request(import()).await.unwrap();
    let mut job = latest(&f);
    job.start_applying().unwrap();
    assert!(f.jobs.transition(&job, JobStatus::Pending).unwrap());
    f.service.recover().unwrap();
    let job = latest(&f);
    assert_eq!(job.status, JobStatus::Failed);
    assert!(job.reason.unwrap().contains("stopped while applying"));
    f.service.recover().unwrap();
}

#[tokio::test]
async fn an_idle_tick_clears_a_stale_pause_and_history_lists_newest_first() {
    let f = fixture();
    f.activity.pause();
    f.service.tick().await.unwrap();
    assert!(!f.activity.is_paused());

    f.service.request(import()).await.unwrap();
    f.service.cancel().await.unwrap();
    f.service.request(restart()).await.unwrap();
    f.service.tick().await.unwrap();
    let kinds: Vec<JobKind> = f.service.history(10).unwrap().iter().map(|j| j.kind).collect();
    assert_eq!(kinds, [JobKind::Restart, JobKind::Import]);
    assert_eq!(f.service.status().unwrap().job.unwrap().status, JobStatus::Succeeded);
}

#[tokio::test]
async fn the_ticker_applies_a_change_and_stops_on_signal() {
    let f = fixture();
    f.service.request(import()).await.unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let service = Arc::new(f.service);
    let runner = tokio::spawn({
        let service = service.clone();
        async move {
            service
                .run(async {
                    let _ = stopped.await;
                })
                .await
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(1_300)).await;
    assert_eq!(latest_status(&f.jobs), JobStatus::Succeeded);
    stop.send(()).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), runner).await.unwrap().unwrap();
}

fn latest_status(jobs: &MemoryJobs) -> JobStatus {
    jobs.latest().unwrap().unwrap().status
}

#[tokio::test]
async fn a_cancel_that_loses_the_race_to_apply_is_refused_and_does_not_resume() {
    let f = fixture();
    let guard = f.activity.begin().await;
    f.service.request(import()).await.unwrap();
    *f.jobs.after_active.lock().unwrap() = Some(Box::new(|jobs| jobs.force(JobStatus::Applying)));
    assert!(matches!(f.service.cancel().await, Err(ChangeError::NotCancellable(_))));
    assert_eq!(latest(&f).status, JobStatus::Applying);
    assert!(f.activity.is_paused(), "the queue stays closed while an apply is in progress");
    drop(guard);
}

#[tokio::test]
async fn an_apply_that_loses_the_race_to_cancel_does_nothing() {
    let f = fixture();
    f.service.request(import()).await.unwrap();
    *f.jobs.after_active.lock().unwrap() = Some(Box::new(|jobs| jobs.force(JobStatus::Cancelled)));
    f.service.tick().await.unwrap();
    assert_eq!(latest(&f).status, JobStatus::Cancelled);
    assert!(f.applier.1.lock().unwrap().is_empty(), "the change was never applied");
}

#[tokio::test]
async fn a_failed_insert_reopens_the_queue() {
    let f = fixture();
    f.jobs.fail_insert.store(true, Ordering::SeqCst);
    assert!(matches!(f.service.request(import()).await, Err(ChangeError::Storage(_))));
    assert!(!f.activity.is_paused());
}

#[tokio::test]
async fn the_queue_resumes_even_when_the_final_update_keeps_failing() {
    let f = fixture();
    f.service.request(import()).await.unwrap();
    *f.jobs.fail_transition.lock().unwrap() = Some((JobStatus::Succeeded, 3));
    assert!(f.service.tick().await.is_err());
    assert!(!f.activity.is_paused());
    assert_eq!(latest(&f).status, JobStatus::Applying);
}

#[tokio::test]
async fn a_transient_store_failure_is_retried() {
    let f = fixture();
    f.service.request(import()).await.unwrap();
    *f.jobs.fail_transition.lock().unwrap() = Some((JobStatus::Succeeded, 1));
    f.service.tick().await.unwrap();
    assert_eq!(latest(&f).status, JobStatus::Succeeded);
}

#[tokio::test]
async fn a_change_stuck_applying_is_failed_after_its_deadline_and_grace() {
    let f = fixture();
    f.service.request(import()).await.unwrap();
    f.jobs.force(JobStatus::Applying);
    f.clock.store(1_600 + 299, Ordering::SeqCst);
    f.service.tick().await.unwrap();
    assert_eq!(latest(&f).status, JobStatus::Applying);
    f.clock.store(1_600 + 300, Ordering::SeqCst);
    f.service.tick().await.unwrap();
    let job = latest(&f);
    assert_eq!(job.status, JobStatus::Failed);
    assert!(job.reason.unwrap().contains("stopped while applying"));
    assert!(!f.activity.is_paused());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tick_or_a_cancel_racing_with_a_request_never_reopens_the_queue() {
    let f = Arc::new(fixture());
    let _running = f.activity.begin().await;
    for _ in 0..300 {
        let start = Arc::new(tokio::sync::Barrier::new(3));
        let spawn = |action: u8| {
            let (f, start) = (f.clone(), start.clone());
            tokio::spawn(async move {
                start.wait().await;
                match action {
                    0 => drop(f.service.request(import()).await),
                    1 => f.service.tick().await.unwrap(),
                    _ => drop(f.service.cancel().await),
                }
            })
        };
        for task in [spawn(0), spawn(1), spawn(2)] {
            task.await.unwrap();
        }
        let pending = f.jobs.active().unwrap().is_some();
        assert_eq!(f.activity.is_paused(), pending, "the queue is closed exactly while a change waits");
        drop(f.service.cancel().await);
    }
}

#[tokio::test]
async fn finishing_a_change_leaves_the_queue_closed_for_the_next_one() {
    let f = fixture();
    let running = f.activity.begin().await;
    f.service.request(import()).await.unwrap();
    let first = f.service.cancel().await.unwrap();
    f.service.request(import()).await.unwrap();
    f.service.resume_after(&first);
    assert!(f.activity.is_paused());
    drop(running);
}
