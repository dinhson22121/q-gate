use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use super::clis_wiring::cli_kind_for;
use super::pipeline::AppContext;
use super::serve::repo_source;
use super::{EXIT_ERROR, EXIT_OK};
use qgate_clis::domain::CliKind;
use qgate_history::application::RunProvenance;
use qgate_watch::application::ports::RepoSource;

const TOOLCHAINS: &[(&str, &str)] = &[
    ("git", "--version"),
    ("go", "version"),
    ("java", "-version"),
    ("mvn", "--version"),
    ("gradle", "--version"),
    ("node", "--version"),
    ("python3", "--version"),
    ("cargo", "--version"),
];
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, PartialEq, Eq)]
enum Level {
    Ok,
    Warn,
    Fail,
}

struct Line {
    level: Level,
    text: String,
}

pub async fn doctor(context: &AppContext) -> ExitCode {
    let mut lines = vec![
        Line { level: Level::Ok, text: format!("config dir {}", context.paths.config_dir.display()) },
        Line { level: Level::Ok, text: format!("data dir {}", context.paths.data_dir.display()) },
    ];
    lines.push(cli_line(context).await);
    lines.extend(provenance_lines(context).await);
    if context.server().jira.enabled {
        lines.push(Line { level: Level::Ok, text: "jira provider: Atlassian Remote MCP (OAuth)".into() });
    }
    lines.push(match context.open_history() {
        Ok(_) => Line { level: Level::Ok, text: "history database is writable".into() },
        Err(e) => Line { level: Level::Fail, text: format!("history database: {e:#}") },
    });
    lines.push(match repo_source(context).list().await {
        Ok(repos) if repos.is_empty() => Line {
            level: Level::Warn,
            text: format!("no git repositories found under {}", context.server().repos.roots.join(", ")),
        },
        Ok(repos) => Line { level: Level::Ok, text: format!("{} repositories found", repos.len()) },
        Err(e) => Line { level: Level::Fail, text: format!("repository discovery: {e}") },
    });
    for (program, flag) in TOOLCHAINS {
        lines.push(probe(program, flag).await);
    }
    print_lines(&lines);
    let failed = lines.iter().any(|l| l.level == Level::Fail);
    ExitCode::from(if failed { EXIT_ERROR } else { EXIT_OK })
}

async fn provenance_lines(context: &AppContext) -> Vec<Line> {
    let model = context.server().llm.model;
    provenance_lines_for(&context.provenance(&model).await)
}

fn provenance_lines_for(provenance: &RunProvenance) -> Vec<Line> {
    vec![
        Line { level: Level::Ok, text: format!("model {}", provenance.model) },
        Line { level: Level::Ok, text: format!("CLI version {}", provenance.cli_label()) },
        Line { level: Level::Ok, text: format!("prompt hash {}", provenance.prompt_hash) },
    ]
}

async fn cli_line(context: &AppContext) -> Line {
    let cli = cli_kind_for(context.server().llm.provider);
    let bin = match cli {
        CliKind::Claude => context.cli_config("", "").claude_bin,
        CliKind::Agy => context.agy_config("").agy_bin,
    };
    probe_cli(cli, &bin).await
}

async fn probe_cli(cli: CliKind, bin: &Path) -> Line {
    let name = cli.as_str();
    let (login, install) = match cli {
        CliKind::Claude => ("log in with `claude login` or set CLAUDE_CODE_OAUTH_TOKEN", "install Claude Code"),
        CliKind::Agy => ("log in with `qgate-agy-login`", "install it in Settings"),
    };
    let run = tokio::process::Command::new(bin).arg("--version").kill_on_drop(true).output();
    match tokio::time::timeout(PROBE_TIMEOUT, run).await {
        Ok(Ok(output)) if output.status.success() => {
            let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
            Line { level: Level::Ok, text: format!("{name} CLI {version} ({login})") }
        }
        _ => Line {
            level: Level::Fail,
            text: format!("{name} CLI not found at `{}` ({install} or set llm.{name}_bin)", bin.display()),
        },
    }
}

async fn probe(program: &str, flag: &str) -> Line {
    let run = tokio::process::Command::new(program).arg(flag).kill_on_drop(true).output();
    match tokio::time::timeout(PROBE_TIMEOUT, run).await {
        Ok(Ok(output)) if output.status.success() => {
            let text = if output.stdout.is_empty() { &output.stderr } else { &output.stdout };
            let version = String::from_utf8_lossy(text).lines().next().unwrap_or_default().trim().to_string();
            Line { level: Level::Ok, text: format!("{program}: {version}") }
        }
        _ => Line { level: Level::Warn, text: format!("{program}: not installed") },
    }
}

fn print_lines(lines: &[Line]) {
    for line in lines {
        let symbol = match line.level {
            Level::Ok => "✔",
            Level::Warn => "!",
            Level::Fail => "✘",
        };
        println!("{symbol} {}", line.text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provenance_lines_show_model_cli_version_and_prompt_hash() {
        let provenance = RunProvenance {
            model: "claude-opus-5-5".into(),
            cli: "claude".into(),
            cli_version: "2.1.0".into(),
            prompt_hash: "ff".into(),
        };
        let texts: Vec<String> = provenance_lines_for(&provenance).into_iter().map(|l| l.text).collect();
        assert_eq!(texts, ["model claude-opus-5-5", "CLI version claude 2.1.0", "prompt hash ff"]);
    }

    #[tokio::test]
    async fn cli_probe_fails_for_a_missing_binary_and_passes_for_a_working_one() {
        let missing = probe_cli(CliKind::Claude, Path::new("/definitely/missing/claude")).await;
        assert_eq!(missing.level, Level::Fail);
        assert!(missing.text.contains("llm.claude_bin"));
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("claude");
        std::fs::write(&fake, "#!/bin/sh\necho '9.9.9 (Claude Code)'\n").unwrap();
        std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let agy = probe_cli(CliKind::Agy, Path::new("/definitely/missing/agy")).await;
        assert!(agy.text.starts_with("agy CLI not found") && agy.text.contains("llm.agy_bin"));
        let found = probe_cli(CliKind::Claude, &fake).await;
        assert_eq!(found.level, Level::Ok);
        assert!(found.text.contains("9.9.9") && found.text.contains("CLAUDE_CODE_OAUTH_TOKEN"));
    }

    #[tokio::test]
    async fn probe_reports_installed_and_missing_programs() {
        assert_eq!(probe("git", "--version").await.level, Level::Ok);
        let missing = probe("qgate-definitely-missing-program", "--version").await;
        assert_eq!(missing.level, Level::Warn);
        assert!(missing.text.contains("not installed"));
    }
}
