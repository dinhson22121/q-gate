use std::fs;
use std::path::{Path, PathBuf};

const AGENT_MODULES: [&str; 6] = ["tickets", "testing", "conventions", "design", "redteam", "policy"];
// The policy assistant edits the rulebook through its application layer; it does not run the architecture agent.
const ALLOWED: [(&str, &str); 1] = [("policy", "crate::conventions::application::")];
const ANALYST_MODULE: &str = "tickets";
const ANALYST_OUTPUT: &str = "TicketBrief";

fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    entries
        .map(|entry| entry.unwrap().path())
        .flat_map(|path| if path.is_dir() { rust_files(&path) } else { vec![path] })
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        .collect()
}

fn breaks_independence(module: &str, line: &str) -> bool {
    let references_another_agent =
        AGENT_MODULES.iter().filter(|other| **other != module).any(|other| line.contains(&format!("crate::{other}::")));
    let allowed = ALLOWED.iter().any(|(from, path)| *from == module && line.contains(path));
    let hides_modules = line.contains("crate::{");
    let reads_the_analyst = module != ANALYST_MODULE && line.contains(ANALYST_OUTPUT);
    (references_another_agent && !allowed) || hides_modules || reads_the_analyst
}

#[test]
fn no_agent_refers_to_another_agent() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = Vec::new();
    for module in AGENT_MODULES {
        let files = rust_files(&src.join(module));
        assert!(!files.is_empty(), "no sources in src/{module}");
        for file in files {
            let text = fs::read_to_string(&file).unwrap();
            let broken = text.lines().enumerate().filter(|(_, line)| breaks_independence(module, line));
            found.extend(broken.map(|(i, line)| format!("{}:{}: {}", file.display(), i + 1, line.trim())));
        }
    }
    assert!(
        found.is_empty(),
        "agents must not refer to each other; pass data in the orchestrator:\n{}",
        found.join("\n")
    );
}

#[test]
fn cross_agent_references_are_detected() {
    assert!(breaks_independence("design", "use crate::tickets::domain::Ticket;"));
    assert!(breaks_independence("conventions", "use crate::review::application::TicketBrief;"));
    assert!(breaks_independence("policy", "use crate::conventions::infrastructure::ClaudeRuleModel;"));
    assert!(breaks_independence("design", "use crate::{review, tickets};"));
    assert!(!breaks_independence("policy", "use crate::conventions::application::RulebookService;"));
    assert!(!breaks_independence("design", "use crate::design::domain::spec;"));
    assert!(!breaks_independence("tickets", "use crate::review::application::TicketBrief;"));
}
