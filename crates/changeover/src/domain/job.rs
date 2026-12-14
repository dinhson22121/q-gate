use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    Import,
    Restart,
}

impl JobKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Import => "import",
            Self::Restart => "restart",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Import, Self::Restart].into_iter().find(|kind| kind.as_str() == text)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Pending,
    Applying,
    Succeeded,
    Failed,
    Cancelled,
}

impl JobStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Applying => "applying",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Pending, Self::Applying, Self::Succeeded, Self::Failed, Self::Cancelled]
            .into_iter()
            .find(|status| status.as_str() == text)
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Pending | Self::Applying)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cannot move a {from} change to {to}", from = from.as_str(), to = to.as_str())]
pub struct TransitionError {
    pub from: JobStatus,
    pub to: JobStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Job {
    pub id: i64,
    pub kind: JobKind,
    pub status: JobStatus,
    pub requested_by: String,
    pub label: String,
    #[serde(skip)]
    pub payload: String,
    pub confirm_loosening: bool,
    pub confirm_checks: bool,
    pub created_at: i64,
    pub deadline_at: i64,
    pub finished_at: Option<i64>,
    pub reason: Option<String>,
    pub applied_version: Option<i64>,
}

impl Job {
    pub fn pending(
        kind: JobKind,
        requested_by: &str,
        label: &str,
        payload: String,
        now: i64,
        timeout_secs: u64,
    ) -> Self {
        Self {
            id: 0,
            kind,
            status: JobStatus::Pending,
            requested_by: requested_by.to_string(),
            label: label.to_string(),
            payload,
            confirm_loosening: false,
            confirm_checks: false,
            created_at: now,
            deadline_at: now.saturating_add(i64::try_from(timeout_secs).unwrap_or(i64::MAX)),
            finished_at: None,
            reason: None,
            applied_version: None,
        }
    }

    pub fn timed_out(&self, now: i64) -> bool {
        self.status == JobStatus::Pending && now >= self.deadline_at
    }

    pub fn start_applying(&mut self) -> Result<(), TransitionError> {
        self.move_to(JobStatus::Applying, JobStatus::Pending, None)
    }

    pub fn succeed(&mut self, now: i64, version: Option<i64>) -> Result<(), TransitionError> {
        self.applied_version = version;
        self.move_to(JobStatus::Succeeded, JobStatus::Applying, Some(now))
    }

    pub fn fail(&mut self, now: i64, reason: &str) -> Result<(), TransitionError> {
        if !self.status.is_active() {
            return Err(TransitionError { from: self.status, to: JobStatus::Failed });
        }
        self.reason = Some(reason.to_string());
        self.status = JobStatus::Failed;
        self.finished_at = Some(now);
        Ok(())
    }

    pub fn cancel(&mut self, now: i64) -> Result<(), TransitionError> {
        self.move_to(JobStatus::Cancelled, JobStatus::Pending, Some(now))
    }

    fn move_to(&mut self, to: JobStatus, required: JobStatus, finished: Option<i64>) -> Result<(), TransitionError> {
        if self.status != required {
            return Err(TransitionError { from: self.status, to });
        }
        self.status = to;
        self.finished_at = finished;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job() -> Job {
        Job::pending(JobKind::Import, "settings-page", "team.json", "{}".into(), 1_000, 600)
    }

    #[test]
    fn a_new_job_waits_until_its_deadline() {
        let job = job();
        assert_eq!((job.status, job.deadline_at), (JobStatus::Pending, 1_600));
        assert!(!job.timed_out(1_599));
        assert!(job.timed_out(1_600));
    }

    #[test]
    fn pending_moves_to_applying_then_succeeds_with_the_version() {
        let mut job = job();
        job.start_applying().unwrap();
        assert!(!job.timed_out(9_999), "only a pending job times out");
        job.succeed(1_100, Some(7)).unwrap();
        assert_eq!((job.status, job.applied_version, job.finished_at), (JobStatus::Succeeded, Some(7), Some(1_100)));
    }

    #[test]
    fn only_a_pending_job_can_be_cancelled_or_started() {
        let mut job = job();
        job.cancel(1_010).unwrap();
        assert_eq!(job.status, JobStatus::Cancelled);
        assert_eq!(
            job.start_applying().unwrap_err(),
            TransitionError { from: JobStatus::Cancelled, to: JobStatus::Applying }
        );
        let mut applying = self::job();
        applying.start_applying().unwrap();
        assert!(applying.cancel(1_010).is_err(), "too late once applying");
    }

    #[test]
    fn an_active_job_can_fail_but_a_finished_one_cannot() {
        let mut pending = job();
        pending.fail(1_700, "timed out").unwrap();
        assert_eq!((pending.status, pending.reason.as_deref()), (JobStatus::Failed, Some("timed out")));
        assert!(pending.fail(1_800, "again").is_err());
        let mut done = job();
        done.start_applying().unwrap();
        done.succeed(1_100, None).unwrap();
        assert!(done.fail(1_200, "late").is_err());
        assert!(done.succeed(1_200, None).is_err());
    }

    #[test]
    fn kinds_and_statuses_round_trip_through_their_names() {
        for kind in [JobKind::Import, JobKind::Restart] {
            assert_eq!(JobKind::parse(kind.as_str()), Some(kind));
        }
        for status in
            [JobStatus::Pending, JobStatus::Applying, JobStatus::Succeeded, JobStatus::Failed, JobStatus::Cancelled]
        {
            assert_eq!(JobStatus::parse(status.as_str()), Some(status));
        }
        assert_eq!((JobKind::parse("x"), JobStatus::parse("x")), (None, None));
        assert!(JobStatus::Applying.is_active() && !JobStatus::Failed.is_active());
    }

    #[test]
    fn the_payload_is_never_serialised() {
        let text = serde_json::to_string(&job()).unwrap();
        assert!(!text.contains("payload") && text.contains("team.json"));
    }
}
