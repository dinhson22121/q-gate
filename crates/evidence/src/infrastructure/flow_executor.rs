use std::path::PathBuf;
use std::sync::Arc;

use futures::future::BoxFuture;
use qgate_sandbox::application::{ExecBackend, ExecRequest, MAX_OUTPUT_BYTES};
use serde_json::json;

use crate::application::error::EvidenceError;
use crate::application::run_flow::FlowExecutor;
use crate::domain::component::EvidenceRuntime;
use crate::domain::environment::EnvironmentKind;
use crate::domain::flow_event::{FlowOutcome, FlowRunRequest, FlowRunResult, MAX_RUN_TIMEOUT_MS, parse_flow_events};

pub type RuntimeResolver = Arc<dyn Fn() -> Result<EvidenceRuntime, EvidenceError> + Send + Sync>;

pub struct SandboxFlowExecutor {
    backend: Arc<dyn ExecBackend>,
    resolve_runtime: RuntimeResolver,
    work_dir: PathBuf,
}

impl SandboxFlowExecutor {
    pub fn new(backend: Arc<dyn ExecBackend>, resolve_runtime: RuntimeResolver, work_dir: PathBuf) -> Self {
        Self { backend, resolve_runtime, work_dir }
    }

    pub fn with_static_runtime(backend: Arc<dyn ExecBackend>, runtime: EvidenceRuntime, work_dir: PathBuf) -> Self {
        Self::new(backend, Arc::new(move || Ok(runtime.clone())), work_dir)
    }
}

impl FlowExecutor for SandboxFlowExecutor {
    fn run<'a>(&'a self, request: FlowRunRequest) -> BoxFuture<'a, Result<FlowRunResult, EvidenceError>> {
        Box::pin(async move {
            let runtime = (self.resolve_runtime)()?;
            std::fs::create_dir_all(&request.output_dir).map_err(|e| {
                EvidenceError::Execution(format!("cannot create output dir {}: {e}", request.output_dir.display()))
            })?;

            let run_cwd = self.work_dir.join(format!("evidence-{}", sanitize_run_id(&request.run_id)));
            std::fs::create_dir_all(&run_cwd).map_err(|e| {
                EvidenceError::Execution(format!("cannot create run work dir {}: {e}", run_cwd.display()))
            })?;

            let allowed_risk = match request.environment.kind() {
                EnvironmentKind::Production => "read_only",
                _ => "dangerous",
            };
            let allowed_hosts: Vec<String> = request.environment.allowed_hosts().into_iter().collect();
            let mut payload = json!({
                "flow": request.flow,
                "environment": {
                    "ui_url": request.environment.ui_url(),
                    "api_url": request.environment.api_url(),
                    "allowed_hosts": allowed_hosts,
                    "allowed_risk": allowed_risk,
                },
                "output_dir": request.output_dir.to_string_lossy(),
                "step_timeout_ms": request.step_timeout_ms,
            });
            if let Some(secrets) = &request.secrets {
                payload["secrets"] = json!(secrets);
            }
            let stdin = serde_json::to_string(&payload)
                .map_err(|e| EvidenceError::Execution(format!("cannot encode flow input: {e}")))?;

            let exec_request = ExecRequest {
                argv: vec![
                    runtime.node_bin.to_string_lossy().into_owned(),
                    runtime.flow_runner_main.to_string_lossy().into_owned(),
                ],
                cwd: run_cwd.clone(),
                env: runtime.env_vars(),
                stdin: Some(stdin),
                capture_stdout: true,
                timeout_ms: MAX_RUN_TIMEOUT_MS,
                max_output_bytes: MAX_OUTPUT_BYTES,
            };

            let exec_result = self.backend.execute(exec_request).await;
            let _ = std::fs::remove_dir_all(&run_cwd);

            if let Some(failure) = exec_result.failure {
                return Err(EvidenceError::Execution(format!("flow-runner failed to start: {}", failure.message)));
            }

            let parsed = parse_flow_events(&exec_result.stdout);
            let (outcome, error) = if exec_result.timed_out {
                (FlowOutcome::Blocked, Some("flow run timed out".into()))
            } else if !parsed.malformed_lines.is_empty() {
                (
                    FlowOutcome::Blocked,
                    Some(format!("flow-runner emitted malformed JSON line: {}", parsed.malformed_lines[0])),
                )
            } else if let Some(outcome) = parsed.outcome {
                (outcome, None)
            } else {
                let tail = exec_result.output_tail.trim();
                let msg = if tail.is_empty() {
                    "flow-runner exited without emitting flow_finished".into()
                } else {
                    format!("flow-runner exited without flow_finished: {tail}")
                };
                (FlowOutcome::Blocked, Some(msg))
            };

            Ok(FlowRunResult {
                outcome,
                steps: parsed.steps,
                video: parsed.video,
                trace: parsed.trace,
                not_run: parsed.not_run,
                exit_code: exec_result.exit_code,
                timed_out: exec_result.timed_out,
                error,
            })
        })
    }
}

fn sanitize_run_id(raw: &str) -> String {
    let cleaned: String =
        raw.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    if cleaned.is_empty() { "run".into() } else { cleaned }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use qgate_sandbox::application::ExecResult;

    use super::*;
    use crate::domain::environment::{Environment, EnvironmentDraft, UNSAVED_ID};
    use crate::domain::flow::{Action, ApiRequest, Flow, HttpMethod, Risk, Step};
    use crate::domain::flow_event::DEFAULT_STEP_TIMEOUT_MS;

    struct FakeBackend {
        seen: Mutex<Vec<ExecRequest>>,
        result: ExecResult,
    }

    impl ExecBackend for FakeBackend {
        fn execute(&self, request: ExecRequest) -> BoxFuture<'_, ExecResult> {
            self.seen.lock().unwrap().push(request);
            let res = self.result.clone();
            Box::pin(async move { res })
        }
    }

    #[tokio::test]
    async fn sends_flow_json_on_stdin_and_parses_events_from_stdout() {
        let dir = tempfile::tempdir().unwrap();
        let stdout = concat!(
            "{\"event\":\"step_started\",\"id\":\"s1\"}\n",
            "{\"event\":\"step_finished\",\"id\":\"s1\",\"outcome\":\"passed\",\"message\":null,\"duration_ms\":15,\"evidence\":[\"01-s1.json\"]}\n",
            "{\"event\":\"flow_finished\",\"outcome\":\"passed\",\"video\":\"video.webm\",\"trace\":\"trace.zip\",\"not_run\":[]}\n"
        );
        let backend = Arc::new(FakeBackend {
            seen: Mutex::new(Vec::new()),
            result: ExecResult {
                exit_code: Some(0),
                stdout: stdout.into(),
                output_tail: stdout.into(),
                ..ExecResult::default()
            },
        });
        let runtime = EvidenceRuntime {
            node_bin: PathBuf::from("/toolchains/evidence/current/node/bin/node"),
            flow_runner_main: PathBuf::from("/opt/qgate/flow-runner/src/main.js"),
            node_path: Some(PathBuf::from("/toolchains/evidence/current/runner/node_modules")),
            browsers_dir: Some(PathBuf::from("/toolchains/evidence/current/browsers")),
            ld_library_path: Some("/toolchains/evidence/current/libs/usr/lib/aarch64-linux-gnu".into()),
            fontconfig_file: None,
            in_container: true,
            manifest: None,
        };
        let executor = SandboxFlowExecutor::with_static_runtime(backend.clone(), runtime, dir.path().join("work"));
        let env = Environment::new(
            UNSAVED_ID,
            EnvironmentDraft {
                name: "local".into(),
                kind: EnvironmentKind::Local,
                ui_url: Some("http://localhost:3000".into()),
                api_url: Some("http://localhost:3000/api".into()),
                extra_hosts: vec![],
                production_enabled: false,
            },
        )
        .unwrap();
        let flow = Flow {
            title: "smoke".into(),
            steps: vec![Step {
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
            }],
        };

        let result = executor
            .run(FlowRunRequest {
                run_id: "run-42".into(),
                flow,
                environment: env,
                output_dir: dir.path().join("out"),
                step_timeout_ms: DEFAULT_STEP_TIMEOUT_MS,
                secrets: None,
            })
            .await
            .unwrap();

        assert_eq!(result.outcome, FlowOutcome::Passed);
        assert_eq!(result.steps.len(), 1);
        assert_eq!(result.video.as_deref(), Some("video.webm"));

        let req = &backend.seen.lock().unwrap()[0];
        assert_eq!(req.argv[0], "/toolchains/evidence/current/node/bin/node");
        assert_eq!(req.argv[1], "/opt/qgate/flow-runner/src/main.js");
        assert!(req.capture_stdout);
        assert_eq!(req.env.get("FLOW_RUNNER_IN_CONTAINER").map(String::as_str), Some("1"));
        let stdin_json: serde_json::Value = serde_json::from_str(req.stdin.as_deref().unwrap()).unwrap();
        assert_eq!(stdin_json["flow"]["title"], "smoke");
        assert_eq!(stdin_json["environment"]["allowed_risk"], "dangerous");
    }

    #[tokio::test]
    async fn blocks_run_when_flow_finished_missing_or_json_malformed() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = EvidenceRuntime {
            node_bin: PathBuf::from("node"),
            flow_runner_main: PathBuf::from("main.js"),
            node_path: None,
            browsers_dir: None,
            ld_library_path: None,
            fontconfig_file: None,
            in_container: false,
            manifest: None,
        };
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
            title: "smoke".into(),
            steps: vec![Step {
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
            }],
        };

        for (stdout, expected_msg) in [
            ("{\"event\":\"step_started\",\"id\":\"s1\"}\n", "without emitting flow_finished"),
            ("{\"event\":\"flow_finished\",\"outcome\":\"passed\"}\n{bad\n", "malformed JSON"),
        ] {
            let backend = Arc::new(FakeBackend {
                seen: Mutex::new(Vec::new()),
                result: ExecResult { exit_code: Some(0), stdout: stdout.into(), ..ExecResult::default() },
            });
            let executor = SandboxFlowExecutor::with_static_runtime(backend, runtime.clone(), dir.path().join("work"));
            let res = executor
                .run(FlowRunRequest {
                    run_id: "r".into(),
                    flow: flow.clone(),
                    environment: env.clone(),
                    output_dir: dir.path().join("out"),
                    step_timeout_ms: DEFAULT_STEP_TIMEOUT_MS,
                    secrets: None,
                })
                .await
                .unwrap();
            assert_eq!(res.outcome, FlowOutcome::Blocked);
            assert!(res.error.as_deref().unwrap_or("").contains(expected_msg), "{res:?}");
        }
    }
}
