use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use qgate_cache::application::digest;
use qgate_conventions::infrastructure::prompt_material as conventions_material;
use qgate_history::application::RunProvenance;
use qgate_review::infrastructure::claude::prompt_material as review_material;
use qgate_testing::application::prompt_fingerprint as testing_fingerprint;
use qgate_tickets::infrastructure::prompt_material as tickets_material;

const PROMPT_HASH_VERSION: &str = "1";
const UNKNOWN_VERSION: &str = "unknown";
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);

static PROMPT_HASH: OnceLock<String> = OnceLock::new();

fn combine_prompts<S: AsRef<[u8]>>(parts: &[S]) -> String {
    digest(std::iter::once(PROMPT_HASH_VERSION.as_bytes()).chain(parts.iter().map(AsRef::as_ref)))
}

pub fn prompt_hash() -> String {
    PROMPT_HASH
        .get_or_init(|| {
            let mut parts = review_material();
            parts.extend(tickets_material());
            parts.extend(conventions_material());
            parts.push(testing_fingerprint());
            combine_prompts(&parts)
        })
        .clone()
}

pub async fn read_cli_version(bin: &Path) -> String {
    let run = tokio::process::Command::new(bin).arg("--version").kill_on_drop(true).output();
    match tokio::time::timeout(VERSION_TIMEOUT, run).await {
        Ok(Ok(output)) if output.status.success() => parse_version(&String::from_utf8_lossy(&output.stdout)),
        _ => UNKNOWN_VERSION.into(),
    }
}

fn parse_version(stdout: &str) -> String {
    let line = stdout.lines().next().unwrap_or_default().trim();
    if line.is_empty() { UNKNOWN_VERSION.into() } else { line.into() }
}

pub fn provenance_for(model: &str, cli: &str, cli_version: &str) -> RunProvenance {
    RunProvenance {
        model: model.trim().to_string(),
        cli: cli.trim().to_string(),
        cli_version: cli_version.trim().to_string(),
        prompt_hash: prompt_hash(),
    }
}

pub async fn current_provenance(model: &str, cli: &str, bin: &Path) -> RunProvenance {
    let version = read_cli_version(bin).await;
    provenance_for(model, cli, &version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_hash_is_stable_64_hex() {
        let hash = prompt_hash();
        assert_eq!(hash, prompt_hash());
        assert_eq!(hash.len(), 64);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn combined_hash_changes_when_any_prompt_changes() {
        let base = combine_prompts(&["review", "audit", "criteria"]);
        assert_eq!(base, combine_prompts(&["review", "audit", "criteria"]));
        assert_ne!(base, combine_prompts(&["review", "audit", "criteria!"]));
        assert_ne!(base, combine_prompts(&["review", "audit"]));
        assert_ne!(base, combine_prompts(&["reviewaudit", "criteria"]));
    }

    #[test]
    fn version_is_the_trimmed_first_line_or_unknown() {
        assert_eq!(parse_version("  2.1.0 (Claude Code)\nextra\n"), "2.1.0 (Claude Code)");
        assert_eq!(parse_version("\n"), UNKNOWN_VERSION);
    }

    #[tokio::test]
    async fn unreadable_binary_reports_unknown() {
        assert_eq!(read_cli_version(Path::new("/definitely/missing/claude")).await, UNKNOWN_VERSION);
    }

    #[tokio::test]
    async fn provenance_reflects_updated_binary_version_without_stale_cache() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("claude");
        std::fs::write(&fake, "#!/bin/sh\necho '1.0.0'\n").unwrap();
        std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let p1 = current_provenance("claude-opus-4-6", "claude", &fake).await;
        assert_eq!(p1.cli, "claude");
        assert_eq!(p1.cli_version, "1.0.0");

        let fake2 = dir.path().join("claude-v2");
        std::fs::write(&fake2, "#!/bin/sh\necho '2.0.0'\n").unwrap();
        std::fs::set_permissions(&fake2, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let p2 = current_provenance("claude-opus-4-6", "claude", &fake2).await;
        assert_eq!(p2.cli_version, "2.0.0");
    }
}
