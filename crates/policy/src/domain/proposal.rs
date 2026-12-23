use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::fields::{
    ADMIN_ONLY_REASON, CHECKS_FIELD, FieldAccess, GATE_PREFIX, RUN_REPO_CHECKS_FIELD, Sensitivity, WEBHOOK_FIELD,
    classify,
};
use super::gate::loosens_setting;
use super::json::{get, same_kind};

pub const MAX_DESCRIPTION_CHARS: usize = 8_000;
pub const MAX_ITEMS: usize = 20;
const CHANGED_TWICE: &str = "changed twice in one proposal";
const MAX_TITLE_CHARS: usize = 160;
const MAX_TEXT_CHARS: usize = 2_000;
const MAX_GLOBS: usize = 10;
const MAX_CHECK_TIMEOUT_SECS: u64 = 6 * 60 * 60;
pub const PROPOSAL_TTL_HOURS: i64 = 24;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProposalDraft {
    pub summary: String,
    pub settings_changes: Vec<DraftSetting>,
    pub rule_changes: Vec<DraftRule>,
    pub gate_changes: Vec<DraftGate>,
    pub check_suggestions: Vec<DraftCheck>,
    pub unsupported: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DraftSetting {
    pub path: String,
    pub value_json: String,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleAction {
    #[default]
    Add,
    Edit,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DraftRule {
    pub action: RuleAction,
    pub rule_id: String,
    pub title: String,
    pub description: String,
    pub scope_globs: Vec<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DraftGate {
    pub field: String,
    pub value_json: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DraftCheck {
    pub name: String,
    pub command: Vec<String>,
    pub required: bool,
    pub timeout_secs: u64,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingChange {
    pub path: String,
    pub old: Value,
    pub new: Value,
    pub reason: String,
    pub sensitivity: Vec<Sensitivity>,
    pub restart_required: bool,
}

impl SettingChange {
    pub fn is_sensitive(&self) -> bool {
        !self.sensitivity.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExistingRule {
    pub id: String,
    pub title: String,
    pub description: String,
    pub status: String,
    pub scope_globs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleChange {
    pub action: RuleAction,
    pub replaces: Option<(String, String)>,
    pub title: String,
    pub description: String,
    pub scope_globs: Vec<String>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RejectedItem {
    pub kind: String,
    pub subject: String,
    pub reason: String,
}

impl RejectedItem {
    pub fn new(kind: &str, subject: impl Into<String>, reason: impl Into<String>) -> Self {
        Self { kind: kind.into(), subject: clip(&subject.into(), MAX_TITLE_CHARS), reason: reason.into() }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProposalContent {
    pub summary: String,
    pub settings: Vec<SettingChange>,
    pub rules: Vec<RuleChange>,
    pub rejected: Vec<RejectedItem>,
    pub unsupported: Vec<String>,
}

impl ProposalContent {
    pub fn is_empty(&self) -> bool {
        self.settings.is_empty() && self.rules.is_empty()
    }
}

pub struct ProposalContext<'a> {
    pub settings: &'a Value,
    pub locked: &'a [String],
    pub restart_required: &'a [String],
    pub rules: &'a [ExistingRule],
}

pub(crate) fn clip(text: &str, max: usize) -> String {
    let trimmed = text.trim();
    match trimmed.char_indices().nth(max) {
        Some((cut, _)) => format!("{}…", &trimmed[..cut]),
        None => trimmed.to_string(),
    }
}

fn parse_json(raw: &str) -> Result<Value, String> {
    serde_json::from_str(raw.trim()).map_err(|_| "the value is not valid JSON".to_string())
}

pub fn validate_draft(draft: &ProposalDraft, ctx: &ProposalContext<'_>) -> ProposalContent {
    let mut rejected = Vec::new();
    too_many("gate", draft.gate_changes.len(), &mut rejected);
    let gate_drafts: Vec<DraftSetting> = draft
        .gate_changes
        .iter()
        .take(MAX_ITEMS)
        .map(|g| DraftSetting {
            path: format!("{GATE_PREFIX}{}", g.field.trim()),
            value_json: g.value_json.clone(),
            reason: g.reason.clone(),
        })
        .collect();
    let mut settings = validate_settings(&draft.settings_changes, ctx, &mut rejected);
    settings.extend(validate_gate_settings(&gate_drafts, ctx, &settings, &mut rejected));
    match validate_checks(&draft.check_suggestions, ctx, &mut rejected) {
        Some(change) if settings.iter().any(|c| c.path == change.path) => {
            rejected.push(RejectedItem::new("check", CHECKS_FIELD, CHANGED_TWICE));
        }
        change => settings.extend(change),
    }
    let rules = validate_rules(&draft.rule_changes, ctx.rules, &mut rejected);
    ProposalContent {
        summary: clip(&draft.summary, MAX_TEXT_CHARS),
        settings,
        rules,
        rejected,
        unsupported: draft.unsupported.iter().take(MAX_ITEMS).map(|u| clip(u, MAX_TEXT_CHARS)).collect(),
    }
}

fn validate_gate_settings(
    drafts: &[DraftSetting],
    ctx: &ProposalContext<'_>,
    accepted: &[SettingChange],
    rejected: &mut Vec<RejectedItem>,
) -> Vec<SettingChange> {
    let mut out: Vec<SettingChange> = Vec::new();
    for draft in drafts {
        let known = matches!(classify(&draft.path), FieldAccess::Settable(_));
        let all: Vec<SettingChange> = accepted.iter().chain(out.iter()).cloned().collect();
        let result =
            if known { validate_setting(&draft.path, draft, ctx, &all) } else { Err("unknown gate field".to_string()) };
        match result {
            Ok(Some(change)) => out.push(change),
            Ok(None) => {}
            Err(reason) => rejected.push(RejectedItem::new("gate", &draft.path, reason)),
        }
    }
    out
}

fn too_many(kind: &str, count: usize, rejected: &mut Vec<RejectedItem>) {
    if count > MAX_ITEMS {
        rejected.push(RejectedItem::new(
            kind,
            format!("{} more", count - MAX_ITEMS),
            "too many changes in one proposal",
        ));
    }
}

fn validate_settings(
    drafts: &[DraftSetting],
    ctx: &ProposalContext<'_>,
    rejected: &mut Vec<RejectedItem>,
) -> Vec<SettingChange> {
    too_many("setting", drafts.len(), rejected);
    let mut out: Vec<SettingChange> = Vec::new();
    for draft in drafts.iter().take(MAX_ITEMS) {
        let path = draft.path.trim();
        match validate_setting(path, draft, ctx, &out) {
            Ok(Some(change)) => out.push(change),
            Ok(None) => {}
            Err(reason) => rejected.push(RejectedItem::new("setting", path, reason)),
        }
    }
    out
}

fn validate_setting(
    path: &str,
    draft: &DraftSetting,
    ctx: &ProposalContext<'_>,
    accepted: &[SettingChange],
) -> Result<Option<SettingChange>, String> {
    let declared = match classify(path) {
        FieldAccess::Credential => {
            return Err("credentials can never be changed by the assistant; use the Settings page".into());
        }
        FieldAccess::NotAllowed => return Err("this setting cannot be changed by the assistant".into()),
        FieldAccess::AdminOnly => return Err(ADMIN_ONLY_REASON.into()),
        FieldAccess::Settable(sensitivity) => sensitivity,
    };
    let current = get(ctx.settings, path).ok_or("unknown setting")?;
    if ctx.locked.iter().any(|l| l == path) {
        return Err("set by an environment variable; change it in qgate.env and restart qgate".into());
    }
    if accepted.iter().any(|c| c.path == path) {
        return Err(CHANGED_TWICE.into());
    }
    let new = parse_json(&draft.value_json)?;
    if !same_kind(current, &new) {
        return Err(format!("expected a value like {current}"));
    }
    let is_webhook = path == WEBHOOK_FIELD;
    if is_webhook && new != "" {
        return Err(
            "webhook URLs contain a token: set them on the Settings page; the assistant can only clear one".into()
        );
    }
    if !is_webhook && current == &new {
        return Ok(None);
    }
    if path == RUN_REPO_CHECKS_FIELD && new == true {
        return Err(ADMIN_ONLY_REASON.into());
    }
    let mut sensitivity: Vec<Sensitivity> = declared.into_iter().collect();
    if loosens_setting(path, current, &new) {
        sensitivity.push(Sensitivity::GateLoosening);
    }
    Ok(Some(SettingChange {
        path: path.to_string(),
        old: if is_webhook { Value::Null } else { current.clone() },
        new,
        reason: clip(&draft.reason, MAX_TEXT_CHARS),
        sensitivity,
        restart_required: ctx.restart_required.iter().any(|r| r == path),
    }))
}

fn valid_glob(glob: &str) -> bool {
    !glob.trim().is_empty() && globset::Glob::new(glob).is_ok()
}

fn validate_rules(
    drafts: &[DraftRule],
    existing: &[ExistingRule],
    rejected: &mut Vec<RejectedItem>,
) -> Vec<RuleChange> {
    too_many("rule", drafts.len(), rejected);
    let mut out: Vec<RuleChange> = Vec::new();
    for draft in drafts.iter().take(MAX_ITEMS) {
        match validate_rule(draft, existing, &out) {
            Ok(change) => out.push(change),
            Err(reason) => rejected.push(RejectedItem::new("rule", &draft.title, reason)),
        }
    }
    out
}

fn validate_rule(draft: &DraftRule, existing: &[ExistingRule], accepted: &[RuleChange]) -> Result<RuleChange, String> {
    let title = draft.title.trim();
    if title.is_empty() || draft.description.trim().is_empty() {
        return Err("a rule needs a title and a description".into());
    }
    if title.chars().count() > MAX_TITLE_CHARS {
        return Err(format!("the title is longer than {MAX_TITLE_CHARS} characters"));
    }
    if draft.scope_globs.len() > MAX_GLOBS || !draft.scope_globs.iter().all(|g| valid_glob(g)) {
        return Err(format!("scope must be at most {MAX_GLOBS} valid glob patterns"));
    }
    if accepted.iter().any(|r| r.title.eq_ignore_ascii_case(title)) {
        return Err("the same rule appears twice".into());
    }
    let replaces = match draft.action {
        RuleAction::Add => None,
        RuleAction::Edit => {
            let rule = existing.iter().find(|r| r.id == draft.rule_id.trim()).ok_or("edits an unknown rule id")?;
            Some((rule.id.clone(), rule.title.clone()))
        }
    };
    Ok(RuleChange {
        action: draft.action,
        replaces,
        title: title.to_string(),
        description: clip(&draft.description, MAX_TEXT_CHARS),
        scope_globs: draft.scope_globs.iter().map(|g| g.trim().to_string()).collect(),
        reason: clip(&draft.reason, MAX_TEXT_CHARS),
    })
}

fn existing_checks(settings: &Value) -> Vec<Value> {
    get(settings, CHECKS_FIELD).and_then(Value::as_array).cloned().unwrap_or_default()
}

fn validate_checks(
    drafts: &[DraftCheck],
    ctx: &ProposalContext<'_>,
    rejected: &mut Vec<RejectedItem>,
) -> Option<SettingChange> {
    too_many("check", drafts.len(), rejected);
    let current = existing_checks(ctx.settings);
    let mut names: Vec<String> =
        current.iter().filter_map(|c| c.get("name").and_then(Value::as_str)).map(String::from).collect();
    let mut next = current.clone();
    let mut reasons = Vec::new();
    for draft in drafts.iter().take(MAX_ITEMS) {
        let name = draft.name.trim();
        let reason = if name.is_empty() {
            Some("a check needs a name".to_string())
        } else if names.iter().any(|n| n == name) {
            Some("a check with this name already exists".into())
        } else if draft.command.first().is_none_or(|program| program.trim().is_empty()) {
            Some("a check needs a command (program and arguments, no shell)".into())
        } else if !(1..=MAX_CHECK_TIMEOUT_SECS).contains(&draft.timeout_secs) {
            Some(format!("timeout_secs must be between 1 and {MAX_CHECK_TIMEOUT_SECS}"))
        } else {
            None
        };
        match reason {
            Some(reason) => rejected.push(RejectedItem::new("check", name, reason)),
            None => {
                names.push(name.to_string());
                next.push(serde_json::json!({
                    "name": name,
                    "command": draft.command,
                    "required": draft.required,
                    "timeout_secs": draft.timeout_secs,
                    "when_files": [],
                }));
                reasons.push(clip(&draft.reason, MAX_TEXT_CHARS));
            }
        }
    }
    if next.len() == current.len() || ctx.locked.iter().any(|l| l == CHECKS_FIELD) {
        return None;
    }
    Some(SettingChange {
        path: CHECKS_FIELD.into(),
        old: Value::Array(current),
        new: Value::Array(next),
        reason: reasons.into_iter().filter(|r| !r.is_empty()).collect::<Vec<_>>().join("; "),
        sensitivity: vec![Sensitivity::CheckCommands],
        restart_required: false,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalStatus {
    Draft,
    Applied,
    Rejected,
}

impl ProposalStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Applied => "applied",
            Self::Rejected => "rejected",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        [Self::Draft, Self::Applied, Self::Rejected].into_iter().find(|s| s.as_str() == raw)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleApproval {
    Approved,
    Proposed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case", deny_unknown_fields)]
pub enum RuleTarget {
    Global,
    Repository { repo: String },
}

impl RuleTarget {
    pub fn of(repo: Option<&str>) -> Self {
        repo.map_or(Self::Global, |repo| Self::Repository { repo: repo.to_string() })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyOutcome {
    pub settings_version: Option<i64>,
    pub settings_applied: Vec<String>,
    pub restart_required: Vec<String>,
    pub rules_written: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    pub id: i64,
    pub status: ProposalStatus,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub description: String,
    pub repo: Option<String>,
    pub settings_version: i64,
    pub draft: ProposalDraft,
    pub content: ProposalContent,
    pub outcome: Option<ApplyOutcome>,
}

impl Proposal {
    pub fn new(
        description: String,
        repo: Option<String>,
        settings_version: i64,
        draft: ProposalDraft,
        content: ProposalContent,
        now: DateTime<Utc>,
    ) -> Self {
        Self {
            id: 0,
            status: ProposalStatus::Draft,
            created_at: now,
            expires_at: now + Duration::hours(PROPOSAL_TTL_HOURS),
            description,
            repo,
            settings_version,
            draft,
            content,
            outcome: None,
        }
    }

    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        now >= self.expires_at
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleSelection {
    pub index: usize,
    pub status: RuleApproval,
    pub target: Option<RuleTarget>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApprovalRequest {
    pub settings: Vec<usize>,
    pub rules: Vec<RuleSelection>,
    pub confirm_sensitive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApprovalError {
    #[error("this proposal is {0}; only a draft can be approved")]
    NotDraft(&'static str),
    #[error("this proposal expired; describe the change again or re-preview it")]
    Expired,
    #[error(
        "the settings changed since this proposal was made (version {proposed} → {current}); re-preview it before approving"
    )]
    Stale { proposed: i64, current: i64 },
    #[error("nothing selected to apply")]
    NothingSelected,
    #[error("unknown {0} item {1}")]
    UnknownItem(&'static str, usize),
    #[error("these changes need the separate confirmation: {0}")]
    NeedsConfirmation(String),
    #[error("\"{0}\" edits an existing rule, so it stays in the scope of that rule")]
    EditKeepsScope(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedRule {
    pub change: RuleChange,
    pub status: RuleApproval,
    pub target: RuleTarget,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalPlan {
    pub settings: Vec<SettingChange>,
    pub rules: Vec<PlannedRule>,
}

impl Proposal {
    pub fn plan(
        &self,
        request: &ApprovalRequest,
        current_version: i64,
        now: DateTime<Utc>,
    ) -> Result<ApprovalPlan, ApprovalError> {
        if self.status != ProposalStatus::Draft {
            return Err(ApprovalError::NotDraft(self.status.as_str()));
        }
        if self.is_expired(now) {
            return Err(ApprovalError::Expired);
        }
        if current_version != self.settings_version {
            return Err(ApprovalError::Stale { proposed: self.settings_version, current: current_version });
        }
        let mut settings = Vec::new();
        for &index in &dedup(request.settings.iter().copied()) {
            settings
                .push(self.content.settings.get(index).cloned().ok_or(ApprovalError::UnknownItem("setting", index))?);
        }
        let rules = self.planned_rules(&request.rules)?;
        if settings.is_empty() && rules.is_empty() {
            return Err(ApprovalError::NothingSelected);
        }
        let unconfirmed: Vec<&str> =
            settings.iter().filter(|c| c.is_sensitive()).map(|c| c.path.as_str()).collect::<Vec<_>>();
        if !unconfirmed.is_empty() && !request.confirm_sensitive {
            return Err(ApprovalError::NeedsConfirmation(unconfirmed.join(", ")));
        }
        Ok(ApprovalPlan { settings, rules })
    }

    fn planned_rules(&self, selections: &[RuleSelection]) -> Result<Vec<PlannedRule>, ApprovalError> {
        let own_scope = RuleTarget::of(self.repo.as_deref());
        let mut chosen: Vec<&RuleSelection> = selections.iter().collect();
        chosen.sort_by_key(|s| s.index);
        chosen.dedup_by_key(|s| s.index);
        chosen
            .into_iter()
            .map(|selection| {
                let unknown = ApprovalError::UnknownItem("rule", selection.index);
                let change = self.content.rules.get(selection.index).cloned().ok_or(unknown)?;
                let target = selection.target.clone().unwrap_or_else(|| own_scope.clone());
                if change.replaces.is_some() && target != own_scope {
                    return Err(ApprovalError::EditKeepsScope(change.title));
                }
                Ok(PlannedRule { change, status: selection.status, target })
            })
            .collect()
    }
}

fn dedup(indexes: impl Iterator<Item = usize>) -> Vec<usize> {
    let mut out: Vec<usize> = indexes.collect();
    out.sort_unstable();
    out.dedup();
    out
}

#[cfg(test)]
#[path = "proposal_tests.rs"]
mod tests;
