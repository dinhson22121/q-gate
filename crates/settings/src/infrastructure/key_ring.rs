use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::application::SettingsError;
use crate::application::transfer::{KeyIdentity, KeyRing, TrustedKey};
use crate::domain::ValidationError;
use crate::domain::transfer::clean_label;

use super::private_file::make_database_private;

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const KEY_ID_BYTES: usize = 8;
const INSTANCE_ID_BYTES: usize = 16;
const MAX_LABEL_CHARS: usize = 80;
const MAX_TRUSTED_KEYS: i64 = 50;

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS instance_key (
        id          INTEGER PRIMARY KEY CHECK (id = 1),
        instance_id TEXT NOT NULL,
        private_key BLOB NOT NULL,
        public_key  TEXT NOT NULL,
        created_at  TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS trusted_keys (
        key_id     TEXT PRIMARY KEY,
        public_key TEXT NOT NULL,
        label      TEXT NOT NULL,
        added_at   TEXT NOT NULL
    );
";

pub struct SqliteKeyRing {
    conn: Mutex<Connection>,
    signing: SigningKey,
    identity: KeyIdentity,
}

fn storage(err: impl std::fmt::Display) -> SettingsError {
    SettingsError::Storage(format!("key database: {err}"))
}

fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok()).collect()
}

fn random_bytes<const N: usize>() -> Result<[u8; N], SettingsError> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|_| storage("random generator unavailable"))?;
    Ok(bytes)
}

fn key_id_of(public_key: &[u8]) -> String {
    encode_hex(&Sha256::digest(public_key)[..KEY_ID_BYTES])
}

fn parse_public_key(text: &str) -> Option<VerifyingKey> {
    let bytes: [u8; 32] = decode_hex(text.trim())?.try_into().ok()?;
    VerifyingKey::from_bytes(&bytes).ok()
}

impl SqliteKeyRing {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SettingsError> {
        let path = path.as_ref();
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(storage)?;
        }
        make_database_private(path).map_err(storage)?;
        let conn = Connection::open(path).map_err(storage)?;
        conn.busy_timeout(BUSY_TIMEOUT).map_err(storage)?;
        conn.execute_batch(SCHEMA).map_err(storage)?;
        let (signing, identity) = load_or_create(&conn)?;
        Ok(Self { conn: Mutex::new(conn), signing, identity })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>, SettingsError> {
        self.conn.lock().map_err(|_| storage("lock poisoned"))
    }
}

fn load_or_create(conn: &Connection) -> Result<(SigningKey, KeyIdentity), SettingsError> {
    let existing = conn
        .query_row("SELECT instance_id, private_key FROM instance_key WHERE id = 1", [], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
        })
        .optional()
        .map_err(storage)?;
    let (instance_id, seed) = match existing {
        Some((instance_id, seed)) => (instance_id, seed),
        None => create(conn)?,
    };
    let seed: [u8; 32] = seed.try_into().map_err(|_| storage("stored private key is corrupt"))?;
    let signing = SigningKey::from_bytes(&seed);
    let public = signing.verifying_key().to_bytes();
    let identity = KeyIdentity { instance_id, key_id: key_id_of(&public), public_key: encode_hex(&public) };
    Ok((signing, identity))
}

fn create(conn: &Connection) -> Result<(String, Vec<u8>), SettingsError> {
    let seed = random_bytes::<32>()?;
    let instance_id = encode_hex(&random_bytes::<INSTANCE_ID_BYTES>()?);
    let public = encode_hex(&SigningKey::from_bytes(&seed).verifying_key().to_bytes());
    conn.execute(
        "INSERT OR IGNORE INTO instance_key (id, instance_id, private_key, public_key, created_at) \
         VALUES (1, ?1, ?2, ?3, ?4)",
        params![instance_id, seed.to_vec(), public, now()],
    )
    .map_err(storage)?;
    conn.query_row("SELECT instance_id, private_key FROM instance_key WHERE id = 1", [], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
    })
    .map_err(storage)
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn invalid(message: &str) -> SettingsError {
    SettingsError::Invalid(ValidationError::new("public_key", message))
}

impl KeyRing for SqliteKeyRing {
    fn identity(&self) -> Result<KeyIdentity, SettingsError> {
        Ok(self.identity.clone())
    }

    fn sign(&self, message: &[u8]) -> Result<String, SettingsError> {
        Ok(encode_hex(&self.signing.sign(message).to_bytes()))
    }

    fn trusted(&self) -> Result<Vec<TrustedKey>, SettingsError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT key_id, public_key, label, added_at FROM trusted_keys ORDER BY added_at, key_id")
            .map_err(storage)?;
        let rows = stmt
            .query_map([], |row| {
                Ok(TrustedKey {
                    key_id: row.get(0)?,
                    public_key: row.get(1)?,
                    label: row.get(2)?,
                    added_at: row.get(3)?,
                })
            })
            .map_err(storage)?;
        rows.map(|r| r.map_err(storage)).collect()
    }

    fn trust(&self, public_key: &str, label: &str) -> Result<TrustedKey, SettingsError> {
        let key =
            parse_public_key(public_key).ok_or_else(|| invalid("must be a 64-character hex Ed25519 public key"))?;
        if key.is_weak() {
            return Err(invalid("must not be a weak (small-order) Ed25519 public key"));
        }
        let label = clean_label(label, MAX_LABEL_CHARS);
        if label.trim().is_empty() {
            return Err(SettingsError::Invalid(ValidationError::new("label", "must not be empty")));
        }
        let bytes = key.to_bytes();
        let trusted = TrustedKey { key_id: key_id_of(&bytes), public_key: encode_hex(&bytes), label, added_at: now() };
        let conn = self.lock()?;
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM trusted_keys", [], |r| r.get(0)).map_err(storage)?;
        if count >= MAX_TRUSTED_KEYS {
            return Err(SettingsError::Conflict(format!("at most {MAX_TRUSTED_KEYS} keys can be trusted")));
        }
        let inserted = conn
            .execute(
                "INSERT OR IGNORE INTO trusted_keys (key_id, public_key, label, added_at) VALUES (?1, ?2, ?3, ?4)",
                params![trusted.key_id, trusted.public_key, trusted.label, trusted.added_at],
            )
            .map_err(storage)?;
        if inserted == 0 {
            return Err(SettingsError::Conflict(format!("key {} is already trusted", trusted.key_id)));
        }
        Ok(trusted)
    }

    fn untrust(&self, key_id: &str) -> Result<bool, SettingsError> {
        let removed = self.lock()?.execute("DELETE FROM trusted_keys WHERE key_id = ?1", [key_id]).map_err(storage)?;
        Ok(removed > 0)
    }

    fn verify(&self, public_key: &str, message: &[u8], signature: &str) -> bool {
        let Some(key) = parse_public_key(public_key) else { return false };
        let Some(bytes) = decode_hex(signature).and_then(|b| <[u8; 64]>::try_from(b).ok()) else { return false };
        key.verify_strict(message, &Signature::from_bytes(&bytes)).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open() -> (tempfile::TempDir, SqliteKeyRing) {
        let dir = tempfile::tempdir().unwrap();
        let ring = SqliteKeyRing::open(dir.path().join("data").join("qgate.db")).unwrap();
        (dir, ring)
    }

    #[test]
    fn the_keypair_is_generated_once_and_survives_a_reopen() {
        let (dir, ring) = open();
        let first = ring.identity().unwrap();
        assert_eq!(first.public_key.len(), 64);
        assert_eq!(first.key_id, key_id_of(&decode_hex(&first.public_key).unwrap()));
        let again = SqliteKeyRing::open(dir.path().join("data").join("qgate.db")).unwrap();
        assert_eq!(again.identity().unwrap(), first);
    }

    #[test]
    fn a_signature_verifies_only_for_the_same_message_and_key() {
        let (_a, ring) = open();
        let (_b, other) = open();
        let public = ring.identity().unwrap().public_key;
        let signature = ring.sign(b"hello").unwrap();
        assert!(ring.verify(&public, b"hello", &signature));
        assert!(!ring.verify(&public, b"hellp", &signature));
        assert!(!ring.verify(&other.identity().unwrap().public_key, b"hello", &signature));
        assert!(!ring.verify(&public, b"hello", "zz"));
        assert!(!ring.verify(&public, b"hello", &"00".repeat(64)));
        assert!(!ring.verify("not-a-key", b"hello", &signature));
    }

    #[test]
    fn weak_keys_are_not_trusted_and_labels_lose_invisible_characters() {
        let (_a, ring) = open();
        let identity_point = encode_hex(&{
            let mut bytes = [0u8; 32];
            bytes[0] = 1;
            bytes
        });
        assert!(
            matches!(ring.trust(&identity_point, "weak"), Err(SettingsError::Invalid(e)) if e.field == "public_key")
        );
        let (_b, peer) = open();
        let added = ring.trust(&peer.identity().unwrap().public_key, "ops\u{202E}team\u{200B}").unwrap();
        assert_eq!(added.label, "opsteam");
    }

    #[test]
    fn trusted_keys_are_validated_listed_deduplicated_and_removable() {
        let (_a, ring) = open();
        let (_b, peer) = open();
        let public = peer.identity().unwrap().public_key;
        assert!(matches!(ring.trust("abcd", "x"), Err(SettingsError::Invalid(e)) if e.field == "public_key"));
        assert!(matches!(ring.trust(&public, "  "), Err(SettingsError::Invalid(e)) if e.field == "label"));
        let added = ring.trust(&format!(" {} ", public.to_uppercase()), "staging").unwrap();
        assert_eq!(added.key_id, peer.identity().unwrap().key_id);
        assert!(matches!(ring.trust(&public, "again"), Err(SettingsError::Conflict(_))));
        assert_eq!(ring.trusted().unwrap(), vec![added.clone()]);
        assert!(ring.untrust(&added.key_id).unwrap());
        assert!(!ring.untrust(&added.key_id).unwrap());
        assert!(ring.trusted().unwrap().is_empty());
    }

    #[test]
    fn the_trusted_list_is_capped() {
        let (_a, ring) = open();
        for n in 0..MAX_TRUSTED_KEYS {
            let key = SigningKey::from_bytes(&[n as u8 + 1; 32]).verifying_key().to_bytes();
            ring.trust(&encode_hex(&key), "peer").unwrap();
        }
        let extra = SigningKey::from_bytes(&[200; 32]).verifying_key().to_bytes();
        assert!(matches!(ring.trust(&encode_hex(&extra), "one too many"), Err(SettingsError::Conflict(_))));
    }

    #[test]
    fn hex_decoding_rejects_odd_and_non_hex_input() {
        assert_eq!(decode_hex("0aff"), Some(vec![10, 255]));
        assert_eq!(decode_hex("abc"), None);
        assert_eq!(decode_hex("zz"), None);
        assert_eq!(decode_hex("é1"), None);
    }
}
