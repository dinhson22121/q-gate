use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::Utc;
use serde_json::json;

use super::environments::ManageEnvironments;
use super::error::EvidenceError;
use super::flow_source::FlowSource;
use super::ports::EnvironmentAuthStore;
use super::run_flow::RunFlow;
use super::runs::{RecordRuns, StartRun};
use crate::domain::flow_event::{DEFAULT_STEP_TIMEOUT_MS, FlowRunRequest};
use crate::domain::run::{EvidenceRun, PartOutcome, TicketKey};
use crate::domain::run_result::{RunResult, build_run_result};

pub struct RunTicketEvidence {
    records: Arc<RecordRuns>,
    environments: Arc<ManageEnvironments>,
    flows: Arc<dyn FlowSource>,
    runner: Arc<RunFlow>,
    auth: Option<Arc<dyn EnvironmentAuthStore>>,
    work_dir: PathBuf,
    active: Arc<AtomicBool>,
}

struct ActiveGuard(Arc<AtomicBool>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn write_reason_json(dir: &Path, reason: &str) {
    if let Ok(bytes) = serde_json::to_vec_pretty(&json!({ "reason": reason })) {
        let _ = std::fs::write(dir.join("reason.json"), bytes);
    }
}

fn write_result_json(dir: &Path, result: &RunResult) {
    if let Ok(bytes) = serde_json::to_vec_pretty(result) {
        let _ = std::fs::write(dir.join("result.json"), bytes);
    }
}

impl RunTicketEvidence {
    pub fn new(
        records: Arc<RecordRuns>,
        environments: Arc<ManageEnvironments>,
        flows: Arc<dyn FlowSource>,
        runner: Arc<RunFlow>,
        auth: Option<Arc<dyn EnvironmentAuthStore>>,
        work_dir: PathBuf,
    ) -> Arc<Self> {
        Arc::new(Self {
            records,
            environments,
            flows,
            runner,
            auth,
            work_dir,
            active: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn is_running(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }

    pub async fn start(self: &Arc<Self>, ticket_raw: &str, environment_id: i64) -> Result<EvidenceRun, EvidenceError> {
        let ticket = TicketKey::parse(ticket_raw)?;
        let environment = self.environments.get(environment_id)?;
        let planned = self.flows.approved_flows(&ticket).await?;
        if planned.is_empty() {
            return Err(EvidenceError::InvalidFlow(format!("no planned parts found for {ticket}")));
        }

        if self.active.swap(true, Ordering::SeqCst) {
            return Err(EvidenceError::RunInProgress);
        }
        let guard = ActiveGuard(self.active.clone());

        let part_labels: Vec<String> = planned.iter().map(|p| p.label.dir_name().to_string()).collect();
        let run = self.records.start(
            StartRun {
                ticket: ticket.as_str().to_string(),
                environment: environment.name().to_string(),
                parts: part_labels,
            },
            Utc::now(),
        )?;

        let run_id = run.id();
        let env_id = environment.id();
        let service = self.clone();
        tokio::spawn(async move {
            let _guard = guard;
            let secrets_result = match &service.auth {
                Some(store) => store.load_secrets(env_id),
                None => Ok(None),
            };
            for (index, part) in planned.into_iter().enumerate() {
                let temp_dir = service.work_dir.join(format!("evidence-run-{run_id}-part-{index}"));
                let _ = std::fs::create_dir_all(&temp_dir);
                let outcome = match (&part.flow, &secrets_result) {
                    (None, _) => {
                        write_reason_json(&temp_dir, "flow not approved");
                        PartOutcome::Blocked
                    }
                    (Some(_), Err(err)) => {
                        write_reason_json(&temp_dir, &format!("cannot load environment credentials: {err}"));
                        PartOutcome::Blocked
                    }
                    (Some(flow), Ok(secrets)) => {
                        let request = FlowRunRequest {
                            run_id: format!("ev-{run_id}-{index}"),
                            flow: flow.clone(),
                            environment: environment.clone(),
                            output_dir: temp_dir.clone(),
                            step_timeout_ms: DEFAULT_STEP_TIMEOUT_MS,
                            secrets: secrets.clone(),
                        };
                        match service.runner.execute(request).await {
                            Ok(res) => {
                                if let Some(msg) = &res.error {
                                    write_reason_json(&temp_dir, msg);
                                }
                                write_result_json(&temp_dir, &build_run_result(flow, &res));
                                PartOutcome::from(res.outcome)
                            }
                            Err(err) => {
                                write_reason_json(&temp_dir, &err.to_string());
                                PartOutcome::Blocked
                            }
                        }
                    }
                };
                let updated = service.records.record_part(run_id, index, outcome, &temp_dir);
                let _ = std::fs::remove_dir_all(&temp_dir);
                match updated {
                    Ok(r) if r.should_continue() => {}
                    _ => break,
                }
            }
            let _ = service.records.finish(run_id, Utc::now());
        });

        Ok(run)
    }
}

#[cfg(test)]
mod tests {
    use futures::future::BoxFuture;
    use tokio::sync::RwLock;

    use super::*;
    use crate::application::flow_source::PlannedPart;
    use crate::application::run_flow::FlowExecutor;
    use crate::domain::auth::{AccountStatus, FlowSecrets};
    use crate::domain::environment::{EnvironmentDraft, EnvironmentKind};
    use crate::domain::flow::{Action, ApiRequest, Check, Flow, HttpMethod, Risk, Step};
    use crate::domain::flow_event::{FlowOutcome, FlowRunResult, StepResult};
    use crate::domain::run::{PartLabel, RunStatus};
    use crate::infrastructure::{FsEvidenceFolder, SqliteEnvironmentStore, SqliteRunStore};

    struct FakeFlowSource(Vec<PlannedPart>);
    impl FlowSource for FakeFlowSource {
        fn approved_flows<'a>(
            &'a self,
            _ticket: &'a TicketKey,
        ) -> BoxFuture<'a, Result<Vec<PlannedPart>, EvidenceError>> {
            let parts = self.0.clone();
            Box::pin(async move { Ok(parts) })
        }
    }

    struct PassExecutor;
    impl FlowExecutor for PassExecutor {
        fn run<'a>(&'a self, request: FlowRunRequest) -> BoxFuture<'a, Result<FlowRunResult, EvidenceError>> {
            Box::pin(async move {
                std::fs::write(request.output_dir.join("01-get.json"), "{}").unwrap();
                Ok(FlowRunResult {
                    outcome: FlowOutcome::Passed,
                    steps: vec![],
                    video: None,
                    trace: None,
                    not_run: vec![],
                    exit_code: Some(0),
                    timed_out: false,
                    error: None,
                })
            })
        }
    }

    struct FailingAuthStore;
    impl EnvironmentAuthStore for FailingAuthStore {
        fn get_status(&self, _env_id: i64) -> Result<AccountStatus, EvidenceError> {
            Ok(AccountStatus::default())
        }
        fn load_secrets(&self, _env_id: i64) -> Result<Option<FlowSecrets>, EvidenceError> {
            Err(EvidenceError::Storage("keyring locked".into()))
        }
        fn save(&self, _env_id: i64, _u: &str, _p: &str) -> Result<AccountStatus, EvidenceError> {
            Ok(AccountStatus::default())
        }
        fn delete(&self, _env_id: i64) -> Result<(), EvidenceError> {
            Ok(())
        }
    }

    fn sample_flow() -> Flow {
        Flow {
            title: "check".into(),
            steps: vec![
                Step {
                    id: "s1".into(),
                    title: "get".into(),
                    risk: Risk::ReadOnly,
                    action: Action::ApiCall {
                        request: ApiRequest {
                            method: HttpMethod::Get,
                            path: "/health".into(),
                            headers: Default::default(),
                            body: None,
                        },
                    },
                },
                Step {
                    id: "s2".into(),
                    title: "ok".into(),
                    risk: Risk::ReadOnly,
                    action: Action::Check { check: Check::StatusIs { step: "s1".into(), status: 200 } },
                },
            ],
        }
    }

    #[tokio::test]
    async fn runs_approved_parts_and_blocks_unapproved_ones_with_reason_json() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("qgate.db");
        let ev_dir = dir.path().join("evidence");
        std::fs::create_dir_all(&ev_dir).unwrap();
        let envs = Arc::new(ManageEnvironments::new(Arc::new(SqliteEnvironmentStore::open(&db).unwrap())));
        let env = envs
            .create(EnvironmentDraft {
                name: "dev".into(),
                kind: EnvironmentKind::Dev,
                ui_url: None,
                api_url: Some("https://dev.example.com".into()),
                extra_hosts: vec![],
                production_enabled: false,
            })
            .unwrap();
        let records = Arc::new(RecordRuns::new(
            Arc::new(SqliteRunStore::open(&db).unwrap()),
            Arc::new(FsEvidenceFolder::new(&ev_dir, None)),
        ));
        let flows = Arc::new(FakeFlowSource(vec![
            PlannedPart { label: PartLabel::parse("QES-101").unwrap(), flow: Some(sample_flow()) },
            PlannedPart { label: PartLabel::E2e, flow: None },
        ]));
        let runner = Arc::new(RunFlow::new(Arc::new(PassExecutor), None, Arc::new(RwLock::new(())), false));
        let svc = RunTicketEvidence::new(records.clone(), envs, flows, runner, None, dir.path().join("work"));

        let started = svc.start("QES-100", env.id()).await.unwrap();
        for _ in 0..100 {
            if !svc.is_running() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        let finished = records.get(started.id()).unwrap();
        assert_eq!(finished.status(), RunStatus::Blocked);
        assert_eq!(finished.parts()[0].outcome, Some(PartOutcome::Passed));
        assert_eq!(finished.parts()[1].outcome, Some(PartOutcome::Blocked));
        let reason_file = ev_dir.join(finished.folder()).join("E2E/reason.json");
        let reason_json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&reason_file).unwrap()).unwrap();
        assert_eq!(reason_json["reason"], "flow not approved");
    }

    #[tokio::test]
    async fn blocks_part_with_reason_json_when_loading_secrets_fails() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("qgate.db");
        let ev_dir = dir.path().join("evidence");
        std::fs::create_dir_all(&ev_dir).unwrap();
        let envs = Arc::new(ManageEnvironments::new(Arc::new(SqliteEnvironmentStore::open(&db).unwrap())));
        let env = envs
            .create(EnvironmentDraft {
                name: "dev".into(),
                kind: EnvironmentKind::Dev,
                ui_url: None,
                api_url: Some("https://dev.example.com".into()),
                extra_hosts: vec![],
                production_enabled: false,
            })
            .unwrap();
        let records = Arc::new(RecordRuns::new(
            Arc::new(SqliteRunStore::open(&db).unwrap()),
            Arc::new(FsEvidenceFolder::new(&ev_dir, None)),
        ));
        let flows = Arc::new(FakeFlowSource(vec![PlannedPart { label: PartLabel::E2e, flow: Some(sample_flow()) }]));
        let runner = Arc::new(RunFlow::new(Arc::new(PassExecutor), None, Arc::new(RwLock::new(())), false));
        let svc = RunTicketEvidence::new(
            records.clone(),
            envs,
            flows,
            runner,
            Some(Arc::new(FailingAuthStore)),
            dir.path().join("work"),
        );

        let started = svc.start("QES-100", env.id()).await.unwrap();
        for _ in 0..100 {
            if !svc.is_running() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        let finished = records.get(started.id()).unwrap();
        assert_eq!(finished.status(), RunStatus::Blocked);
        let reason_file = ev_dir.join(finished.folder()).join("E2E/reason.json");
        let reason_json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&reason_file).unwrap()).unwrap();
        assert!(reason_json["reason"].as_str().unwrap().contains("keyring locked"));
    }

    struct ScriptedExecutor {
        outcome: FlowOutcome,
        steps: Vec<StepResult>,
    }

    impl FlowExecutor for ScriptedExecutor {
        fn run<'a>(&'a self, request: FlowRunRequest) -> BoxFuture<'a, Result<FlowRunResult, EvidenceError>> {
            Box::pin(async move {
                std::fs::write(request.output_dir.join("result.json"), r#"{"from":"flow"}"#).unwrap();
                Ok(FlowRunResult {
                    outcome: self.outcome,
                    steps: self.steps.clone(),
                    video: None,
                    trace: None,
                    not_run: vec![],
                    exit_code: Some(0),
                    timed_out: false,
                    error: None,
                })
            })
        }
    }

    struct RefusingExecutor;
    impl FlowExecutor for RefusingExecutor {
        fn run<'a>(&'a self, _request: FlowRunRequest) -> BoxFuture<'a, Result<FlowRunResult, EvidenceError>> {
            Box::pin(async move { Err(EvidenceError::Execution("runner refused".into())) })
        }
    }

    fn step_result(id: &str, outcome: FlowOutcome, message: Option<&str>) -> StepResult {
        StepResult { id: id.into(), outcome, message: message.map(str::to_string), duration_ms: 7, evidence: vec![] }
    }

    async fn run_to_end(
        parts: Vec<PlannedPart>,
        executor: Arc<dyn FlowExecutor>,
    ) -> (tempfile::TempDir, PathBuf, crate::domain::run::EvidenceRun) {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("qgate.db");
        let ev_dir = dir.path().join("evidence");
        std::fs::create_dir_all(&ev_dir).unwrap();
        let envs = Arc::new(ManageEnvironments::new(Arc::new(SqliteEnvironmentStore::open(&db).unwrap())));
        let env = envs
            .create(EnvironmentDraft {
                name: "dev".into(),
                kind: EnvironmentKind::Dev,
                ui_url: None,
                api_url: Some("https://dev.example.com".into()),
                extra_hosts: vec![],
                production_enabled: false,
            })
            .unwrap();
        let records = Arc::new(RecordRuns::new(
            Arc::new(SqliteRunStore::open(&db).unwrap()),
            Arc::new(FsEvidenceFolder::new(&ev_dir, None)),
        ));
        let flows = Arc::new(FakeFlowSource(parts));
        let runner = Arc::new(RunFlow::new(executor, None, Arc::new(RwLock::new(())), false));
        let svc = RunTicketEvidence::new(records.clone(), envs, flows, runner, None, dir.path().join("work"));

        let started = svc.start("QES-100", env.id()).await.unwrap();
        for _ in 0..100 {
            if !svc.is_running() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let finished = records.get(started.id()).unwrap();
        (dir, ev_dir, finished)
    }

    fn read_part_json(
        ev_dir: &Path,
        run: &crate::domain::run::EvidenceRun,
        part: &str,
        file: &str,
    ) -> Option<serde_json::Value> {
        let path = ev_dir.join(run.folder()).join(part).join(file);
        let raw = std::fs::read_to_string(path).ok()?;
        Some(serde_json::from_str(&raw).unwrap())
    }

    #[tokio::test]
    async fn writes_result_json_for_a_passed_part_and_replaces_the_flow_file() {
        let executor = ScriptedExecutor {
            outcome: FlowOutcome::Passed,
            steps: vec![step_result("s1", FlowOutcome::Passed, None), step_result("s2", FlowOutcome::Passed, None)],
        };
        let parts = vec![PlannedPart { label: PartLabel::parse("QES-101").unwrap(), flow: Some(sample_flow()) }];

        let (_dir, ev_dir, finished) = run_to_end(parts, Arc::new(executor)).await;

        assert_eq!(finished.parts()[0].outcome, Some(PartOutcome::Passed));
        let result = read_part_json(&ev_dir, &finished, "QES-101", "result.json").unwrap();
        assert_eq!(result["outcome"], "passed");
        assert_eq!(result["title"], "check");
        assert_eq!(result["steps"].as_array().unwrap().len(), 2);
        assert_eq!(result["steps"][0]["title"], "get");
        assert!(result.get("from").is_none());
    }

    #[tokio::test]
    async fn writes_result_json_for_a_failed_part_with_the_failing_step() {
        let executor = ScriptedExecutor {
            outcome: FlowOutcome::Failed,
            steps: vec![
                step_result("s1", FlowOutcome::Passed, None),
                step_result("s2", FlowOutcome::Failed, Some("status 500")),
            ],
        };
        let parts = vec![PlannedPart { label: PartLabel::parse("QES-101").unwrap(), flow: Some(sample_flow()) }];

        let (_dir, ev_dir, finished) = run_to_end(parts, Arc::new(executor)).await;

        assert_eq!(finished.parts()[0].outcome, Some(PartOutcome::Failed));
        let result = read_part_json(&ev_dir, &finished, "QES-101", "result.json").unwrap();
        assert_eq!(result["outcome"], "failed");
        assert_eq!(result["steps"][1]["outcome"], "failed");
        assert_eq!(result["steps"][1]["message"], "status 500");
    }

    #[tokio::test]
    async fn writes_no_result_json_for_a_part_that_is_not_approved() {
        let executor = ScriptedExecutor { outcome: FlowOutcome::Passed, steps: vec![] };
        let parts = vec![PlannedPart { label: PartLabel::E2e, flow: None }];

        let (_dir, ev_dir, finished) = run_to_end(parts, Arc::new(executor)).await;

        assert_eq!(finished.parts()[0].outcome, Some(PartOutcome::Blocked));
        assert!(read_part_json(&ev_dir, &finished, "E2E", "result.json").is_none());
        assert!(read_part_json(&ev_dir, &finished, "E2E", "reason.json").is_some());
    }

    #[tokio::test]
    async fn writes_no_result_json_when_the_runner_refuses_the_flow() {
        let parts = vec![PlannedPart { label: PartLabel::parse("QES-101").unwrap(), flow: Some(sample_flow()) }];

        let (_dir, ev_dir, finished) = run_to_end(parts, Arc::new(RefusingExecutor)).await;

        assert_eq!(finished.parts()[0].outcome, Some(PartOutcome::Blocked));
        assert!(read_part_json(&ev_dir, &finished, "QES-101", "result.json").is_none());
        let reason = read_part_json(&ev_dir, &finished, "QES-101", "reason.json").unwrap();
        assert!(reason["reason"].as_str().unwrap().contains("runner refused"));
    }
}
