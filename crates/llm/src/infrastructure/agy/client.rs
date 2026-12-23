use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::process::{Child, Command};

use super::config::AgyConfig;
use super::env::scrub_agy_env;
use super::envelope::{AgyAnswer, AgyResult, classify_agy_failure};
use crate::infrastructure::cli::{MAX_OUTPUT_BYTES, exceeded_cap, read_capped};
use crate::{LlmError, Structured, StructuredModel};

const NOTOOLS_AGENT_NAME: &str = "notools";
const NOTOOLS_AGENT_REL_PATH: &str = ".agents/agents/notools.md";
const NOTOOLS_AGENT_CONTENT: &str = "---\nname: notools\ndescription: No-tools reviewer agent\ntools: []\n---\nYou are a read-only reviewer with no tools.\n";
const LOCKDOWN_SETTINGS: &str =
    r#"{"permissions":{"deny":["command(*)","read_file(*)","write_file(*)","read_url(*)","execute_url(*)","mcp(*)"]}}"#;
const PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(15);
const SPAWN_RETRIES: u32 = 20;
const SPAWN_RETRY_DELAY: Duration = Duration::from_millis(50);

pub const AGY_REQUIRED_FLAGS: &[&str] = &[
    "--agent",
    "--disable-slash-commands",
    "--input-format",
    "--json-schema",
    "--model",
    "--output-format",
    "--print-timeout",
    "--settings",
];

#[derive(Debug, Clone)]
pub struct AgyCliModel {
    config: AgyConfig,
}

impl AgyCliModel {
    pub fn new(config: AgyConfig) -> Result<Self, LlmError> {
        config.validate()?;
        Ok(Self { config })
    }

    pub(crate) fn build_args(&self, schema: &Value) -> Vec<String> {
        let timeout = format!("{}s", self.config.timeout.as_secs().max(1));
        vec![
            "--agent".into(),
            NOTOOLS_AGENT_NAME.into(),
            "--model".into(),
            self.config.model.clone(),
            "--input-format".into(),
            "stream-json".into(),
            "--output-format".into(),
            "stream-json".into(),
            "--json-schema".into(),
            schema.to_string(),
            "--disable-slash-commands".into(),
            "--settings".into(),
            LOCKDOWN_SETTINGS.into(),
            "--print-timeout".into(),
            timeout,
        ]
    }

    pub(crate) fn prepare_agent_dir(&self) -> Result<TempDir, LlmError> {
        // Isolate agy in a qgate-owned dir so a reviewed repo's `.agents/` cannot override `notools`.
        let dir = match &self.config.work_dir {
            Some(parent) => {
                std::fs::create_dir_all(parent)
                    .map_err(|e| LlmError::Unavailable(format!("cannot create agy work dir: {e}")))?;
                tempfile::Builder::new().prefix("qgate-agy-").tempdir_in(parent)
            }
            None => tempfile::Builder::new().prefix("qgate-agy-").tempdir(),
        }
        .map_err(|e| LlmError::Unavailable(format!("cannot create agy isolation dir: {e}")))?;
        let agent_path = dir.path().join(NOTOOLS_AGENT_REL_PATH);
        if let Some(parent) = agent_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| LlmError::Unavailable(format!("cannot create agy agent dir: {e}")))?;
        }
        std::fs::write(&agent_path, NOTOOLS_AGENT_CONTENT)
            .map_err(|e| LlmError::Unavailable(format!("cannot write agy notools agent: {e}")))?;
        Ok(dir)
    }

    pub async fn preflight_status(&self) -> Result<(), LlmError> {
        let mut command = Command::new(&self.config.agy_bin);
        command.args(["login", "--status"]);
        scrub_agy_env(&mut command);
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        let mut child = spawn_with_retry(&mut command)
            .await
            .map_err(|e| LlmError::Unavailable(format!("cannot start {}: {e}", self.config.agy_bin.display())))?;
        let output = tokio::time::timeout(PREFLIGHT_TIMEOUT, capped_output(&mut child))
            .await
            .map_err(|_| LlmError::Unavailable("agy login --status timed out".into()))?
            .map_err(|e| LlmError::Unavailable(format!("agy login --status failed: {e}")))?;
        if output.status.success() {
            return Ok(());
        }
        let detail = format!(
            "{} {}",
            String::from_utf8_lossy(&output.stderr).trim(),
            String::from_utf8_lossy(&output.stdout).trim()
        );
        Err(LlmError::Unavailable(format!(
            "not logged in to agy; run `docker compose exec -it qgate qgate-agy-login` ({})",
            detail.trim()
        )))
    }

    async fn run_structured(
        &self,
        system: &str,
        user_prompt: &str,
        schema: &Value,
    ) -> Result<Structured<Value>, LlmError> {
        let first = self.attempt(system, user_prompt, schema).await;
        let Err(LlmError::InvalidResponse(reason)) = &first else {
            return first;
        };
        let retry_prompt = format!(
            "{user_prompt}\n\nYour previous answer was rejected ({reason}). Answer again, strictly matching the schema."
        );
        self.attempt(system, &retry_prompt, schema).await
    }

    async fn attempt(&self, system: &str, user_prompt: &str, schema: &Value) -> Result<Structured<Value>, LlmError> {
        let agent_dir = self.prepare_agent_dir()?;
        let args = self.build_args(schema);
        let stdin_line = format_stdin_event(system, user_prompt);
        let AgyAnswer { payload, usage, cost_usd } = self.run(args, &stdin_line, agent_dir.path()).await?;
        let value = match payload {
            Value::String(text) => serde_json::from_str(&text)
                .map_err(|e| LlmError::InvalidResponse(format!("answer does not match the schema: {e}")))?,
            other => other,
        };
        Ok(Structured { value, usage, cost_usd })
    }

    async fn run(&self, args: Vec<String>, stdin_payload: &str, cwd: &Path) -> Result<AgyAnswer, LlmError> {
        let mut command = Command::new(&self.config.agy_bin);
        command.args(args);
        scrub_agy_env(&mut command);
        command.current_dir(cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        let mut child = spawn_with_retry(&mut command)
            .await
            .map_err(|e| LlmError::Unavailable(format!("cannot start {}: {e}", self.config.agy_bin.display())))?;
        let mut stdin = child.stdin.take().ok_or_else(|| LlmError::Unavailable("agy stdin unavailable".into()))?;
        let payload = stdin_payload.to_owned();
        let feed = tokio::spawn(async move {
            let _ = stdin.write_all(payload.as_bytes()).await;
        });
        let stdout = child.stdout.take().ok_or_else(|| LlmError::Unavailable("agy stdout unavailable".into()))?;
        let stderr = child.stderr.take().ok_or_else(|| LlmError::Unavailable("agy stderr unavailable".into()))?;
        let collected = async {
            let streams =
                tokio::try_join!(read_capped(stdout, MAX_OUTPUT_BYTES), read_capped(stderr, MAX_OUTPUT_BYTES))?;
            child.wait().await?;
            Ok::<_, std::io::Error>(streams)
        };
        let (stdout, stderr) = tokio::time::timeout(self.config.timeout, collected)
            .await
            .map_err(|_| LlmError::Unavailable(format!("agy did not finish within {:?}", self.config.timeout)))?
            .map_err(|e| match exceeded_cap(&e) {
                true => LlmError::Unavailable(format!("agy output exceeded {MAX_OUTPUT_BYTES} bytes")),
                false => LlmError::Unavailable(format!("agy failed: {e}")),
            })?;
        let _ = feed.await;

        let stdout = String::from_utf8_lossy(&stdout);
        let stderr = String::from_utf8_lossy(&stderr);
        match AgyResult::parse_stream(&stdout) {
            Some(result) => result.into_answer(),
            None => Err(classify_agy_failure(&format!("{} {}", stderr.trim(), stdout.trim()))),
        }
    }
}

fn format_stdin_event(system: &str, user_prompt: &str) -> String {
    let combined = if system.trim().is_empty() { user_prompt.to_owned() } else { format!("{system}\n\n{user_prompt}") };
    let line = json!({
        "event": "user",
        "message": {
            "role": "user",
            "content": [{"type": "text", "text": combined}]
        }
    });
    format!("{line}\n")
}

async fn capped_output(child: &mut Child) -> std::io::Result<Output> {
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(std::io::Error::other("output unavailable"));
    };
    let (stdout, stderr) =
        tokio::try_join!(read_capped(stdout, MAX_OUTPUT_BYTES), read_capped(stderr, MAX_OUTPUT_BYTES))?;
    Ok(Output { status: child.wait().await?, stdout, stderr })
}

async fn spawn_with_retry(command: &mut Command) -> std::io::Result<Child> {
    let mut attempts_left = SPAWN_RETRIES;
    loop {
        match command.spawn() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && attempts_left > 0 => {
                attempts_left -= 1;
                tokio::time::sleep(SPAWN_RETRY_DELAY).await;
            }
            other => return other,
        }
    }
}

impl StructuredModel for AgyCliModel {
    fn structured_json<'a>(
        &'a self,
        system: &'a str,
        user_prompt: &'a str,
        schema: &'a Value,
    ) -> BoxFuture<'a, Result<Structured<Value>, LlmError>> {
        Box::pin(self.run_structured(system, user_prompt, schema))
    }

    fn preflight(&self) -> BoxFuture<'_, Result<(), LlmError>> {
        Box::pin(self.preflight_status())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_args_enforces_notools_agent_lockdown_and_stream_json() {
        let model = AgyCliModel::new(AgyConfig::default()).unwrap();
        let schema = json!({"type":"object"});
        let args = model.build_args(&schema);

        assert!(args.windows(2).any(|w| w == ["--agent", "notools"]), "{args:?}");
        assert!(args.windows(2).any(|w| w == ["--input-format", "stream-json"]), "{args:?}");
        assert!(args.windows(2).any(|w| w == ["--output-format", "stream-json"]), "{args:?}");
        assert!(args.contains(&"--disable-slash-commands".to_string()), "{args:?}");
        assert!(!args.contains(&"-p".to_string()) && !args.contains(&"--print".to_string()), "{args:?}");
        assert!(!args.contains(&"--dangerously-skip-permissions".to_string()), "{args:?}");

        let settings_idx = args.iter().position(|a| a == "--settings").expect("settings flag");
        let settings: Value = serde_json::from_str(&args[settings_idx + 1]).expect("valid settings json");
        let deny = settings["permissions"]["deny"].as_array().expect("deny array");
        for rule in ["command(*)", "read_file(*)", "write_file(*)", "read_url(*)", "execute_url(*)", "mcp(*)"] {
            assert!(deny.iter().any(|v| v == rule), "missing deny rule {rule}");
        }
    }

    #[test]
    fn prepare_agent_dir_writes_notools_outside_reviewed_repo() {
        let repo = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let model =
            AgyCliModel::new(AgyConfig { work_dir: Some(work.path().to_path_buf()), ..AgyConfig::default() }).unwrap();
        let dir = model.prepare_agent_dir().unwrap();

        assert_ne!(dir.path(), repo.path());
        assert!(dir.path().starts_with(work.path()));
        let agent = std::fs::read_to_string(dir.path().join(".agents/agents/notools.md")).unwrap();
        assert!(agent.contains("tools: []"), "{agent}");
        assert!(agent.contains("name: notools"), "{agent}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn end_to_end_fake_agy_reads_stdin_uses_isolated_cwd_and_preflights() {
        use std::os::unix::fs::PermissionsExt;

        let bin_dir = tempfile::tempdir().unwrap();
        let repo_dir = tempfile::tempdir().unwrap();
        let script = bin_dir.path().join("fake-agy");
        let fixture = include_str!("fixtures/stream_success.jsonl");
        let body = format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"login\" ] && [ \"$2\" = \"--status\" ]; then exit 0; fi\n\
             if [ \"$(pwd)\" = \"{repo}\" ]; then echo 'ran in repo' >&2; exit 2; fi\n\
             if ! grep -q 'tools: \\[\\]' .agents/agents/notools.md; then echo 'missing notools' >&2; exit 3; fi\n\
             cat >/dev/null\n\
             cat <<'JSON'\n{fixture}JSON\n",
            repo = repo_dir.path().display()
        );
        std::fs::write(&script, body).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let model = AgyCliModel::new(AgyConfig { agy_bin: script, ..AgyConfig::default() }).unwrap();
        model.preflight().await.unwrap();
        let out = model.structured_json("sys", "user", &json!({"type":"object"})).await.unwrap();
        assert_eq!(out.value["answer"], "ok");
        assert_eq!(out.cost_usd, 0.0);
        assert_eq!(out.usage.input_tokens, 2648);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn preflight_failure_tells_user_to_run_login_helper() {
        use std::os::unix::fs::PermissionsExt;

        let bin_dir = tempfile::tempdir().unwrap();
        let script = bin_dir.path().join("fake-agy-logged-out");
        std::fs::write(&script, "#!/bin/sh\necho 'not signed in' >&2\nexit 1\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let model = AgyCliModel::new(AgyConfig { agy_bin: script, ..AgyConfig::default() }).unwrap();
        let err = model.preflight().await.unwrap_err();
        assert!(
            matches!(err, LlmError::Unavailable(m) if m.contains("not logged in") && m.contains("qgate-agy-login"))
        );
    }

    #[test]
    fn every_long_flag_passed_by_agy_adapter_is_in_required_flags() {
        let model = AgyCliModel::new(AgyConfig::default()).unwrap();
        let args = model.build_args(&json!({"type": "object"}));
        for arg in args.iter().filter(|a| a.starts_with("--")) {
            assert!(
                AGY_REQUIRED_FLAGS.contains(&arg.as_str()),
                "flag {arg} is passed by AgyCliModel but missing from AGY_REQUIRED_FLAGS"
            );
        }
    }
}
