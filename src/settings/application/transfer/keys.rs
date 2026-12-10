use serde::Serialize;

use super::ports::{KeyIdentity, KeyRing, TrustedKey};
use crate::settings::application::SettingsError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeyOverview {
    pub own: KeyIdentity,
    pub trusted: Vec<TrustedKey>,
}

pub struct ListKeys<'a> {
    keys: &'a dyn KeyRing,
}

impl<'a> ListKeys<'a> {
    pub fn new(keys: &'a dyn KeyRing) -> Self {
        Self { keys }
    }

    pub fn execute(&self) -> Result<KeyOverview, SettingsError> {
        Ok(KeyOverview { own: self.keys.identity()?, trusted: self.keys.trusted()? })
    }
}

pub struct TrustKey<'a> {
    keys: &'a dyn KeyRing,
}

impl<'a> TrustKey<'a> {
    pub fn new(keys: &'a dyn KeyRing) -> Self {
        Self { keys }
    }

    pub fn execute(&self, public_key: &str, label: &str) -> Result<TrustedKey, SettingsError> {
        if self.keys.identity()?.public_key.eq_ignore_ascii_case(public_key.trim()) {
            return Err(SettingsError::Conflict(
                "this is the public key of this instance, which is always trusted".into(),
            ));
        }
        self.keys.trust(public_key.trim(), label.trim())
    }
}

pub struct UntrustKey<'a> {
    keys: &'a dyn KeyRing,
}

impl<'a> UntrustKey<'a> {
    pub fn new(keys: &'a dyn KeyRing) -> Self {
        Self { keys }
    }

    pub fn execute(&self, key_id: &str) -> Result<(), SettingsError> {
        if self.keys.untrust(key_id)? {
            Ok(())
        } else {
            Err(SettingsError::Conflict(format!("key {key_id} is not in the trusted list")))
        }
    }
}
