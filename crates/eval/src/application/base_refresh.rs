use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use tokio::time::{MissedTickBehavior, interval};

use super::base_service::EvalBaseService;
use super::build_base::BuildPlan;
use super::ports::{Clock, EvalError};
use crate::domain::eval_base::EvalBase;

/// A failed build is often a usage limit, so it is not repeated at every poll.
const RETRY_AFTER: TimeDelta = TimeDelta::hours(6);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BaseRefreshSettings {
    pub enabled: bool,
    pub refresh_days: u32,
    pub max_sections: usize,
}

pub trait BaseRefreshConfig: Send + Sync {
    fn current(&self) -> BaseRefreshSettings;
}

pub type FailedBuilds = HashMap<String, DateTime<Utc>>;

/// Builds missing eval bases and updates old ones while `qgate serve` runs, one project at a time.
pub struct RefreshEvalBases {
    service: Arc<EvalBaseService>,
    config: Arc<dyn BaseRefreshConfig>,
    clock: Clock,
    poll_interval: Duration,
}

impl RefreshEvalBases {
    pub fn new(
        service: Arc<EvalBaseService>,
        config: Arc<dyn BaseRefreshConfig>,
        clock: Clock,
        poll_interval: Duration,
    ) -> Self {
        Self { service, config, clock, poll_interval }
    }

    pub async fn run(&self, shutdown: impl Future<Output = ()>) {
        let mut failed = FailedBuilds::new();
        let mut ticker = interval(self.poll_interval);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                biased;
                () = &mut shutdown => return,
                _ = ticker.tick() => {}
            }
            tokio::select! {
                biased;
                () = &mut shutdown => return,
                _ = self.poll(&mut failed) => {}
            }
        }
    }

    /// Returns the projects that were built.
    pub async fn poll(&self, failed: &mut FailedBuilds) -> Vec<String> {
        let mut built = Vec::new();
        if !self.config.current().enabled {
            return built;
        }
        let repos = match self.service.repos().await {
            Ok(repos) => repos,
            Err(error) => {
                eprintln!("qgate eval: cannot list the projects to build eval bases for: {error}");
                return built;
            }
        };
        for repo in repos {
            let settings = self.config.current();
            let now = (self.clock)();
            if !settings.enabled {
                return built;
            }
            if failed.get(&repo.name).is_some_and(|at| now - *at < RETRY_AFTER) {
                continue;
            }
            match self.refresh(&repo.name, settings, now).await {
                Ok(true) => {
                    failed.remove(&repo.name);
                    built.push(repo.name);
                }
                Ok(false) | Err(EvalError::Busy(_)) => {}
                Err(error) => {
                    eprintln!("qgate eval: {}: the eval base was not refreshed: {error}", repo.name);
                    failed.insert(repo.name, now);
                }
            }
        }
        built
    }

    async fn refresh(
        &self,
        repo_name: &str,
        settings: BaseRefreshSettings,
        now: DateTime<Utc>,
    ) -> Result<bool, EvalError> {
        let view = self.service.view(repo_name, settings.max_sections).await?;
        let due = view.plan.is_some_and(|plan| is_due(view.base.as_ref(), &plan, now, settings.refresh_days));
        if due {
            self.service.build_tracked(repo_name, settings.max_sections, false).await?;
        }
        Ok(due)
    }
}

fn is_due(base: Option<&EvalBase>, plan: &BuildPlan, now: DateTime<Utc>, refresh_days: u32) -> bool {
    let Some(base) = base else { return true };
    if base.has_pending() {
        return true;
    }
    let has_work = plan.checkpoint_lost || !plan.pending.is_empty() || !plan.new_files.is_empty() || plan.removed > 0;
    has_work && now - base.built_at >= TimeDelta::days(refresh_days.into())
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;
    use crate::domain::eval_base::{Section, SectionState};

    fn day(day: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, day, 0, 0, 0).unwrap()
    }

    fn base(state: SectionState) -> EvalBase {
        EvalBase {
            repo_name: "shop".into(),
            repo_path: "/repos/shop".into(),
            commit: "c1".into(),
            built_at: day(1),
            sections: vec![Section {
                id: "login".into(),
                title: "Login".into(),
                files: vec!["login.go".into()],
                context: Vec::new(),
                state,
                case_hash: None,
            }],
            unassigned: Vec::new(),
            max_sections: 12,
        }
    }

    fn plan(new_files: &[&str]) -> BuildPlan {
        BuildPlan {
            commit: "c2".into(),
            checkpoint: Some("c1".into()),
            checkpoint_lost: false,
            source_files: 2,
            new_files: new_files.iter().map(ToString::to_string).collect(),
            pending: Vec::new(),
            removed: 0,
            unchanged: 1,
        }
    }

    #[test]
    fn a_missing_or_unfinished_base_is_built_at_once() {
        assert!(is_due(None, &plan(&[]), day(1), 7));
        assert!(is_due(Some(&base(SectionState::Pending)), &plan(&[]), day(1), 7));
    }

    #[test]
    fn a_finished_base_waits_for_both_the_days_and_a_change() {
        let built = base(SectionState::Built);

        assert!(!is_due(Some(&built), &plan(&["new.go"]), day(7), 7));
        assert!(is_due(Some(&built), &plan(&["new.go"]), day(8), 7));
        assert!(!is_due(Some(&built), &plan(&[]), day(30), 7));
        assert!(is_due(Some(&built), &BuildPlan { removed: 1, ..plan(&[]) }, day(8), 7));
    }
}
