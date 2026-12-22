use std::collections::{HashMap, HashSet};

use globset::Glob;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::portable::PortableSettings;
use super::validation::ValidationError;

pub const MIN_SCHEMA_VERSION: u32 = 1;
pub const SCHEMA_VERSION: u32 = 2;
pub const MAX_IMPORT_BYTES: usize = 256 * 1024;
pub const MAX_GLOBAL_RULES: usize = 40;
pub const MAX_RULE_TITLE_CHARS: usize = 160;
pub const MAX_RULE_DESCRIPTION_CHARS: usize = 2000;
pub const MAX_RULE_SCOPE_GLOBS: usize = 10;
const SIGNATURE_FIELD: &str = "signature";

const FORMAT_RANGES: &[(u32, u32)] = &[
    (0x00AD, 0x00AD),
    (0x0600, 0x0605),
    (0x061C, 0x061C),
    (0x06DD, 0x06DD),
    (0x070F, 0x070F),
    (0x180E, 0x180E),
    (0x200B, 0x200F),
    (0x202A, 0x202E),
    (0x2060, 0x2064),
    (0x2066, 0x206F),
    (0xFEFF, 0xFEFF),
    (0xFFF9, 0xFFFB),
    (0xE0001, 0xE0001),
    (0xE0020, 0xE007F),
];

fn is_invisible(c: char) -> bool {
    let code = u32::from(c);
    c.is_control() || FORMAT_RANGES.iter().any(|(low, high)| (*low..=*high).contains(&code))
}

pub fn clean_label(raw: &str, max_chars: usize) -> String {
    raw.chars().filter(|c| !is_invisible(*c)).take(max_chars).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GlobalRuleStatus {
    Proposed,
    Approved,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GlobalRuleTransfer {
    pub title: String,
    pub description: String,
    #[serde(default)]
    pub scope_globs: Vec<String>,
    pub status: GlobalRuleStatus,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct GlobalRulesDiff {
    pub added: Vec<String>,
    pub changed: Vec<String>,
    pub removed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SignedExport {
    pub schema_version: u32,
    pub qgate_version: String,
    pub exported_at: String,
    pub instance_id: String,
    pub key_id: String,
    pub settings: PortableSettings,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub global_rules: Option<Vec<GlobalRuleTransfer>>,
    pub signature: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignedExportV1 {
    schema_version: u32,
    qgate_version: String,
    exported_at: String,
    instance_id: String,
    key_id: String,
    settings: PortableSettings,
    signature: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignedExportV2 {
    schema_version: u32,
    qgate_version: String,
    exported_at: String,
    instance_id: String,
    key_id: String,
    settings: PortableSettings,
    global_rules: Vec<GlobalRuleTransfer>,
    signature: String,
}

pub fn parse_schema_version(envelope: &Value) -> Result<u32, TransferError> {
    let raw = envelope.get("schema_version");
    match raw.and_then(Value::as_u64) {
        Some(1) => Ok(1),
        Some(2) => Ok(2),
        _ => Err(TransferError::UnsupportedSchema(raw.map_or("missing".into(), Value::to_string))),
    }
}

pub fn parse_signed_export(envelope: Value) -> Result<SignedExport, TransferError> {
    match parse_schema_version(&envelope)? {
        1 => {
            let parsed: SignedExportV1 =
                serde_json::from_value(envelope).map_err(|e| TransferError::UnknownFields(e.to_string()))?;
            Ok(SignedExport {
                schema_version: parsed.schema_version,
                qgate_version: parsed.qgate_version,
                exported_at: parsed.exported_at,
                instance_id: parsed.instance_id,
                key_id: parsed.key_id,
                settings: parsed.settings,
                global_rules: None,
                signature: parsed.signature,
            })
        }
        2 => {
            let parsed: SignedExportV2 =
                serde_json::from_value(envelope).map_err(|e| TransferError::UnknownFields(e.to_string()))?;
            Ok(SignedExport {
                schema_version: parsed.schema_version,
                qgate_version: parsed.qgate_version,
                exported_at: parsed.exported_at,
                instance_id: parsed.instance_id,
                key_id: parsed.key_id,
                settings: parsed.settings,
                global_rules: Some(parsed.global_rules),
                signature: parsed.signature,
            })
        }
        other => Err(TransferError::UnsupportedSchema(other.to_string())),
    }
}

pub fn normalize_rule_title(title: &str) -> String {
    title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn validate_global_rules(rules: &[GlobalRuleTransfer]) -> Result<(), ValidationError> {
    if rules.len() > MAX_GLOBAL_RULES {
        return Err(ValidationError::new(
            "global_rules",
            format!("at most {MAX_GLOBAL_RULES} global rules are allowed"),
        ));
    }
    let mut seen = HashSet::with_capacity(rules.len());
    for (index, rule) in rules.iter().enumerate() {
        let prefix = format!("global_rules[{index}]");
        if rule.title.trim().is_empty() {
            return Err(ValidationError::new(format!("{prefix}.title"), "must not be empty"));
        }
        if rule.title.chars().count() > MAX_RULE_TITLE_CHARS {
            return Err(ValidationError::new(
                format!("{prefix}.title"),
                format!("must be at most {MAX_RULE_TITLE_CHARS} characters"),
            ));
        }
        let normalized = normalize_rule_title(&rule.title);
        if normalized.is_empty() {
            return Err(ValidationError::new(format!("{prefix}.title"), "must contain letters or digits"));
        }
        if !seen.insert(normalized) {
            return Err(ValidationError::new(format!("{prefix}.title"), "duplicate global rule title"));
        }
        if rule.description.trim().is_empty() {
            return Err(ValidationError::new(format!("{prefix}.description"), "must not be empty"));
        }
        if rule.description.chars().count() > MAX_RULE_DESCRIPTION_CHARS {
            return Err(ValidationError::new(
                format!("{prefix}.description"),
                format!("must be at most {MAX_RULE_DESCRIPTION_CHARS} characters"),
            ));
        }
        if rule.scope_globs.len() > MAX_RULE_SCOPE_GLOBS {
            return Err(ValidationError::new(
                format!("{prefix}.scope_globs"),
                format!("at most {MAX_RULE_SCOPE_GLOBS} scope globs are allowed"),
            ));
        }
        for glob in &rule.scope_globs {
            if glob.trim().is_empty() {
                return Err(ValidationError::new(format!("{prefix}.scope_globs"), "glob must not be empty"));
            }
            if let Err(err) = Glob::new(glob) {
                return Err(ValidationError::new(
                    format!("{prefix}.scope_globs"),
                    format!("invalid glob '{glob}': {err}"),
                ));
            }
        }
    }
    Ok(())
}

pub fn diff_global_rules(current: &[GlobalRuleTransfer], incoming: &[GlobalRuleTransfer]) -> GlobalRulesDiff {
    let current_by_title: HashMap<String, &GlobalRuleTransfer> =
        current.iter().map(|rule| (normalize_rule_title(&rule.title), rule)).collect();
    let incoming_titles: HashSet<String> = incoming.iter().map(|rule| normalize_rule_title(&rule.title)).collect();
    let mut diff = GlobalRulesDiff::default();
    for rule in incoming {
        let key = normalize_rule_title(&rule.title);
        match current_by_title.get(&key) {
            None => diff.added.push(rule.title.clone()),
            Some(existing) if *existing != rule => diff.changed.push(rule.title.clone()),
            Some(_) => {}
        }
    }
    for rule in current {
        if !incoming_titles.contains(&normalize_rule_title(&rule.title)) {
            diff.removed.push(rule.title.clone());
        }
    }
    diff
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum TransferError {
    #[error("the file is larger than the {MAX_IMPORT_BYTES} byte limit")]
    TooLarge,
    #[error("the file is not a valid settings export: {0}")]
    Malformed(String),
    #[error("unsupported schema_version {0}; this qgate reads versions {MIN_SCHEMA_VERSION} to {SCHEMA_VERSION}")]
    UnsupportedSchema(String),
    #[error("the file is signed by key {0}, which this instance does not trust; add its public key under Trusted keys")]
    UntrustedKey(String),
    #[error("the signature does not match the file content")]
    BadSignature,
    #[error("the file has unknown or misplaced fields: {0}")]
    UnknownFields(String),
    #[error("this file adds or changes commands qgate runs in its sandbox: {}", .0.join("; "))]
    ChecksUnconfirmed(Vec<String>),
    #[error("{0}")]
    Invalid(ValidationError),
    #[error("{0}")]
    Storage(String),
}

impl TransferError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::TooLarge => "too_large",
            Self::Malformed(_) => "malformed",
            Self::UnsupportedSchema(_) => "unsupported_schema",
            Self::UntrustedKey(_) => "untrusted_key",
            Self::BadSignature => "bad_signature",
            Self::UnknownFields(_) => "unknown_fields",
            Self::ChecksUnconfirmed(_) => "checks_unconfirmed",
            Self::Invalid(_) => "invalid_values",
            Self::Storage(_) => "internal",
        }
    }
}

pub fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                write_canonical(&map[key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

pub fn signing_input(envelope: &Value) -> Result<String, TransferError> {
    let Value::Object(map) = envelope else {
        return Err(TransferError::Malformed("the top level must be a JSON object".into()));
    };
    let mut unsigned = map.clone();
    unsigned.remove(SIGNATURE_FIELD);
    Ok(canonical_json(&Value::Object(unsigned)))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn canonical_json_sorts_keys_at_every_depth_and_drops_whitespace() {
        let a = json!({"b": [1, {"z": true, "a": null}], "a": "x\"y"});
        let b = json!({"a": "x\"y", "b": [1, {"a": null, "z": true}]});
        assert_eq!(canonical_json(&a), r#"{"a":"x\"y","b":[1,{"a":null,"z":true}]}"#);
        assert_eq!(canonical_json(&a), canonical_json(&b));
    }

    #[test]
    fn labels_lose_control_and_bidi_format_characters() {
        assert_eq!(clean_label("a\u{202E}b\u{200B}c\u{FEFF}\nd\u{2066}e", 80), "abcde");
        assert_eq!(clean_label("tên đẹp", 4), "tên ");
    }

    const GOLDEN_ENVELOPE: &str =
        r#"{"signature":"ignored","settings":{"b":[1,{"z":true,"a":null}],"a":"x\"y\u00e9"},"key_id":"k","n":-1.5}"#;
    const GOLDEN_CANONICAL: &str = r#"{"key_id":"k","n":-1.5,"settings":{"a":"x\"yé","b":[1,{"a":null,"z":true}]}}"#;
    const GOLDEN_PUBLIC_KEY: &str = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
    const GOLDEN_SIGNATURE: &str = "de791fcfdebd4f5e8ad26a94f3babac5f0b686718caf812c83b19c87c9b6ffbf093694f06f326a2deeec858ca9d2dafa1266eba2cddaf0492a0b1cb338be9d0b";

    #[test]
    fn the_canonical_form_and_signature_of_a_fixed_envelope_never_change() {
        use ed25519_dalek::{Signature, VerifyingKey};
        let envelope: Value = serde_json::from_str(GOLDEN_ENVELOPE).unwrap();
        let message = signing_input(&envelope).unwrap();
        assert_eq!(message, GOLDEN_CANONICAL);
        let public: [u8; 32] = (0..32)
            .map(|i| u8::from_str_radix(&GOLDEN_PUBLIC_KEY[i * 2..i * 2 + 2], 16).unwrap())
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        let signature: [u8; 64] = (0..64)
            .map(|i| u8::from_str_radix(&GOLDEN_SIGNATURE[i * 2..i * 2 + 2], 16).unwrap())
            .collect::<Vec<_>>()
            .try_into()
            .unwrap();
        let key = VerifyingKey::from_bytes(&public).unwrap();
        key.verify_strict(message.as_bytes(), &Signature::from_bytes(&signature)).unwrap();
    }

    #[test]
    fn the_signing_input_excludes_only_the_signature() {
        let envelope = json!({"signature": "ab", "key_id": "k", "settings": {"x": 1}});
        assert_eq!(signing_input(&envelope).unwrap(), r#"{"key_id":"k","settings":{"x":1}}"#);
        assert!(matches!(signing_input(&json!([1])), Err(TransferError::Malformed(_))));
    }

    #[test]
    fn every_error_has_a_stable_code() {
        let errors = [
            TransferError::TooLarge,
            TransferError::Malformed(String::new()),
            TransferError::UnsupportedSchema("9".into()),
            TransferError::UntrustedKey("k".into()),
            TransferError::BadSignature,
            TransferError::UnknownFields(String::new()),
            TransferError::Invalid(ValidationError::new("f", "m")),
            TransferError::Storage(String::new()),
        ];
        let codes: std::collections::BTreeSet<_> = errors.iter().map(TransferError::code).collect();
        assert_eq!(codes.len(), errors.len());
        assert!(errors.iter().all(|e| e.code() == e.code().to_lowercase()));
    }

    fn sample_rule(title: &str) -> GlobalRuleTransfer {
        GlobalRuleTransfer {
            title: title.into(),
            description: format!("{title} description"),
            scope_globs: vec!["src/**/*.rs".into()],
            status: GlobalRuleStatus::Approved,
        }
    }

    #[test]
    fn validates_global_rule_bounds_globs_and_unique_titles() {
        assert!(validate_global_rules(&[sample_rule("No unwrap")]).is_ok());

        let too_many: Vec<_> = (0..=MAX_GLOBAL_RULES).map(|i| sample_rule(&format!("Rule {i}"))).collect();
        assert_eq!(validate_global_rules(&too_many).unwrap_err().field, "global_rules");

        let mut long_title = sample_rule("a");
        long_title.title = "x".repeat(MAX_RULE_TITLE_CHARS + 1);
        assert_eq!(validate_global_rules(&[long_title]).unwrap_err().field, "global_rules[0].title");

        let mut long_desc = sample_rule("Valid");
        long_desc.description = "d".repeat(MAX_RULE_DESCRIPTION_CHARS + 1);
        assert_eq!(validate_global_rules(&[long_desc]).unwrap_err().field, "global_rules[0].description");

        let mut too_many_globs = sample_rule("Valid");
        too_many_globs.scope_globs = (0..=MAX_RULE_SCOPE_GLOBS).map(|i| format!("src/{i}/*.rs")).collect();
        assert_eq!(validate_global_rules(&[too_many_globs]).unwrap_err().field, "global_rules[0].scope_globs");

        let mut bad_glob = sample_rule("Valid");
        bad_glob.scope_globs = vec!["[unclosed".into()];
        assert_eq!(validate_global_rules(&[bad_glob]).unwrap_err().field, "global_rules[0].scope_globs");

        let dupes = vec![sample_rule("No unwrap!"), sample_rule("no   UNWRAP")];
        assert_eq!(validate_global_rules(&dupes).unwrap_err().field, "global_rules[1].title");
    }

    #[test]
    fn diffs_global_rules_by_normalized_title() {
        let current = vec![sample_rule("Keep me"), sample_rule("Change me!"), sample_rule("Remove me")];
        let mut changed = sample_rule("change ME");
        changed.description = "updated description".into();
        let incoming = vec![sample_rule("Keep me"), changed, sample_rule("Add me")];

        let diff = diff_global_rules(&current, &incoming);
        assert_eq!(diff.added, vec!["Add me"]);
        assert_eq!(diff.changed, vec!["change ME"]);
        assert_eq!(diff.removed, vec!["Remove me"]);
    }

    #[test]
    fn an_export_without_learn_settings_leaves_them_as_they_are() {
        let mut server = crate::domain::ServerConfig::default();
        server.learn.refresh_days = 14;
        server.learn.auto_cases = true;
        let mut settings =
            serde_json::to_value(PortableSettings::from_server(&crate::domain::ServerConfig::default())).unwrap();
        settings.as_object_mut().unwrap().remove("learn");
        let envelope = json!({
            "schema_version": 1,
            "qgate_version": "0.1.0",
            "exported_at": "2026-01-01T00:00:00Z",
            "instance_id": "inst",
            "key_id": "k",
            "settings": settings,
            "signature": "sig"
        });

        let parsed = parse_signed_export(envelope).unwrap();

        assert_eq!(parsed.settings.applied_to(&server).learn, server.learn);
        let newer = PortableSettings::from_server(&crate::domain::ServerConfig::default());
        assert_eq!(newer.applied_to(&server).learn, crate::domain::ServerConfig::default().learn);
    }
}
