use std::collections::BTreeSet;
use std::sync::Arc;

use futures::future::BoxFuture;
use qgate_egress::application::{GrantGuard, GrantRule, GrantSink, ProxyGrant, normalize_grant_host};
use tokio::sync::RwLock;
use url::Url;

use super::error::EvidenceError;
use crate::domain::environment::{Environment, container_url};
use crate::domain::flow_event::{FlowRunRequest, FlowRunResult, MAX_RUN_TIMEOUT_MS};
use crate::domain::flow_validation::validate;

const GRANT_GRACE_SECS: i64 = 30;
const LOCAL_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "[::1]"];

pub fn proxy_grant_for_environment(env: &Environment, run_id: &str, expires_at: i64, in_container: bool) -> ProxyGrant {
    let mut seen = BTreeSet::new();
    let mut rules = Vec::new();
    let mut push_rule = |host: String, port: u16, allow_plain_http: bool, allow_internal: bool| {
        if let Some(norm) = normalize_grant_host(&host)
            && port > 0
            && seen.insert((norm.clone(), port, allow_plain_http, allow_internal))
        {
            rules.push(GrantRule { host: norm, port, allow_plain_http, allow_internal });
        }
    };

    for raw in [env.ui_url(), env.api_url()].into_iter().flatten() {
        let was_local =
            Url::parse(raw).ok().and_then(|u| u.host_str().map(|h| LOCAL_HOSTS.contains(&h))).unwrap_or(false);
        let effective = if in_container { container_url(raw) } else { raw.to_string() };
        if let Ok(url) = Url::parse(&effective)
            && let Some(host) = url.host_str()
            && let Some(port) = url.port_or_known_default()
        {
            let allow_plain_http = url.scheme() == "http";
            let allow_internal = was_local && (in_container && host == "host.docker.internal" || !in_container);
            push_rule(host.to_string(), port, allow_plain_http, allow_internal);
        }
    }

    for extra in env.extra_hosts() {
        push_rule(extra.clone(), 443, false, false);
    }

    ProxyGrant { run_id: run_id.to_string(), expires_at, rules }
}

pub trait FlowExecutor: Send + Sync {
    fn run<'a>(&'a self, request: FlowRunRequest) -> BoxFuture<'a, Result<FlowRunResult, EvidenceError>>;
}

pub struct RunFlow {
    executor: Arc<dyn FlowExecutor>,
    grant_sink: Option<Arc<dyn GrantSink>>,
    runner_gate: Arc<RwLock<()>>,
    in_container: bool,
}

impl RunFlow {
    pub fn new(
        executor: Arc<dyn FlowExecutor>,
        grant_sink: Option<Arc<dyn GrantSink>>,
        runner_gate: Arc<RwLock<()>>,
        in_container: bool,
    ) -> Self {
        Self { executor, grant_sink, runner_gate, in_container }
    }

    pub async fn execute(&self, request: FlowRunRequest) -> Result<FlowRunResult, EvidenceError> {
        if let Err(errors) = validate(&request.flow) {
            let joined = errors.into_iter().map(|e| e.message).collect::<Vec<_>>().join("; ");
            return Err(EvidenceError::InvalidFlow(joined));
        }
        request.environment.permits(request.flow.risk())?;

        let _exclusive = self.runner_gate.write().await;
        let _grant_guard = if let Some(sink) = &self.grant_sink {
            let ttl_secs = i64::try_from(MAX_RUN_TIMEOUT_MS / 1000).unwrap_or(600) + GRANT_GRACE_SECS;
            let expires_at = chrono::Utc::now().timestamp() + ttl_secs;
            let grant =
                proxy_grant_for_environment(&request.environment, &request.run_id, expires_at, self.in_container);
            if !grant.rules.is_empty() {
                Some(
                    GrantGuard::acquire(sink.clone(), &grant)
                        .map_err(|e| EvidenceError::Execution(format!("cannot acquire proxy grant: {e}")))?,
                )
            } else {
                None
            }
        } else {
            None
        };

        self.executor.run(request).await
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex as StdMutex;

    use qgate_egress::application::ProxyGrant;

    use super::*;
    use crate::domain::environment::{Environment, EnvironmentDraft, EnvironmentKind, UNSAVED_ID};
    use crate::domain::flow::{Action, ApiRequest, Check, Flow, HttpMethod, Risk, Step};
    use crate::domain::flow_event::{DEFAULT_STEP_TIMEOUT_MS, FlowOutcome};

    struct RecordingGrantSink {
        active: StdMutex<Option<ProxyGrant>>,
        cleared: StdMutex<usize>,
    }

    impl GrantSink for RecordingGrantSink {
        fn set_grant(&self, grant: &ProxyGrant) -> std::io::Result<()> {
            *self.active.lock().unwrap() = Some(grant.clone());
            Ok(())
        }
        fn clear_grant(&self) -> std::io::Result<()> {
            *self.active.lock().unwrap() = None;
            *self.cleared.lock().unwrap() += 1;
            Ok(())
        }
    }

    struct CheckingExecutor {
        sink: Arc<RecordingGrantSink>,
    }

    impl FlowExecutor for CheckingExecutor {
        fn run<'a>(&'a self, _request: FlowRunRequest) -> BoxFuture<'a, Result<FlowRunResult, EvidenceError>> {
            Box::pin(async move {
                assert!(self.sink.active.lock().unwrap().is_some(), "grant must be active during flow run");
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

    #[tokio::test]
    async fn acquires_and_clears_proxy_grant_around_execution() {
        let sink = Arc::new(RecordingGrantSink { active: StdMutex::new(None), cleared: StdMutex::new(0) });
        let executor = Arc::new(CheckingExecutor { sink: sink.clone() });
        let use_case = RunFlow::new(executor, Some(sink.clone()), Arc::new(RwLock::new(())), true);
        let env = Environment::new(
            UNSAVED_ID,
            EnvironmentDraft {
                name: "local".into(),
                kind: EnvironmentKind::Local,
                ui_url: None,
                api_url: Some("http://localhost:3000".into()),
                extra_hosts: vec![],
                production_enabled: false,
            },
        )
        .unwrap();
        let flow = Flow {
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
                    title: "verify 200".into(),
                    risk: Risk::ReadOnly,
                    action: Action::Check { check: Check::StatusIs { step: "s1".into(), status: 200 } },
                },
            ],
        };

        let result = use_case
            .execute(FlowRunRequest {
                run_id: "r1".into(),
                flow,
                environment: env,
                output_dir: PathBuf::from("/tmp/out"),
                step_timeout_ms: DEFAULT_STEP_TIMEOUT_MS,
                secrets: None,
            })
            .await
            .unwrap();
        assert_eq!(result.outcome, FlowOutcome::Passed);
        assert!(sink.active.lock().unwrap().is_none(), "grant must be cleared after run");
        assert_eq!(*sink.cleared.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn rejects_production_write_without_acquiring_grant() {
        let sink = Arc::new(RecordingGrantSink { active: StdMutex::new(None), cleared: StdMutex::new(0) });
        let executor = Arc::new(CheckingExecutor { sink: sink.clone() });
        let use_case = RunFlow::new(executor, Some(sink.clone()), Arc::new(RwLock::new(())), false);
        let env = Environment::new(
            UNSAVED_ID,
            EnvironmentDraft {
                name: "prod".into(),
                kind: EnvironmentKind::Production,
                ui_url: None,
                api_url: Some("https://prod.example.com".into()),
                extra_hosts: vec![],
                production_enabled: true,
            },
        )
        .unwrap();
        let flow = Flow {
            title: "write".into(),
            steps: vec![
                Step {
                    id: "s1".into(),
                    title: "post".into(),
                    risk: Risk::Writes,
                    action: Action::ApiCall {
                        request: ApiRequest {
                            method: HttpMethod::Post,
                            path: "/items".into(),
                            headers: Default::default(),
                            body: None,
                        },
                    },
                },
                Step {
                    id: "s2".into(),
                    title: "verify 201".into(),
                    risk: Risk::ReadOnly,
                    action: Action::Check { check: Check::StatusIs { step: "s1".into(), status: 201 } },
                },
            ],
        };
        let err = use_case
            .execute(FlowRunRequest {
                run_id: "r2".into(),
                flow,
                environment: env,
                output_dir: PathBuf::from("/tmp/out"),
                step_timeout_ms: DEFAULT_STEP_TIMEOUT_MS,
                secrets: None,
            })
            .await
            .unwrap_err();
        assert!(matches!(err, EvidenceError::PermissionDenied(_)));
        assert_eq!(*sink.cleared.lock().unwrap(), 0);
    }

    #[test]
    fn proxy_grant_allows_internal_only_for_mapped_localhost_not_public_or_extra_hosts() {
        let env = Environment::new(
            UNSAVED_ID,
            EnvironmentDraft {
                name: "mixed".into(),
                kind: EnvironmentKind::Staging,
                ui_url: Some("http://localhost:3000".into()),
                api_url: Some("https://staging.example.com:8443/api".into()),
                extra_hosts: vec!["cdn.example.com".into()],
                production_enabled: false,
            },
        )
        .unwrap();

        let grant = proxy_grant_for_environment(&env, "run-1", 1000, true);
        assert!(grant.validate().is_ok());

        let local_rule = grant.match_plain_http("host.docker.internal", 3000, 999).expect("local rule");
        assert!(local_rule.allow_internal, "mapped localhost must allow internal address");
        assert!(grant.match_connect("host.docker.internal", 3001, 999).is_none(), "other ports stay blocked");

        let public_rule = grant.match_connect("staging.example.com", 8443, 999).expect("public api rule");
        assert!(!public_rule.allow_internal, "public host must never allow internal IP resolution");
        assert!(grant.match_plain_http("staging.example.com", 8443, 999).is_none());

        let extra_rule = grant.match_connect("cdn.example.com", 443, 999).expect("extra host rule");
        assert!(!extra_rule.allow_internal, "extra_hosts must never allow internal IP resolution");
    }

    #[tokio::test]
    async fn review_waits_while_evidence_holds_runner_gate_and_grant() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::sync::Notify;

        struct BarrierExecutor {
            entered: Arc<Notify>,
            release: Arc<Notify>,
            sink: Arc<RecordingGrantSink>,
        }

        impl FlowExecutor for BarrierExecutor {
            fn run<'a>(&'a self, _request: FlowRunRequest) -> BoxFuture<'a, Result<FlowRunResult, EvidenceError>> {
                Box::pin(async move {
                    assert!(self.sink.active.lock().unwrap().is_some(), "grant must be active");
                    self.entered.notify_one();
                    self.release.notified().await;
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

        let gate = Arc::new(RwLock::new(()));
        let sink = Arc::new(RecordingGrantSink { active: StdMutex::new(None), cleared: StdMutex::new(0) });
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let use_case = Arc::new(RunFlow::new(
            Arc::new(BarrierExecutor { entered: entered.clone(), release: release.clone(), sink: sink.clone() }),
            Some(sink.clone()),
            gate.clone(),
            true,
        ));

        let env = Environment::new(
            UNSAVED_ID,
            EnvironmentDraft {
                name: "local".into(),
                kind: EnvironmentKind::Local,
                ui_url: None,
                api_url: Some("http://localhost:3000".into()),
                extra_hosts: vec![],
                production_enabled: false,
            },
        )
        .unwrap();
        let flow = Flow {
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
                    title: "verify 200".into(),
                    risk: Risk::ReadOnly,
                    action: Action::Check { check: Check::StatusIs { step: "s1".into(), status: 200 } },
                },
            ],
        };

        let ev_task = tokio::spawn({
            let use_case = use_case.clone();
            async move {
                use_case
                    .execute(FlowRunRequest {
                        run_id: "ev-lock".into(),
                        flow,
                        environment: env,
                        output_dir: PathBuf::from("/tmp/out"),
                        step_timeout_ms: DEFAULT_STEP_TIMEOUT_MS,
                        secrets: None,
                    })
                    .await
                    .unwrap()
            }
        });

        entered.notified().await;
        assert!(sink.active.lock().unwrap().is_some());

        let review_entered = Arc::new(AtomicBool::new(false));
        let review_task = tokio::spawn({
            let gate = gate.clone();
            let sink = sink.clone();
            let review_entered = review_entered.clone();
            async move {
                let _read = gate.read().await;
                assert!(sink.active.lock().unwrap().is_none(), "grant must be cleared before review runs");
                review_entered.store(true, Ordering::SeqCst);
            }
        });

        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        assert!(!review_entered.load(Ordering::SeqCst), "review must wait while evidence grant is open");

        release.notify_one();
        ev_task.await.unwrap();
        review_task.await.unwrap();
        assert!(review_entered.load(Ordering::SeqCst));
    }
}
