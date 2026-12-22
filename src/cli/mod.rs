mod agents;
mod args;
mod caching;
mod clis_wiring;
mod commands;
mod dashboard_url;
mod doctor;
mod eval;
mod evidence_flows;
mod evidence_runner;
mod fingerprint;
mod learn;
mod merge_watch;
mod pipeline;
mod policy;
mod proxy;
mod render;
#[cfg(unix)]
mod runner;
mod runtime;
mod serve;
mod tickets;

use std::process::ExitCode;
use std::sync::Arc;

pub use args::Cli;
use args::Command;
use pipeline::AppContext;
#[cfg(target_os = "linux")]
pub use runner::supervise_if_asked;

pub const EXIT_OK: u8 = 0;
pub const EXIT_GATE_FAILED: u8 = 1;
pub const EXIT_ERROR: u8 = 2;

const INIT_REMOVED: &str = "qgate init was removed: settings now live in the dashboard (Settings → Export/Import)";
const EVAL_CONFIG_REMOVED: &str =
    "qgate eval --config was removed: settings now live in the dashboard (Settings → Export/Import)";

const LOGIN_URL_REMOVED: &str =
    "qgate login-url was removed: the dashboard no longer needs a login, open http://localhost:3690";

pub(crate) fn removed_notice(command: &Command) -> Option<&'static str> {
    match command {
        Command::Init(_) => Some(INIT_REMOVED),
        Command::LoginUrl => Some(LOGIN_URL_REMOVED),
        Command::Eval(args) if args.action.is_none() && args.run.config.is_some() => Some(EVAL_CONFIG_REMOVED),
        _ => None,
    }
}

pub async fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    if let Some(notice) = removed_notice(&cli.command) {
        eprintln!("{notice}");
        return Ok(ExitCode::from(EXIT_ERROR));
    }
    if let Command::Runner(args) = &cli.command {
        #[cfg(unix)]
        return runner::runner(args).await;
        #[cfg(not(unix))]
        anyhow::bail!("qgate runner needs Unix sockets (socket {})", args.socket.display());
    }
    if let Command::Proxy(args) = &cli.command {
        return proxy::proxy(args).await;
    }
    let context = Arc::new(AppContext::load()?);
    match cli.command {
        Command::Serve => serve::serve(context).await.map(|()| ExitCode::from(EXIT_OK)),
        Command::Review(args) => commands::review(context, args).await,
        Command::Doctor => Ok(doctor::doctor(&context).await),
        Command::Repos { action } => commands::repos(context, action).await,
        Command::Auth { action } => commands::auth(&context, action),
        Command::Ticket { key } => commands::fetch_ticket(context, key).await,
        Command::Eval(args) => Ok(eval::eval(context, args).await),
        Command::Init(_) | Command::LoginUrl | Command::Runner(_) | Command::Proxy(_) => unreachable!("handled above"),
    }
}

#[cfg(test)]
mod removed_tests {
    use clap::Parser;

    use super::*;

    fn notice(args: &[&str]) -> Option<&'static str> {
        let cli = Cli::try_parse_from(std::iter::once("qgate").chain(args.iter().copied())).unwrap();
        removed_notice(&cli.command)
    }

    #[test]
    fn removed_commands_parse_and_explain_where_settings_went() {
        assert_eq!(notice(&["init"]), Some(INIT_REMOVED));
        assert_eq!(notice(&["init", "--repo", "."]), Some(INIT_REMOVED));
        assert_eq!(notice(&["login-url"]), Some(LOGIN_URL_REMOVED));
        assert_eq!(notice(&["eval", "--config", "x.toml"]), Some(EVAL_CONFIG_REMOVED));
        assert!(INIT_REMOVED.contains("Settings → Export/Import"));
    }

    #[test]
    fn live_commands_are_not_reported_as_removed() {
        assert_eq!(notice(&["doctor"]), None);
        assert_eq!(notice(&["eval", "--runs", "2"]), None);
        assert_eq!(notice(&["eval", "list"]), None);
    }
}
