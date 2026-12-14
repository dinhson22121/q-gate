use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::portable::PortableSettings;
use super::validation::ValidationError;

pub const SCHEMA_VERSION: u32 = 1;
pub const MAX_IMPORT_BYTES: usize = 256 * 1024;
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedExport {
    pub schema_version: u32,
    pub qgate_version: String,
    pub exported_at: String,
    pub instance_id: String,
    pub key_id: String,
    pub settings: PortableSettings,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum TransferError {
    #[error("the file is larger than the {MAX_IMPORT_BYTES} byte limit")]
    TooLarge,
    #[error("the file is not a valid settings export: {0}")]
    Malformed(String),
    #[error("unsupported schema_version {0}; this qgate reads version {SCHEMA_VERSION}")]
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
}
