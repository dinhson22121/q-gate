use std::io::{IsTerminal, Read};
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result, bail};

use super::args::{AuthAction, OutputFormat, ReposAction, ReviewArgs, SecretKind};
use super::pipeline::{AppContext, ReviewPipeline, ReviewRequest};
use super::render::{DisplayFilter, TerminalView, render_json, render_terminal, terminal_safe};
use super::serve::{REPOS_FILE, repo_source, resolve_base_target};
use super::tickets::build_source;
use super::{EXIT_GATE_FAILED, EXIT_OK};
use qgate_history::application::Trigger;
use qgate_review::application::ReviewProgress;
use qgate_review::infrastructure::local_git::{DiffTarget, discover_root};
use qgate_review::infrastructure::snapshot::resolve_commit;
use qgate_settings::application::{CredentialName, delete_secret, store_secret};
use qgate_tickets::application::{Ticket, TicketKey, TicketSource};
use qgate_watch::application::ports::{RepoRegistry, RepoSource};
use qgate_watch::infrastructure::toml_registry::TomlRepoRegistry;

struct StderrProgress {
    enabled: bool,
}

impl ReviewProgress for StderrProgress {
    fn started(&self, files: usize, batches: usize) {
        if self.enabled {
            eprintln!("qgate: reviewing {files} file(s) in {batches} batch(es)…");
        }
    }
}

pub async fn review(context: Arc<AppContext>, args: ReviewArgs) -> Result<ExitCode> {
    let root = discover_root(&args.repo).await?;
    let target = match (args.base, args.commit) {
        (Some(base), _) => DiffTarget::Base(base),
        (None, Some(rev)) => DiffTarget::Commit(resolve_commit(&root, &rev).await?),
        (None, None) if args.working_tree => DiffTarget::WorkingTree,
        (None, None) => resolve_base_target(&root, &context).await,
    };
    let history = if args.no_record {
        None
    } else {
        context.open_history().map_err(|e| eprintln!("qgate: warning: history disabled: {e:#}")).ok()
    };
    let request = ReviewRequest {
        repo_root: root,
        target,
        trigger: Trigger::Manual,
        explicit_ticket: args.ticket,
        branch: None,
        ticket_in_progress: false,
        included_commits: Vec::new(),
    };
    let progress = StderrProgress { enabled: args.format == OutputFormat::Terminal };
    let outcome = ReviewPipeline::new(context, history).run(&request, &progress).await?;

    let note = outcome.ticket_note.as_deref();
    match args.format {
        OutputFormat::Json => println!("{}", render_json(&outcome.report, note, outcome.run_id)),
        OutputFormat::Terminal => {
            let filter = DisplayFilter {
                min_severity: outcome.config.report.min_severity,
                min_confidence: outcome.config.report.min_confidence,
            };
            let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
            print!("{}", render_terminal(&TerminalView { report: &outcome.report, filter, ticket_note: note, color }));
        }
    }
    Ok(ExitCode::from(if outcome.report.gate.passed { EXIT_OK } else { EXIT_GATE_FAILED }))
}

pub async fn repos(context: Arc<AppContext>, action: ReposAction) -> Result<ExitCode> {
    let registry = TomlRepoRegistry::new(context.paths.config_dir.join(REPOS_FILE));
    match action {
        ReposAction::Add { path } => {
            let repo = registry.add(&path).await?;
            println!("Watching {} ({})", repo.name, repo.path.display());
        }
        ReposAction::Remove { path } => {
            let removed = registry.remove(&path).await?;
            println!("{}", if removed { "Removed." } else { "Not in the explicit list." });
        }
        ReposAction::List => {
            let repos = repo_source(&context).list().await?;
            if repos.is_empty() {
                println!("No repositories found under {}.", context.server().repos.roots.join(", "));
            }
            for repo in repos {
                println!("{}\t{}", repo.name, repo.path.display());
            }
        }
    }
    Ok(ExitCode::from(EXIT_OK))
}

pub fn auth(context: &AppContext, action: AuthAction) -> Result<ExitCode> {
    match action {
        AuthAction::Set { name } => {
            let secret = read_secret(name)?;
            store_secret(credential(name), &secret, context.store.as_ref())?;
            println!("Stored {}.", credential(name).as_str());
        }
        AuthAction::Delete { name } => {
            delete_secret(credential(name), context.store.as_ref())?;
            println!("Deleted {}.", credential(name).as_str());
        }
    }
    Ok(ExitCode::from(EXIT_OK))
}

fn credential(kind: SecretKind) -> CredentialName {
    match kind {
        SecretKind::Jira => CredentialName::JiraApiToken,
    }
}

fn read_secret(kind: SecretKind) -> Result<String> {
    if std::io::stdin().is_terminal() {
        let prompt = match kind {
            SecretKind::Jira => "Jira API token: ",
        };
        return rpassword::prompt_password(prompt).context("could not read the secret");
    }
    let mut value = String::new();
    std::io::stdin().read_to_string(&mut value).context("could not read the secret from stdin")?;
    if value.trim().is_empty() {
        bail!("no secret provided on stdin");
    }
    Ok(value)
}

pub async fn fetch_ticket(context: Arc<AppContext>, key: String) -> Result<ExitCode> {
    let ticket_key = TicketKey::parse(&key).map_err(|e| anyhow::anyhow!("{e}"))?;
    let server = context.server();
    let source = build_source(&server.jira, &context.store)
        .context("building the Jira source (check [jira] provider in the server config)")?;
    let ticket = source.fetch(&ticket_key).await.context("fetching the ticket from Jira")?;
    print!("{}", terminal_safe(&render_ticket(&ticket), false));
    Ok(ExitCode::from(EXIT_OK))
}

fn render_ticket(ticket: &Ticket) -> String {
    let mut lines = vec![format!("Key:     {}", ticket.key), format!("Title:   {}", ticket.title)];
    lines.extend(ticket.status.iter().map(|status| format!("Status:  {status}")));
    lines.extend(ticket.issue_type.iter().map(|issue_type| format!("Type:    {issue_type}")));
    lines.extend(ticket.url.iter().map(|url| format!("URL:     {url}")));
    if ticket.criteria.is_empty() {
        lines.push("Acceptance criteria: (none)".into());
    } else {
        lines.push(format!("Acceptance criteria ({}):", ticket.criteria.len()));
        lines.extend(ticket.criteria.iter().map(|criterion| format!("  - {criterion}")));
    }
    lines.extend(ticket.design_links.iter().map(|link| format!("Design:  {link}")));
    lines.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ticket_is_printed_with_the_fields_it_has() {
        let mut ticket = Ticket::new(TicketKey::parse("KAN-1").unwrap(), "Export");
        assert_eq!(render_ticket(&ticket), "Key:     KAN-1\nTitle:   Export\nAcceptance criteria: (none)\n");
        ticket.status = Some("Open".into());
        ticket.criteria = vec!["CSV has a header".into()];
        ticket.design_links = vec!["https://design.example/1".into()];
        let text = render_ticket(&ticket);
        assert!(text.contains("Status:  Open\n"));
        assert!(text.contains("Acceptance criteria (1):\n  - CSV has a header\n"));
        assert!(text.ends_with("Design:  https://design.example/1\n"));
    }

    #[test]
    fn secret_kinds_map_to_credentials() {
        assert_eq!(credential(SecretKind::Jira), CredentialName::JiraApiToken);
    }

    #[test]
    fn progress_is_silent_when_disabled() {
        StderrProgress { enabled: false }.started(1, 1);
        StderrProgress { enabled: true }.started(1, 1);
    }
}
